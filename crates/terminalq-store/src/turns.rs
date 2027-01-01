//! Durable `Turn` and `BotRun` state machines, per-bot room serialization,
//! visible FIFO queueing, pre-execution / pre-publication authorization
//! rechecks, grouped trigger replies, and plan-based completion settlement
//! (`terminalq-02-rooms:T207`, R009, R010, R013, R014, D007).
//!
//! All state mutations execute inside short `BEGIN IMMEDIATE` SQLite
//! transactions so `room_turns`, `room_bot_runs`, `room_messages`, FTS5 search
//! documents, `room_member_details` availability statuses and durable events
//! (`turn.updated`, `bot.run.updated`, `message.created`) commit atomically.

#![forbid(unsafe_code)]

use crate::membership::{BoundedBotContextRecord, MembershipStore, MembershipStoreError};
use crate::messages::{
    BotContributionKind, BotRunRecord, ContributionRecord, ContributionStance,
    HandoffSummaryRecord, MAX_MESSAGE_BODY_CHARS, MissingContributionRecord,
    PrincipalSummaryRecord, RoomTurnRecord, TurnBudgetUsageRecord, WatermarkRecord,
    build_collapsed_thread_summary, compute_parallel_wall_time_ms, load_turn_convened_via_desk_tx,
};
use crate::room_lifecycle::{RoomConflictCode, RoomValidationError, is_contract_identifier};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use terminalq_domain::addressing::{ContributionId, ParentContributionRef, resolve_thread_link};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::membership::RoomMembershipRole;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomKind, RoomReplyPolicyMode, RoomStatus};

/// Default page size for `GET /api/v1/rooms/{room_id}/turns`.
pub const DEFAULT_TURN_LIST_LIMIT: u32 = 50;

/// Maximum page size for `GET /api/v1/rooms/{room_id}/turns`.
pub const MAX_TURN_LIST_LIMIT: u32 = 100;

/// Default single-run timeout in seconds (D007).
pub const DEFAULT_ROOM_RUN_TIMEOUT_SECONDS: u64 = 60;

const MAX_FAILURE_REASON_CHARS: usize = 240;
const BOT_DISPATCH_PERMISSION: &str = "room.dispatch";

// ============================================================================
// State machine enums
// ============================================================================

/// Durable lifecycle state of a room turn (`contracts/openapi.yaml` `TurnStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomTurnStatus {
    Queued,
    Running,
    AwaitingApproval,
    Complete,
    Partial,
    Failed,
    Cancelled,
}

impl RoomTurnStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "awaiting_approval" => Some(Self::AwaitingApproval),
            "complete" => Some(Self::Complete),
            "partial" => Some(Self::Partial),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Complete | Self::Partial | Self::Failed | Self::Cancelled
        )
    }

    pub const fn is_active(self) -> bool {
        !self.is_terminal()
    }
}

impl fmt::Display for RoomTurnStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Durable lifecycle state of a room bot run (`contracts/openapi.yaml` `BotRunStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomBotRunStatus {
    Queued,
    Running,
    AwaitingApproval,
    Completed,
    Failed,
    TimedOut,
    Cancelled,
    RejectedStaleGeneration,
}

impl RoomBotRunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::RejectedStaleGeneration => "rejected_stale_generation",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "awaiting_approval" => Some(Self::AwaitingApproval),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "timed_out" => Some(Self::TimedOut),
            "cancelled" => Some(Self::Cancelled),
            "rejected_stale_generation" => Some(Self::RejectedStaleGeneration),
            _ => None,
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::Failed
                | Self::TimedOut
                | Self::Cancelled
                | Self::RejectedStaleGeneration
        )
    }

    /// True while this run occupies the bot's single active slot in the room
    /// (R010: includes both `running` and `awaiting_approval`).
    pub const fn holds_bot_room_slot(self) -> bool {
        matches!(self, Self::Running | Self::AwaitingApproval)
    }

    /// Strict finite-state transition guard for `room_bot_runs`.
    pub const fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Queued => matches!(
                next,
                Self::Running
                    | Self::Failed
                    | Self::TimedOut
                    | Self::Cancelled
                    | Self::RejectedStaleGeneration
            ),
            Self::Running => matches!(
                next,
                Self::AwaitingApproval
                    | Self::Completed
                    | Self::Failed
                    | Self::TimedOut
                    | Self::Cancelled
                    | Self::RejectedStaleGeneration
            ),
            Self::AwaitingApproval => matches!(
                next,
                Self::Running
                    | Self::Failed
                    | Self::TimedOut
                    | Self::Cancelled
                    | Self::RejectedStaleGeneration
            ),
            Self::Completed
            | Self::Failed
            | Self::TimedOut
            | Self::Cancelled
            | Self::RejectedStaleGeneration => false,
        }
    }
}

impl fmt::Display for RoomBotRunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Closed reason enum matching `components.schemas.MissingContribution.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingContributionReason {
    Cancelled,
    Failed,
    TimedOut,
    Removed,
    BudgetExceeded,
    ApprovalDenied,
    Unavailable,
}

impl MissingContributionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Removed => "removed",
            Self::BudgetExceeded => "budget_exceeded",
            Self::ApprovalDenied => "approval_denied",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "cancelled" => Some(Self::Cancelled),
            "failed" => Some(Self::Failed),
            "timed_out" => Some(Self::TimedOut),
            "removed" => Some(Self::Removed),
            "budget_exceeded" => Some(Self::BudgetExceeded),
            "approval_denied" => Some(Self::ApprovalDenied),
            "unavailable" => Some(Self::Unavailable),
            _ => None,
        }
    }
}

impl fmt::Display for MissingContributionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ============================================================================
// Wire & internal records
// ============================================================================

/// Wire-compatible turn list matching `components.schemas.RoomTurnList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomTurnListRecord {
    pub room_id: String,
    pub turns: Vec<RoomTurnRecord>,
    pub watermark: WatermarkRecord,
}

/// Visible FIFO queue entry for one bot inside a room (R010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotQueueEntryRecord {
    pub run_id: String,
    pub turn_id: String,
    pub room_id: String,
    pub bot_principal_id: String,
    pub bot_display_name: String,
    pub status: RoomBotRunStatus,
    pub execution_generation: u64,
    pub queue_position: Option<u64>,
    pub input_cutoff_seq: u64,
    pub trigger_contribution_id: String,
    pub created_at: String,
}

/// Optional disclosure requirement verified against `disclosure_proposals`
/// before execution or publication when a bot relies on private data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisclosureCheckRequirement {
    pub disclosure_id: String,
    pub expected_content_sha256: Option<String>,
    pub expected_audience_scope: Option<String>,
}

/// Verified authorization snapshot returned by [`TurnStore::verify_run_authorization`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnExecutionAuthorization {
    pub room_id: RoomId,
    pub room_kind: RoomKind,
    pub room_status: RoomStatus,
    pub reply_policy_mode: RoomReplyPolicyMode,
    pub coordinator_principal_id: Option<PrincipalId>,
    pub policy_revision: u64,
    pub roster_revision: u64,
    pub bot_principal_id: PrincipalId,
    pub bot_display_name: String,
    pub bot_role: RoomMembershipRole,
    pub bot_history_visible_from_seq: u64,
    pub bot_effective_permissions: Vec<String>,
    pub personal_resource_access_granted: bool,
    pub private_publish_permission_granted: bool,
}

/// Room turn paired with its current room coordinator configuration for scheduler use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerTurnSnapshot {
    pub turn: RoomTurnRecord,
    pub room_status: RoomStatus,
    pub reply_policy_mode: RoomReplyPolicyMode,
    pub coordinator_principal_id: Option<PrincipalId>,
}

/// Receipt returned when a `BotRun` transitions state atomically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunTransitionReceipt {
    pub run: BotRunRecord,
    pub turn: RoomTurnRecord,
    pub event_seq: u64,
}

/// Receipt returned when a `BotRun` completes and publishes its reply atomically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedRunReceipt {
    pub run: BotRunRecord,
    pub contribution: ContributionRecord,
    pub turn: RoomTurnRecord,
    pub event_seq: u64,
}

// ============================================================================
// Errors
// ============================================================================

/// Controlled failures returned by [`TurnStore`].
#[derive(Debug)]
pub enum TurnStoreError {
    Validation(Vec<RoomValidationError>),
    Conflict {
        code: RoomConflictCode,
        detail: String,
    },
    BotBusyInRoom {
        room_id: String,
        bot_principal_id: String,
        active_run_id: String,
        active_turn_id: String,
        active_status: RoomBotRunStatus,
    },
    OutOfFifoOrder {
        room_id: String,
        bot_principal_id: String,
        requested_run_id: String,
        head_run_id: String,
    },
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
    AuthorizationDenied {
        reason: MissingContributionReason,
        detail: String,
    },
    Forbidden,
    RoomNotFound,
    NotFound,
    RoomExpired,
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for TurnStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(f, "turn validation failed ({} error(s))", errors.len())
            }
            Self::Conflict { code, detail } => {
                write!(f, "turn conflict ({}): {detail}", code.as_str())
            }
            Self::BotBusyInRoom {
                room_id,
                bot_principal_id,
                active_run_id,
                active_turn_id,
                active_status,
            } => write!(
                f,
                "bot {bot_principal_id} already has active run {active_run_id} (turn {active_turn_id}, status {active_status}) in room {room_id}"
            ),
            Self::OutOfFifoOrder {
                room_id,
                bot_principal_id,
                requested_run_id,
                head_run_id,
            } => write!(
                f,
                "run {requested_run_id} for bot {bot_principal_id} in room {room_id} is behind FIFO head {head_run_id}"
            ),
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
            Self::AuthorizationDenied { reason, detail } => {
                write!(
                    f,
                    "turn authorization denied ({}): {detail}",
                    reason.as_str()
                )
            }
            Self::Forbidden => {
                f.write_str("principal is not permitted to perform this room turn operation")
            }
            Self::RoomNotFound => f.write_str("room does not exist"),
            Self::NotFound => f.write_str("requested turn or bot run does not exist"),
            Self::RoomExpired => f.write_str("temporary room has expired"),
            Self::Storage(error) => write!(f, "turn storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt turn state: {detail}"),
        }
    }
}

impl std::error::Error for TurnStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for TurnStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

// ============================================================================
// Commands & queries
// ============================================================================

/// Authorized query for `GET /api/v1/rooms/{room_id}/turns`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListTurnsQuery {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub status: Option<RoomTurnStatus>,
    pub limit: Option<u32>,
    pub now: String,
}

/// Pre-execution / pre-publication authorization recheck parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyRunAuthQuery {
    pub room_id: RoomId,
    pub run_id: String,
    pub expected_execution_generation: Option<u64>,
    pub requires_private_disclosure: bool,
    pub disclosure: Option<DisclosureCheckRequirement>,
    pub now: String,
}

/// Command to transition a queued `BotRun` into `running`, enforcing FIFO order,
/// per-bot room serialization and pre-execution authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartRunCommand {
    pub room_id: RoomId,
    pub run_id: String,
    pub expected_execution_generation: Option<u64>,
    pub disclosure: Option<DisclosureCheckRequirement>,
    pub now: String,
}

/// Command to park a `running` `BotRun` in `awaiting_approval` while retaining
/// the bot's single active room slot (R010).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkRunAwaitingApprovalCommand {
    pub room_id: RoomId,
    pub run_id: String,
    pub expected_execution_generation: u64,
    pub now: String,
}

/// Command to resume an `awaiting_approval` `BotRun` back to `running` after
/// rechecking room state, membership and generation fencing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeRunCommand {
    pub room_id: RoomId,
    pub run_id: String,
    pub expected_execution_generation: u64,
    pub disclosure: Option<DisclosureCheckRequirement>,
    pub now: String,
}

/// Command to atomically recheck authorization/disclosure, persist a bot reply
/// grouped under the turn's trigger message, record turn budget consumption, and
/// complete the `BotRun`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompleteRunAndPublishCommand {
    pub room_id: RoomId,
    pub run_id: String,
    pub expected_execution_generation: u64,
    pub kind: BotContributionKind,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub stance: Option<ContributionStance>,
    pub dissent: bool,
    pub evidence_ids: Vec<String>,
    pub linked_contribution_ids: Vec<ContributionId>,
    pub latency_ms: Option<u64>,
    pub latency_display: Option<String>,
    pub query: Option<String>,
    pub tool_calls_used: u32,
    pub tokens_used: u64,
    pub elapsed_ms: u64,
    pub requires_private_disclosure: bool,
    pub disclosure: Option<DisclosureCheckRequirement>,
    pub now: String,
}

/// Command to terminate a `queued`, `running`, or `awaiting_approval` `BotRun`
/// with `failed`, `timed_out`, `cancelled`, or `rejected_stale_generation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminateRunCommand {
    pub room_id: RoomId,
    pub run_id: String,
    pub expected_execution_generation: Option<u64>,
    pub terminal_status: RoomBotRunStatus,
    pub reason: MissingContributionReason,
    pub detail: String,
    pub tool_calls_used: u32,
    pub tokens_used: u64,
    pub elapsed_ms: u64,
    pub now: String,
}

/// Command to enqueue a coordinator synthesis `BotRun` once planned contributors
/// have settled with at least one usable contribution (R014).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueCoordinatorSynthesisCommand {
    pub room_id: RoomId,
    pub turn_id: String,
    pub coordinator_principal_id: PrincipalId,
    pub now: String,
}

/// Command to evaluate and commit final plan-based turn settlement (`complete`,
/// `partial`, `failed`, or `cancelled`) once all runs in the turn have settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettleTurnCommand {
    pub room_id: RoomId,
    pub turn_id: String,
    pub now: String,
}

/// Checks whether a run's elapsed time exceeds its configured `run_timeout_seconds`
/// (60s default per D007).
pub fn is_run_timed_out(
    started_at: &str,
    now: &str,
    run_timeout_seconds: u64,
) -> Result<bool, TurnStoreError> {
    let start_ms = parse_utc_epoch_millis(started_at)?;
    let now_ms = parse_utc_epoch_millis(now)?;
    let elapsed_ms = now_ms.saturating_sub(start_ms);
    let timeout_ms = run_timeout_seconds.saturating_mul(1_000);
    Ok(elapsed_ms >= timeout_ms)
}

/// Computes elapsed milliseconds between `started_at` and `now` (clamped at 0).
pub fn elapsed_millis_between(started_at: &str, now: &str) -> Result<u64, TurnStoreError> {
    let start_ms = parse_utc_epoch_millis(started_at)?;
    let now_ms = parse_utc_epoch_millis(now)?;
    Ok(now_ms.saturating_sub(start_ms))
}

// ============================================================================
// TurnStore
// ============================================================================

/// Cloneable SQLite store for durable room `Turn` and `BotRun` state machines.
#[derive(Debug, Clone)]
pub struct TurnStore {
    pool: SqlitePool,
}

impl TurnStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Lists turns in `room_id` visible within the caller's history boundary
    /// (`GET /api/v1/rooms/{room_id}/turns`).
    pub async fn list_turns(
        &self,
        query: ListTurnsQuery,
    ) -> Result<RoomTurnListRecord, TurnStoreError> {
        let now_epoch = parse_utc_epoch_secs(&query.now)?;
        let limit = match query.limit {
            None => DEFAULT_TURN_LIST_LIMIT,
            Some(v) if (1..=MAX_TURN_LIST_LIMIT).contains(&v) => v,
            Some(_) => {
                return Err(validation_error(
                    "limit",
                    "out_of_range",
                    "Turn list limit must be between 1 and 100.",
                ));
            }
        };

        let mut conn = self.pool.acquire().await?;
        let state = load_room_state_tx(&mut conn, &query.room_id).await?;
        let effective_status = effective_room_status(&state, now_epoch)?;
        let caller = load_active_caller_for_read(
            &mut conn,
            &query.room_id,
            &query.actor_principal_id,
            effective_status,
        )
        .await?;
        let visible_from = i64::try_from(caller.visible_from_seq)
            .map_err(|_| TurnStoreError::CorruptData("history_visible_from_seq overflow"))?;

        let turn_ids: Vec<String> = match query.status {
            Some(status) => {
                sqlx::query_scalar(
                    "SELECT turn_id FROM room_turns \
                     WHERE room_id = ? AND input_cutoff_seq >= ? AND status = ? \
                     ORDER BY created_at ASC, turn_id ASC \
                     LIMIT ?",
                )
                .bind(query.room_id.as_str())
                .bind(visible_from)
                .bind(status.as_str())
                .bind(i64::from(limit))
                .fetch_all(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_scalar(
                    "SELECT turn_id FROM room_turns \
                     WHERE room_id = ? AND input_cutoff_seq >= ? \
                     ORDER BY created_at ASC, turn_id ASC \
                     LIMIT ?",
                )
                .bind(query.room_id.as_str())
                .bind(visible_from)
                .bind(i64::from(limit))
                .fetch_all(&mut *conn)
                .await?
            }
        };

        let mut turns = Vec::with_capacity(turn_ids.len());
        for turn_id in turn_ids {
            turns.push(load_turn_record_tx(&mut conn, &query.room_id, &turn_id).await?);
        }

        Ok(RoomTurnListRecord {
            room_id: query.room_id.as_str().to_owned(),
            turns,
            watermark: WatermarkRecord {
                event_seq: state.last_event_sequence,
                captured_at: query.now,
            },
        })
    }

    /// Loads one authorized turn (`GET /api/v1/rooms/{room_id}/turns/{turn_id}`).
    pub async fn get_turn(
        &self,
        actor_principal_id: &PrincipalId,
        room_id: &RoomId,
        turn_id: &str,
        now: &str,
    ) -> Result<RoomTurnRecord, TurnStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        if !is_contract_identifier(turn_id) {
            return Err(validation_error(
                "turn_id",
                "invalid_identifier",
                "Turn identifier must match the contract identifier pattern.",
            ));
        }

        let mut conn = self.pool.acquire().await?;
        let state = load_room_state_tx(&mut conn, room_id).await?;
        let effective_status = effective_room_status(&state, now_epoch)?;
        let caller =
            load_active_caller_for_read(&mut conn, room_id, actor_principal_id, effective_status)
                .await?;

        let turn = load_turn_record_tx(&mut conn, room_id, turn_id).await?;
        if turn.input_cutoff_seq < caller.visible_from_seq {
            return Err(TurnStoreError::NotFound);
        }
        Ok(turn)
    }

    /// Internal scheduler read returning the full `RoomTurnRecord` alongside the
    /// room's current status and coordinator policy.
    pub async fn get_scheduler_turn(
        &self,
        room_id: &RoomId,
        turn_id: &str,
        now: &str,
    ) -> Result<SchedulerTurnSnapshot, TurnStoreError> {
        let now_epoch = parse_utc_epoch_secs(now)?;
        let mut conn = self.pool.acquire().await?;
        let state = load_room_state_tx(&mut conn, room_id).await?;
        let effective_status = effective_room_status(&state, now_epoch)?;
        let turn = load_turn_record_tx(&mut conn, room_id, turn_id).await?;
        Ok(SchedulerTurnSnapshot {
            turn,
            room_status: effective_status,
            reply_policy_mode: state.reply_policy_mode,
            coordinator_principal_id: state.coordinator_principal_id,
        })
    }

    /// Lists all active (`running`/`awaiting_approval`) and queued runs for one
    /// bot in one room in strict FIFO filing order (R010).
    pub async fn list_bot_queue(
        &self,
        room_id: &RoomId,
        bot_principal_id: &PrincipalId,
    ) -> Result<Vec<BotQueueEntryRecord>, TurnStoreError> {
        let mut conn = self.pool.acquire().await?;
        let rows: Vec<BotQueueRow> = sqlx::query_as(
            "SELECT r.run_id, r.turn_id, r.room_id, r.bot_principal_id, \
                    p.display_name AS bot_display_name, r.status, r.execution_generation, \
                    r.queue_position, r.input_cutoff_seq, t.trigger_contribution_id, r.created_at \
             FROM room_bot_runs r \
             JOIN room_turns t ON t.turn_id = r.turn_id AND t.room_id = r.room_id \
             JOIN principals p ON p.id = r.bot_principal_id \
             WHERE r.room_id = ? AND r.bot_principal_id = ? \
               AND r.status IN ('running', 'awaiting_approval', 'queued') \
             ORDER BY \
               CASE WHEN r.status IN ('running', 'awaiting_approval') THEN 0 ELSE 1 END ASC, \
               COALESCE(r.queue_position, 0) ASC, \
               r.created_at ASC, \
               r.run_id ASC",
        )
        .bind(room_id.as_str())
        .bind(bot_principal_id.as_str())
        .fetch_all(&mut *conn)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let status = RoomBotRunStatus::parse(&row.status)
                .ok_or(TurnStoreError::CorruptData("invalid room_bot_runs.status"))?;
            let queue_position = match row.queue_position {
                Some(v) => Some(non_neg_u64(v, "negative queue_position")?),
                None => None,
            };
            out.push(BotQueueEntryRecord {
                run_id: row.run_id,
                turn_id: row.turn_id,
                room_id: row.room_id,
                bot_principal_id: row.bot_principal_id,
                bot_display_name: row.bot_display_name,
                status,
                execution_generation: non_neg_u64(
                    row.execution_generation,
                    "negative execution_generation",
                )?,
                queue_position,
                input_cutoff_seq: non_neg_u64(row.input_cutoff_seq, "negative input_cutoff_seq")?,
                trigger_contribution_id: row.trigger_contribution_id,
                created_at: row.created_at,
            });
        }
        Ok(out)
    }

    /// Lists all non-terminal turns (`queued`, `running`, `awaiting_approval`),
    /// optionally scoped to one room, ordered in FIFO creation order.
    pub async fn list_active_turn_ids(
        &self,
        room_id: Option<&RoomId>,
    ) -> Result<Vec<(RoomId, String)>, TurnStoreError> {
        let mut conn = self.pool.acquire().await?;
        let rows: Vec<(String, String)> = match room_id {
            Some(rid) => {
                sqlx::query_as(
                    "SELECT room_id, turn_id FROM room_turns \
                     WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval') \
                     ORDER BY created_at ASC, turn_id ASC",
                )
                .bind(rid.as_str())
                .fetch_all(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_as(
                    "SELECT room_id, turn_id FROM room_turns \
                     WHERE status IN ('queued', 'running', 'awaiting_approval') \
                     ORDER BY created_at ASC, turn_id ASC",
                )
                .fetch_all(&mut *conn)
                .await?
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for (rid_str, tid) in rows {
            let rid = RoomId::parse(&rid_str)
                .map_err(|_| TurnStoreError::CorruptData("invalid room_id in room_turns"))?;
            out.push((rid, tid));
        }
        Ok(out)
    }

    /// Lists the FIFO head queued run for every `(room_id, bot_principal_id)`
    /// pair that currently has NO active (`running` or `awaiting_approval`) run
    /// in that room.
    pub async fn list_fifo_head_queued_runs(
        &self,
        room_id: Option<&RoomId>,
    ) -> Result<Vec<BotQueueEntryRecord>, TurnStoreError> {
        let mut conn = self.pool.acquire().await?;
        let rows: Vec<BotQueueRow> = match room_id {
            Some(rid) => {
                sqlx::query_as(
                    "SELECT r.run_id, r.turn_id, r.room_id, r.bot_principal_id, \
                            p.display_name AS bot_display_name, r.status, r.execution_generation, \
                            r.queue_position, r.input_cutoff_seq, t.trigger_contribution_id, r.created_at \
                     FROM room_bot_runs r \
                     JOIN room_turns t ON t.turn_id = r.turn_id AND t.room_id = r.room_id \
                     JOIN principals p ON p.id = r.bot_principal_id \
                     WHERE r.room_id = ? AND r.status = 'queued' \
                       AND NOT EXISTS ( \
                           SELECT 1 FROM room_bot_runs active \
                           WHERE active.room_id = r.room_id \
                             AND active.bot_principal_id = r.bot_principal_id \
                             AND active.status IN ('running', 'awaiting_approval') \
                       ) \
                     ORDER BY r.room_id ASC, r.bot_principal_id ASC, \
                              COALESCE(r.queue_position, 9223372036854775807) ASC, \
                              r.created_at ASC, r.run_id ASC",
                )
                .bind(rid.as_str())
                .fetch_all(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_as(
                    "SELECT r.run_id, r.turn_id, r.room_id, r.bot_principal_id, \
                            p.display_name AS bot_display_name, r.status, r.execution_generation, \
                            r.queue_position, r.input_cutoff_seq, t.trigger_contribution_id, r.created_at \
                     FROM room_bot_runs r \
                     JOIN room_turns t ON t.turn_id = r.turn_id AND t.room_id = r.room_id \
                     JOIN principals p ON p.id = r.bot_principal_id \
                     WHERE r.status = 'queued' \
                       AND NOT EXISTS ( \
                           SELECT 1 FROM room_bot_runs active \
                           WHERE active.room_id = r.room_id \
                             AND active.bot_principal_id = r.bot_principal_id \
                             AND active.status IN ('running', 'awaiting_approval') \
                       ) \
                     ORDER BY r.room_id ASC, r.bot_principal_id ASC, \
                              COALESCE(r.queue_position, 9223372036854775807) ASC, \
                              r.created_at ASC, r.run_id ASC",
                )
                .fetch_all(&mut *conn)
                .await?
            }
        };

        let mut seen_bot_room: BTreeSet<(String, String)> = BTreeSet::new();
        let mut heads = Vec::new();
        for row in rows {
            if !seen_bot_room.insert((row.room_id.clone(), row.bot_principal_id.clone())) {
                continue;
            }
            let status = RoomBotRunStatus::parse(&row.status)
                .ok_or(TurnStoreError::CorruptData("invalid room_bot_runs.status"))?;
            let queue_position = match row.queue_position {
                Some(v) => Some(non_neg_u64(v, "negative queue_position")?),
                None => None,
            };
            heads.push(BotQueueEntryRecord {
                run_id: row.run_id,
                turn_id: row.turn_id,
                room_id: row.room_id,
                bot_principal_id: row.bot_principal_id,
                bot_display_name: row.bot_display_name,
                status,
                execution_generation: non_neg_u64(
                    row.execution_generation,
                    "negative execution_generation",
                )?,
                queue_position,
                input_cutoff_seq: non_neg_u64(row.input_cutoff_seq, "negative input_cutoff_seq")?,
                trigger_contribution_id: row.trigger_contribution_id,
                created_at: row.created_at,
            });
        }
        Ok(heads)
    }

    /// Returns committed replies grouped under `trigger_contribution_id` in
    /// strict filing order (`message_order ASC`, R014).
    pub async fn list_trigger_replies(
        &self,
        room_id: &RoomId,
        trigger_contribution_id: &str,
    ) -> Result<Vec<ContributionRecord>, TurnStoreError> {
        let mut conn = self.pool.acquire().await?;
        let rows: Vec<MessageProjectionRow> = sqlx::query_as(
            "SELECT m.contribution_id, m.room_id, m.message_order, m.revision, \
                    m.author_principal_id, p.kind AS author_kind, p.display_name AS author_display_name, \
                    rmd.handle AS author_handle, \
                    m.contribution_kind, m.title, m.body, m.summary, m.status, m.stance, \
                    m.root_contribution_id, m.parent_contribution_id, \
                    m.audience_json, m.addressed_principal_ids_json, \
                    m.turn_id, m.bot_run_id, m.handoff_id, m.created_at \
             FROM room_messages m \
             JOIN principals p ON p.id = m.author_principal_id \
             LEFT JOIN room_member_details rmd \
               ON rmd.room_id = m.room_id AND rmd.principal_id = m.author_principal_id \
             WHERE m.room_id = ? AND m.parent_contribution_id = ? \
             ORDER BY m.message_order ASC",
        )
        .bind(room_id.as_str())
        .bind(trigger_contribution_id)
        .fetch_all(&mut *conn)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(project_message_row(&mut conn, room_id, &row).await?);
        }
        Ok(out)
    }

    /// Loads committed bot contributions belonging to `turn_id` in strict filing
    /// order (`message_order ASC`), excluding the human trigger message.
    pub async fn list_turn_contributions(
        &self,
        room_id: &RoomId,
        turn_id: &str,
    ) -> Result<Vec<ContributionRecord>, TurnStoreError> {
        let mut conn = self.pool.acquire().await?;
        let rows: Vec<MessageProjectionRow> = sqlx::query_as(
            "SELECT m.contribution_id, m.room_id, m.message_order, m.revision, \
                    m.author_principal_id, p.kind AS author_kind, p.display_name AS author_display_name, \
                    rmd.handle AS author_handle, \
                    m.contribution_kind, m.title, m.body, m.summary, m.status, m.stance, \
                    m.root_contribution_id, m.parent_contribution_id, \
                    m.audience_json, m.addressed_principal_ids_json, \
                    m.turn_id, m.bot_run_id, m.handoff_id, m.created_at \
             FROM room_messages m \
             JOIN principals p ON p.id = m.author_principal_id \
             LEFT JOIN room_member_details rmd \
               ON rmd.room_id = m.room_id AND rmd.principal_id = m.author_principal_id \
             WHERE m.room_id = ? AND m.turn_id = ? AND m.bot_run_id IS NOT NULL \
             ORDER BY m.message_order ASC",
        )
        .bind(room_id.as_str())
        .bind(turn_id)
        .fetch_all(&mut *conn)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(project_message_row(&mut conn, room_id, &row).await?);
        }
        Ok(out)
    }

    /// Delegates to [`MembershipStore::assemble_bounded_bot_context`] so parallel
    /// `BotRun`s share the exact `input_cutoff_seq` while strictly enforcing each
    /// bot's `history_visible_from_seq` without sharing private context (R005, R009).
    pub async fn load_bot_context_at_cutoff(
        &self,
        bot_principal_id: &PrincipalId,
        room_id: &RoomId,
        input_cutoff_seq: u64,
        now: &str,
    ) -> Result<BoundedBotContextRecord, TurnStoreError> {
        let membership = MembershipStore::new(self.pool.clone());
        membership
            .assemble_bounded_bot_context(bot_principal_id, room_id, input_cutoff_seq, now)
            .await
            .map_err(|err| match err {
                MembershipStoreError::RoomNotFound => TurnStoreError::RoomNotFound,
                MembershipStoreError::RoomExpired => TurnStoreError::RoomExpired,
                MembershipStoreError::Forbidden => TurnStoreError::AuthorizationDenied {
                    reason: MissingContributionReason::Removed,
                    detail: "bot is no longer an active authorized room member".to_owned(),
                },
                MembershipStoreError::NotFound => TurnStoreError::NotFound,
                MembershipStoreError::Storage(e) => TurnStoreError::Storage(e),
                MembershipStoreError::CorruptData(d) => TurnStoreError::CorruptData(d),
                MembershipStoreError::Validation(v) => TurnStoreError::Validation(v),
                MembershipStoreError::Conflict { code } => TurnStoreError::Conflict {
                    code,
                    detail: code.as_str().to_owned(),
                },
            })
    }

    /// Rechecks room status (active vs archived/expired), active bot membership
    /// & role, runtime bot disablement, and disclosure rights for `run_id`
    /// without mutating state (R009).
    pub async fn verify_run_authorization(
        &self,
        query: VerifyRunAuthQuery,
    ) -> Result<TurnExecutionAuthorization, TurnStoreError> {
        let now_epoch = parse_utc_epoch_secs(&query.now)?;
        let mut conn = self.pool.acquire().await?;
        let run = load_run_row_tx(&mut conn, &query.room_id, &query.run_id)
            .await?
            .ok_or(TurnStoreError::NotFound)?;
        let current_gen = non_neg_u64(run.execution_generation, "negative execution_generation")?;
        if let Some(expected_gen) = query.expected_execution_generation {
            if expected_gen != current_gen {
                return Err(TurnStoreError::StaleExecutionGeneration {
                    run_id: query.run_id,
                    expected: expected_gen,
                    actual: current_gen,
                });
            }
        }
        let bot_pid = PrincipalId::parse(&run.bot_principal_id)
            .map_err(|_| TurnStoreError::CorruptData("invalid bot_principal_id"))?;
        recheck_bot_execution_authority_tx(
            &mut conn,
            &query.room_id,
            &bot_pid,
            now_epoch,
            query.requires_private_disclosure,
            query.disclosure.as_ref(),
        )
        .await
    }

    /// Atomically transitions a FIFO-head queued `BotRun` into `running`,
    /// enforcing:
    /// - room active (not archived or expired)
    /// - active bot membership & dispatch permission
    /// - disclosure rights (when required)
    /// - at most one active (`running` or `awaiting_approval`) run per bot per room (R010)
    /// - strict FIFO filing order within `(room_id, bot_principal_id)`
    pub async fn start_run(
        &self,
        cmd: StartRunCommand,
    ) -> Result<RunTransitionReceipt, TurnStoreError> {
        let now_epoch = parse_utc_epoch_secs(&cmd.now)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let run = load_run_row_tx(&mut tx, &cmd.room_id, &cmd.run_id)
            .await?
            .ok_or(TurnStoreError::NotFound)?;
        let current_status = RoomBotRunStatus::parse(&run.status)
            .ok_or(TurnStoreError::CorruptData("invalid room_bot_runs.status"))?;
        let current_gen = non_neg_u64(run.execution_generation, "negative execution_generation")?;

        if let Some(expected_gen) = cmd.expected_execution_generation {
            if expected_gen != current_gen {
                return Err(TurnStoreError::StaleExecutionGeneration {
                    run_id: cmd.run_id,
                    expected: expected_gen,
                    actual: current_gen,
                });
            }
        }
        if current_status != RoomBotRunStatus::Queued {
            return Err(TurnStoreError::IllegalStateTransition {
                entity: "bot_run",
                from: current_status.as_str().to_owned(),
                to: RoomBotRunStatus::Running.as_str().to_owned(),
            });
        }

        let bot_pid = PrincipalId::parse(&run.bot_principal_id)
            .map_err(|_| TurnStoreError::CorruptData("invalid bot_principal_id"))?;

        // 1. Pre-execution recheck of room state, membership and disclosure rights.
        recheck_bot_execution_authority_tx(
            &mut tx,
            &cmd.room_id,
            &bot_pid,
            now_epoch,
            false,
            cmd.disclosure.as_ref(),
        )
        .await?;

        // 2. Enforce at most one active run per bot per room (including awaiting_approval).
        if let Some((active_run_id, active_turn_id, active_status_str)) =
            find_active_bot_run_in_room_tx(&mut tx, &cmd.room_id, &bot_pid).await?
        {
            let active_status = RoomBotRunStatus::parse(&active_status_str)
                .ok_or(TurnStoreError::CorruptData("invalid active run status"))?;
            return Err(TurnStoreError::BotBusyInRoom {
                room_id: cmd.room_id.as_str().to_owned(),
                bot_principal_id: bot_pid.as_str().to_owned(),
                active_run_id,
                active_turn_id,
                active_status,
            });
        }

        // 3. Enforce strict FIFO filing order for this bot in this room.
        if let Some(head_run_id) =
            find_fifo_head_queued_run_tx(&mut tx, &cmd.room_id, &bot_pid).await?
        {
            if head_run_id != run.run_id {
                return Err(TurnStoreError::OutOfFifoOrder {
                    room_id: cmd.room_id.as_str().to_owned(),
                    bot_principal_id: bot_pid.as_str().to_owned(),
                    requested_run_id: run.run_id,
                    head_run_id,
                });
            }
        }

        // 4. Transition run `queued -> running`, clear `queue_position`, set `started_at`.
        let next_run_rev = run
            .revision
            .checked_add(1)
            .ok_or(TurnStoreError::CorruptData("run revision overflow"))?;
        sqlx::query(
            "UPDATE room_bot_runs SET \
                 status = 'running', \
                 revision = ?, \
                 queue_position = NULL, \
                 started_at = ? \
             WHERE run_id = ? AND room_id = ? AND status = 'queued'",
        )
        .bind(next_run_rev)
        .bind(&cmd.now)
        .bind(&run.run_id)
        .bind(cmd.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        let (_, mut last_event_seq) = advance_room_head(&mut tx, &cmd.room_id, false).await?;
        ensure_room_scoped_resource(&mut tx, &cmd.room_id, &run.run_id, &cmd.now).await?;
        let run_payload = build_bot_run_event_payload(
            &run.run_id,
            &run.turn_id,
            &run.bot_principal_id,
            RoomBotRunStatus::Running,
            next_run_rev,
            run.execution_generation,
            None,
            None,
            None,
        )?;
        append_durable_event(
            &mut tx,
            &cmd.room_id,
            last_event_seq,
            "bot.run.updated",
            &run.run_id,
            next_run_rev,
            "system",
            None,
            &cmd.now,
            &run_payload,
        )
        .await?;

        // 5. Compact remaining queued runs for `(room_id, bot_principal_id)` so visible
        //    `queue_position` stays contiguous 1, 2, ... in FIFO order.
        if let Some(seq) =
            compact_bot_queue_positions_tx(&mut tx, &cmd.room_id, &bot_pid, &cmd.now).await?
        {
            last_event_seq = seq;
        }

        // 6. Reflect active work in bot availability status.
        update_bot_availability_tx(&mut tx, &cmd.room_id, &bot_pid).await?;

        // 7. Transition parent turn `queued | awaiting_approval -> running` if needed.
        if let Some(seq) =
            sync_active_turn_status_tx(&mut tx, &cmd.room_id, &run.turn_id, &cmd.now).await?
        {
            last_event_seq = seq;
        }

        let updated_turn = load_turn_record_tx(&mut tx, &cmd.room_id, &run.turn_id).await?;
        let updated_run = updated_turn
            .runs
            .iter()
            .find(|r| r.run_id == run.run_id)
            .cloned()
            .ok_or(TurnStoreError::CorruptData("started run missing from turn"))?;

        tx.commit().await?;
        Ok(RunTransitionReceipt {
            run: updated_run,
            turn: updated_turn,
            event_seq: non_neg_u64(last_event_seq, "negative event_seq")?,
        })
    }

    /// Transitions a `running` `BotRun` to `awaiting_approval` while keeping the
    /// bot's active room slot occupied so overlapping turns stay visibly queued
    /// (R010, R013).
    pub async fn mark_run_awaiting_approval(
        &self,
        cmd: MarkRunAwaitingApprovalCommand,
    ) -> Result<RunTransitionReceipt, TurnStoreError> {
        let _ = parse_utc_epoch_secs(&cmd.now)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let run = load_run_row_tx(&mut tx, &cmd.room_id, &cmd.run_id)
            .await?
            .ok_or(TurnStoreError::NotFound)?;
        let current_status = RoomBotRunStatus::parse(&run.status)
            .ok_or(TurnStoreError::CorruptData("invalid room_bot_runs.status"))?;
        let current_gen = non_neg_u64(run.execution_generation, "negative execution_generation")?;

        if cmd.expected_execution_generation != current_gen {
            return Err(TurnStoreError::StaleExecutionGeneration {
                run_id: cmd.run_id,
                expected: cmd.expected_execution_generation,
                actual: current_gen,
            });
        }
        if !current_status.can_transition_to(RoomBotRunStatus::AwaitingApproval) {
            return Err(TurnStoreError::IllegalStateTransition {
                entity: "bot_run",
                from: current_status.as_str().to_owned(),
                to: RoomBotRunStatus::AwaitingApproval.as_str().to_owned(),
            });
        }

        let next_run_rev = run
            .revision
            .checked_add(1)
            .ok_or(TurnStoreError::CorruptData("run revision overflow"))?;
        sqlx::query(
            "UPDATE room_bot_runs SET status = 'awaiting_approval', revision = ? \
             WHERE run_id = ? AND room_id = ? AND status = 'running'",
        )
        .bind(next_run_rev)
        .bind(&run.run_id)
        .bind(cmd.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        let (_, mut last_event_seq) = advance_room_head(&mut tx, &cmd.room_id, false).await?;
        let run_payload = build_bot_run_event_payload(
            &run.run_id,
            &run.turn_id,
            &run.bot_principal_id,
            RoomBotRunStatus::AwaitingApproval,
            next_run_rev,
            run.execution_generation,
            None,
            None,
            None,
        )?;
        append_durable_event(
            &mut tx,
            &cmd.room_id,
            last_event_seq,
            "bot.run.updated",
            &run.run_id,
            next_run_rev,
            "system",
            None,
            &cmd.now,
            &run_payload,
        )
        .await?;

        let bot_pid = PrincipalId::parse(&run.bot_principal_id)
            .map_err(|_| TurnStoreError::CorruptData("invalid bot_principal_id"))?;
        update_bot_availability_tx(&mut tx, &cmd.room_id, &bot_pid).await?;

        if let Some(seq) =
            sync_active_turn_status_tx(&mut tx, &cmd.room_id, &run.turn_id, &cmd.now).await?
        {
            last_event_seq = seq;
        }

        let updated_turn = load_turn_record_tx(&mut tx, &cmd.room_id, &run.turn_id).await?;
        let updated_run = updated_turn
            .runs
            .iter()
            .find(|r| r.run_id == run.run_id)
            .cloned()
            .ok_or(TurnStoreError::CorruptData(
                "awaiting_approval run missing from turn",
            ))?;

        tx.commit().await?;
        Ok(RunTransitionReceipt {
            run: updated_run,
            turn: updated_turn,
            event_seq: non_neg_u64(last_event_seq, "negative event_seq")?,
        })
    }

    /// Resumes an `awaiting_approval` `BotRun` back to `running` after rechecking
    /// room state, membership, disclosure rights and `execution_generation`.
    pub async fn resume_run_after_approval(
        &self,
        cmd: ResumeRunCommand,
    ) -> Result<RunTransitionReceipt, TurnStoreError> {
        let now_epoch = parse_utc_epoch_secs(&cmd.now)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let run = load_run_row_tx(&mut tx, &cmd.room_id, &cmd.run_id)
            .await?
            .ok_or(TurnStoreError::NotFound)?;
        let current_status = RoomBotRunStatus::parse(&run.status)
            .ok_or(TurnStoreError::CorruptData("invalid room_bot_runs.status"))?;
        let current_gen = non_neg_u64(run.execution_generation, "negative execution_generation")?;

        if cmd.expected_execution_generation != current_gen {
            return Err(TurnStoreError::StaleExecutionGeneration {
                run_id: cmd.run_id,
                expected: cmd.expected_execution_generation,
                actual: current_gen,
            });
        }
        if current_status != RoomBotRunStatus::AwaitingApproval {
            return Err(TurnStoreError::IllegalStateTransition {
                entity: "bot_run",
                from: current_status.as_str().to_owned(),
                to: RoomBotRunStatus::Running.as_str().to_owned(),
            });
        }

        let bot_pid = PrincipalId::parse(&run.bot_principal_id)
            .map_err(|_| TurnStoreError::CorruptData("invalid bot_principal_id"))?;
        recheck_bot_execution_authority_tx(
            &mut tx,
            &cmd.room_id,
            &bot_pid,
            now_epoch,
            false,
            cmd.disclosure.as_ref(),
        )
        .await?;

        let next_run_rev = run
            .revision
            .checked_add(1)
            .ok_or(TurnStoreError::CorruptData("run revision overflow"))?;
        sqlx::query(
            "UPDATE room_bot_runs SET status = 'running', revision = ? \
             WHERE run_id = ? AND room_id = ? AND status = 'awaiting_approval'",
        )
        .bind(next_run_rev)
        .bind(&run.run_id)
        .bind(cmd.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        let (_, mut last_event_seq) = advance_room_head(&mut tx, &cmd.room_id, false).await?;
        let run_payload = build_bot_run_event_payload(
            &run.run_id,
            &run.turn_id,
            &run.bot_principal_id,
            RoomBotRunStatus::Running,
            next_run_rev,
            run.execution_generation,
            None,
            None,
            None,
        )?;
        append_durable_event(
            &mut tx,
            &cmd.room_id,
            last_event_seq,
            "bot.run.updated",
            &run.run_id,
            next_run_rev,
            "system",
            None,
            &cmd.now,
            &run_payload,
        )
        .await?;

        update_bot_availability_tx(&mut tx, &cmd.room_id, &bot_pid).await?;
        if let Some(seq) =
            sync_active_turn_status_tx(&mut tx, &cmd.room_id, &run.turn_id, &cmd.now).await?
        {
            last_event_seq = seq;
        }

        let updated_turn = load_turn_record_tx(&mut tx, &cmd.room_id, &run.turn_id).await?;
        let updated_run = updated_turn
            .runs
            .iter()
            .find(|r| r.run_id == run.run_id)
            .cloned()
            .ok_or(TurnStoreError::CorruptData("resumed run missing from turn"))?;

        tx.commit().await?;
        Ok(RunTransitionReceipt {
            run: updated_run,
            turn: updated_turn,
            event_seq: non_neg_u64(last_event_seq, "negative event_seq")?,
        })
    }

    /// Atomically rechecks room state, membership, disclosure rights,
    /// `execution_generation`, and shared turn budgets before persisting the
    /// bot's reply grouped under the turn's trigger message and transitioning
    /// the `BotRun` to `completed` (R009, R013, R014).
    pub async fn complete_run_and_publish(
        &self,
        cmd: CompleteRunAndPublishCommand,
    ) -> Result<CompletedRunReceipt, TurnStoreError> {
        let now_epoch = parse_utc_epoch_secs(&cmd.now)?;
        validate_reply_body(&cmd.body)?;
        for eid in &cmd.evidence_ids {
            if !is_contract_identifier(eid) {
                return Err(validation_error(
                    "evidence_ids",
                    "invalid_identifier",
                    "Evidence identifiers must match the contract identifier pattern.",
                ));
            }
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run_row_tx(&mut tx, &cmd.room_id, &cmd.run_id)
            .await?
            .ok_or(TurnStoreError::NotFound)?;
        let current_status = RoomBotRunStatus::parse(&run.status)
            .ok_or(TurnStoreError::CorruptData("invalid room_bot_runs.status"))?;
        let current_gen = non_neg_u64(run.execution_generation, "negative execution_generation")?;

        if cmd.expected_execution_generation != current_gen {
            return Err(TurnStoreError::StaleExecutionGeneration {
                run_id: cmd.run_id,
                expected: cmd.expected_execution_generation,
                actual: current_gen,
            });
        }
        if current_status != RoomBotRunStatus::Running {
            return Err(TurnStoreError::IllegalStateTransition {
                entity: "bot_run",
                from: current_status.as_str().to_owned(),
                to: RoomBotRunStatus::Completed.as_str().to_owned(),
            });
        }

        let turn_row = load_turn_row_tx(&mut tx, &cmd.room_id, &run.turn_id)
            .await?
            .ok_or(TurnStoreError::CorruptData("parent turn missing"))?;
        let turn_status = RoomTurnStatus::parse(&turn_row.status)
            .ok_or(TurnStoreError::CorruptData("invalid room_turns.status"))?;
        if turn_status.is_terminal() {
            return Err(TurnStoreError::IllegalStateTransition {
                entity: "turn",
                from: turn_status.as_str().to_owned(),
                to: "completed_run".to_owned(),
            });
        }

        let bot_pid = PrincipalId::parse(&run.bot_principal_id)
            .map_err(|_| TurnStoreError::CorruptData("invalid bot_principal_id"))?;

        // 1. Pre-publication recheck of room state, membership and disclosure rights.
        let auth = recheck_bot_execution_authority_tx(
            &mut tx,
            &cmd.room_id,
            &bot_pid,
            now_epoch,
            cmd.requires_private_disclosure,
            cmd.disclosure.as_ref(),
        )
        .await?;

        // 2. Shared turn budget check (tool calls + tokens).
        let next_turn_tools = turn_row
            .tool_calls_used
            .checked_add(i64::from(cmd.tool_calls_used))
            .ok_or(TurnStoreError::CorruptData("tool_calls_used overflow"))?;
        if next_turn_tools > turn_row.max_tool_calls {
            return Err(TurnStoreError::Conflict {
                code: RoomConflictCode::BudgetExceeded,
                detail: format!(
                    "turn tool calls ({next_turn_tools}) exceed room ceiling ({})",
                    turn_row.max_tool_calls
                ),
            });
        }
        let tokens_delta_i64 = i64::try_from(cmd.tokens_used)
            .map_err(|_| TurnStoreError::CorruptData("tokens_used out of range"))?;
        let next_turn_tokens = turn_row
            .tokens_used
            .checked_add(tokens_delta_i64)
            .ok_or(TurnStoreError::CorruptData("tokens_used overflow"))?;
        if next_turn_tokens > turn_row.token_budget {
            return Err(TurnStoreError::Conflict {
                code: RoomConflictCode::BudgetExceeded,
                detail: format!(
                    "turn tokens ({next_turn_tokens}) exceed room budget ({})",
                    turn_row.token_budget
                ),
            });
        }

        // 3. Persist bot reply grouped under the turn's trigger contribution in
        //    strict filing order (`message_order ASC`), preserving one-level threading.
        let trigger_id = ContributionId::parse(&turn_row.trigger_contribution_id)
            .map_err(|_| TurnStoreError::CorruptData("invalid trigger_contribution_id"))?;
        let trigger_row = load_parent_message_tx(&mut tx, &cmd.room_id, &trigger_id)
            .await?
            .ok_or(TurnStoreError::CorruptData(
                "turn trigger contribution missing",
            ))?;
        let trigger_ref = parent_row_to_domain_ref(&cmd.room_id, &trigger_row)?;

        let (_, msg_room_seq) = advance_room_head(&mut tx, &cmd.room_id, true).await?;
        let message_order = next_message_order_tx(&mut tx, &cmd.room_id).await?;
        let contribution_id = derive_bot_contribution_id(
            &mut tx,
            &cmd.room_id,
            &bot_pid,
            msg_room_seq,
            message_order,
        )
        .await?;
        let thread_link = resolve_thread_link(&contribution_id, &cmd.room_id, Some(&trigger_ref))
            .map_err(|_| {
            TurnStoreError::CorruptData("failed to resolve trigger thread link")
        })?;

        let stored_root_id = thread_link.root_contribution_id.as_str().to_owned();
        let stored_parent_id = trigger_id.as_str().to_owned();
        let audience_summaries = load_active_audience_summaries_tx(&mut tx, &cmd.room_id).await?;
        let audience_json = serde_json::to_string(&audience_summaries)
            .map_err(|_| TurnStoreError::CorruptData("failed to serialize audience"))?;

        let bot_handle: Option<String> = sqlx::query_scalar(
            "SELECT handle FROM room_member_details WHERE room_id = ? AND principal_id = ?",
        )
        .bind(cmd.room_id.as_str())
        .bind(bot_pid.as_str())
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        let author_summary = PrincipalSummaryRecord {
            principal_id: bot_pid.as_str().to_owned(),
            kind: "bot".to_owned(),
            display_name: auth.bot_display_name.clone(),
            handle: bot_handle
                .or_else(|| Some(format!("@{}", derive_member_handle(bot_pid.as_str())))),
        };
        let stance_str = cmd.stance.map(ContributionStance::as_str);

        let handoff_id: Option<String> = sqlx::query_scalar(
            "SELECT handoff_id FROM room_handoffs \
             WHERE room_id = ? AND turn_id = ? AND child_run_id = ? \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(cmd.room_id.as_str())
        .bind(&run.turn_id)
        .bind(&run.run_id)
        .fetch_optional(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO room_messages ( \
                 contribution_id, room_id, room_seq, message_order, revision, \
                 author_principal_id, contribution_kind, title, body, summary, status, \
                 stance, root_contribution_id, parent_contribution_id, addressing_mode, \
                 audience_json, addressed_principal_ids_json, turn_id, bot_run_id, \
                 handoff_id, starter_id, created_at \
             ) VALUES (?, ?, ?, ?, 1, ?, ?, ?, ?, ?, 'filed', ?, ?, ?, 'default_policy', ?, '[]', ?, ?, ?, NULL, ?)",
        )
        .bind(contribution_id.as_str())
        .bind(cmd.room_id.as_str())
        .bind(msg_room_seq)
        .bind(message_order)
        .bind(bot_pid.as_str())
        .bind(cmd.kind.as_str())
        .bind(&cmd.title)
        .bind(&cmd.body)
        .bind(&cmd.summary)
        .bind(stance_str)
        .bind(&stored_root_id)
        .bind(&stored_parent_id)
        .bind(&audience_json)
        .bind(&run.turn_id)
        .bind(&run.run_id)
        .bind(handoff_id.as_deref())
        .bind(&cmd.now)
        .execute(&mut *tx)
        .await?;

        insert_message_search_document(
            &mut tx,
            &cmd.room_id,
            contribution_id.as_str(),
            msg_room_seq,
            Some(bot_pid.as_str()),
            &author_summary.display_name,
            &cmd.title,
            &cmd.body,
            &cmd.now,
        )
        .await?;

        ensure_room_scoped_resource(&mut tx, &cmd.room_id, contribution_id.as_str(), &cmd.now)
            .await?;

        let linked_ids: Vec<String> = cmd
            .linked_contribution_ids
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect();
        let is_dissent = cmd.dissent || cmd.stance == Some(ContributionStance::Challenges);
        let dispatch_meta = StoredDispatchMetadata {
            evidence_ids: cmd.evidence_ids.clone(),
            linked_contribution_ids: linked_ids.clone(),
            latency_ms: cmd.latency_ms,
            latency_display: cmd.latency_display.clone(),
            dissent: is_dissent,
            query: cmd.query.clone(),
        };
        let meta_json = serde_json::to_string(&dispatch_meta)
            .map_err(|_| TurnStoreError::CorruptData("failed to serialize dispatch metadata"))?;
        sqlx::query(
            "INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) \
             VALUES (?, ?, 1, ?, ?)",
        )
        .bind(contribution_id.as_str())
        .bind(cmd.room_id.as_str())
        .bind(&meta_json)
        .bind(&cmd.now)
        .execute(&mut *tx)
        .await?;

        let msg_event_payload = serde_json::json!({
            "contribution_id": contribution_id.as_str(),
            "order": non_neg_u64(message_order, "negative message_order")?,
            "author_principal_id": bot_pid.as_str(),
            "author_kind": "bot",
            "contribution_kind": cmd.kind.as_str(),
            "revision": 1,
            "root_contribution_id": &stored_root_id,
            "parent_contribution_id": &stored_parent_id,
            "turn_id": &run.turn_id,
            "addressed_principal_ids": [],
        });
        append_durable_event(
            &mut tx,
            &cmd.room_id,
            msg_room_seq,
            "message.created",
            contribution_id.as_str(),
            1,
            "mutation",
            Some(&bot_pid),
            &cmd.now,
            &msg_event_payload,
        )
        .await?;

        // 4. Transition run `running -> completed` with linked `contribution_id`.
        let next_run_rev = run
            .revision
            .checked_add(1)
            .ok_or(TurnStoreError::CorruptData("run revision overflow"))?;
        sqlx::query(
            "UPDATE room_bot_runs SET \
                 status = 'completed', \
                 revision = ?, \
                 queue_position = NULL, \
                 contribution_id = ?, \
                 tool_calls_used = ?, \
                 tokens_used = ?, \
                 completed_at = ? \
             WHERE run_id = ? AND room_id = ? AND status = 'running'",
        )
        .bind(next_run_rev)
        .bind(contribution_id.as_str())
        .bind(i64::from(cmd.tool_calls_used))
        .bind(tokens_delta_i64)
        .bind(&cmd.now)
        .bind(&run.run_id)
        .bind(cmd.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        // 5. Update turn budget usage (and synthesis pointer if this is a synthesis).
        let elapsed_i64 = i64::try_from(cmd.elapsed_ms)
            .map_err(|_| TurnStoreError::CorruptData("elapsed_ms out of range"))?;
        let next_elapsed = turn_row.elapsed_ms.max(elapsed_i64);
        let synthesis_id = if cmd.kind == BotContributionKind::Synthesis {
            Some(contribution_id.as_str())
        } else {
            turn_row.coordinator_synthesis_contribution_id.as_deref()
        };
        sqlx::query(
            "UPDATE room_turns SET \
                 tool_calls_used = ?, \
                 tokens_used = ?, \
                 elapsed_ms = ?, \
                 coordinator_synthesis_contribution_id = ?, \
                 updated_at = ? \
             WHERE turn_id = ? AND room_id = ?",
        )
        .bind(next_turn_tools)
        .bind(next_turn_tokens)
        .bind(next_elapsed)
        .bind(synthesis_id)
        .bind(&cmd.now)
        .bind(&run.turn_id)
        .bind(cmd.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        if let Some(hid) = handoff_id.as_deref() {
            sqlx::query(
                "UPDATE room_handoffs SET status = 'completed', result_contribution_id = ? \
                 WHERE handoff_id = ? AND room_id = ? AND status = 'accepted'",
            )
            .bind(contribution_id.as_str())
            .bind(hid)
            .bind(cmd.room_id.as_str())
            .execute(&mut *tx)
            .await?;
        }

        let (_, mut last_event_seq) = advance_room_head(&mut tx, &cmd.room_id, false).await?;
        let run_payload = build_bot_run_event_payload(
            &run.run_id,
            &run.turn_id,
            &run.bot_principal_id,
            RoomBotRunStatus::Completed,
            next_run_rev,
            run.execution_generation,
            None,
            Some(contribution_id.as_str()),
            None,
        )?;
        append_durable_event(
            &mut tx,
            &cmd.room_id,
            last_event_seq,
            "bot.run.updated",
            &run.run_id,
            next_run_rev,
            "system",
            Some(&bot_pid),
            &cmd.now,
            &run_payload,
        )
        .await?;

        update_bot_availability_tx(&mut tx, &cmd.room_id, &bot_pid).await?;
        if let Some(seq) =
            sync_active_turn_status_tx(&mut tx, &cmd.room_id, &run.turn_id, &cmd.now).await?
        {
            last_event_seq = seq;
        }

        sqlx::query("UPDATE room_settings SET updated_at = ? WHERE room_id = ?")
            .bind(&cmd.now)
            .bind(cmd.room_id.as_str())
            .execute(&mut *tx)
            .await?;

        let handoff_summary = match handoff_id.as_deref() {
            Some(hid) => load_handoff_summary_tx(&mut tx, &cmd.room_id, hid).await?,
            None => None,
        };
        let updated_turn = load_turn_record_tx(&mut tx, &cmd.room_id, &run.turn_id).await?;
        let updated_run = updated_turn
            .runs
            .iter()
            .find(|r| r.run_id == run.run_id)
            .cloned()
            .ok_or(TurnStoreError::CorruptData(
                "completed run missing from turn",
            ))?;

        tx.commit().await?;

        let contribution = ContributionRecord {
            contribution_id: contribution_id.as_str().to_owned(),
            room_id: cmd.room_id.as_str().to_owned(),
            order: non_neg_u64(message_order, "negative message_order")?,
            author: author_summary,
            kind: cmd.kind.as_str().to_owned(),
            title: cmd.title,
            summary: cmd.summary,
            body: cmd.body,
            status: "filed".to_owned(),
            stance: stance_str.map(str::to_owned),
            revision: 1,
            created_at: cmd.now,
            evidence_ids: cmd.evidence_ids,
            linked_contribution_ids: if linked_ids.is_empty() {
                None
            } else {
                Some(linked_ids)
            },
            latency_ms: cmd.latency_ms,
            latency_display: cmd.latency_display,
            dissent: Some(is_dissent),
            query: cmd.query,
            root_contribution_id: Some(stored_root_id),
            parent_contribution_id: Some(stored_parent_id),
            audience: audience_summaries,
            addressed_principal_ids: Vec::new(),
            turn_id: Some(run.turn_id),
            bot_run_id: Some(run.run_id),
            handoff: handoff_summary,
            pinned_by_me: false,
            pinned_in_room: false,
            in_collapsed_thread: None,
            linked_briefing_artifact_id: None,
            humans_only: None,
        };

        Ok(CompletedRunReceipt {
            run: updated_run,
            contribution,
            turn: updated_turn,
            event_seq: non_neg_u64(last_event_seq, "negative event_seq")?,
        })
    }

    /// Terminates a non-terminal `BotRun` with `failed`, `timed_out`,
    /// `cancelled`, or `rejected_stale_generation`, fencing late outputs by
    /// advancing `execution_generation` on `timed_out` and `cancelled`.
    pub async fn terminate_run(
        &self,
        cmd: TerminateRunCommand,
    ) -> Result<RunTransitionReceipt, TurnStoreError> {
        let _ = parse_utc_epoch_secs(&cmd.now)?;
        if !matches!(
            cmd.terminal_status,
            RoomBotRunStatus::Failed
                | RoomBotRunStatus::TimedOut
                | RoomBotRunStatus::Cancelled
                | RoomBotRunStatus::RejectedStaleGeneration
        ) {
            return Err(validation_error(
                "terminal_status",
                "invalid_terminal_status",
                "terminate_run requires failed, timed_out, cancelled, or rejected_stale_generation.",
            ));
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run_row_tx(&mut tx, &cmd.room_id, &cmd.run_id)
            .await?
            .ok_or(TurnStoreError::NotFound)?;
        let current_status = RoomBotRunStatus::parse(&run.status)
            .ok_or(TurnStoreError::CorruptData("invalid room_bot_runs.status"))?;
        let current_gen = non_neg_u64(run.execution_generation, "negative execution_generation")?;

        if let Some(expected_gen) = cmd.expected_execution_generation {
            if expected_gen != current_gen {
                return Err(TurnStoreError::StaleExecutionGeneration {
                    run_id: cmd.run_id,
                    expected: expected_gen,
                    actual: current_gen,
                });
            }
        }
        if !current_status.can_transition_to(cmd.terminal_status) {
            return Err(TurnStoreError::IllegalStateTransition {
                entity: "bot_run",
                from: current_status.as_str().to_owned(),
                to: cmd.terminal_status.as_str().to_owned(),
            });
        }

        let next_run_rev = run
            .revision
            .checked_add(1)
            .ok_or(TurnStoreError::CorruptData("run revision overflow"))?;
        let next_gen = if matches!(
            cmd.terminal_status,
            RoomBotRunStatus::TimedOut
                | RoomBotRunStatus::Cancelled
                | RoomBotRunStatus::RejectedStaleGeneration
        ) {
            run.execution_generation
                .checked_add(1)
                .ok_or(TurnStoreError::CorruptData("execution_generation overflow"))?
        } else {
            run.execution_generation
        };

        let encoded_reason = format_encoded_failure_reason(cmd.reason, &cmd.detail);
        let tokens_i64 = i64::try_from(cmd.tokens_used).unwrap_or(i64::MAX);
        sqlx::query(
            "UPDATE room_bot_runs SET \
                 status = ?, \
                 revision = ?, \
                 execution_generation = ?, \
                 queue_position = NULL, \
                 failure_reason = ?, \
                 tool_calls_used = ?, \
                 tokens_used = ?, \
                 completed_at = ? \
             WHERE run_id = ? AND room_id = ?",
        )
        .bind(cmd.terminal_status.as_str())
        .bind(next_run_rev)
        .bind(next_gen)
        .bind(&encoded_reason)
        .bind(i64::from(cmd.tool_calls_used))
        .bind(tokens_i64)
        .bind(&cmd.now)
        .bind(&run.run_id)
        .bind(cmd.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        // Record consumed turn budgets clamped to turn caps so budget-failure
        // termination never fails SQLite CHECK constraints.
        let turn_row = load_turn_row_tx(&mut tx, &cmd.room_id, &run.turn_id)
            .await?
            .ok_or(TurnStoreError::CorruptData("parent turn missing"))?;
        let clamped_tools = turn_row
            .tool_calls_used
            .saturating_add(i64::from(cmd.tool_calls_used))
            .min(turn_row.max_tool_calls);
        let clamped_tokens = turn_row
            .tokens_used
            .saturating_add(tokens_i64)
            .min(turn_row.token_budget);
        let elapsed_i64 = i64::try_from(cmd.elapsed_ms).unwrap_or(i64::MAX);
        let next_elapsed = turn_row.elapsed_ms.max(elapsed_i64);
        sqlx::query(
            "UPDATE room_turns SET \
                 tool_calls_used = ?, \
                 tokens_used = ?, \
                 elapsed_ms = ?, \
                 updated_at = ? \
             WHERE turn_id = ? AND room_id = ?",
        )
        .bind(clamped_tools)
        .bind(clamped_tokens)
        .bind(next_elapsed)
        .bind(&cmd.now)
        .bind(&run.turn_id)
        .bind(cmd.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        let (_, mut last_event_seq) = advance_room_head(&mut tx, &cmd.room_id, false).await?;
        let run_payload = build_bot_run_event_payload(
            &run.run_id,
            &run.turn_id,
            &run.bot_principal_id,
            cmd.terminal_status,
            next_run_rev,
            next_gen,
            None,
            None,
            Some(&encoded_reason),
        )?;
        append_durable_event(
            &mut tx,
            &cmd.room_id,
            last_event_seq,
            "bot.run.updated",
            &run.run_id,
            next_run_rev,
            "system",
            None,
            &cmd.now,
            &run_payload,
        )
        .await?;

        let bot_pid = PrincipalId::parse(&run.bot_principal_id)
            .map_err(|_| TurnStoreError::CorruptData("invalid bot_principal_id"))?;
        if current_status == RoomBotRunStatus::Queued {
            if let Some(seq) =
                compact_bot_queue_positions_tx(&mut tx, &cmd.room_id, &bot_pid, &cmd.now).await?
            {
                last_event_seq = seq;
            }
        }
        update_bot_availability_tx(&mut tx, &cmd.room_id, &bot_pid).await?;
        if let Some(seq) =
            sync_active_turn_status_tx(&mut tx, &cmd.room_id, &run.turn_id, &cmd.now).await?
        {
            last_event_seq = seq;
        }

        let updated_turn = load_turn_record_tx(&mut tx, &cmd.room_id, &run.turn_id).await?;
        let updated_run = updated_turn
            .runs
            .iter()
            .find(|r| r.run_id == run.run_id)
            .cloned()
            .ok_or(TurnStoreError::CorruptData(
                "terminated run missing from turn",
            ))?;

        tx.commit().await?;
        Ok(RunTransitionReceipt {
            run: updated_run,
            turn: updated_turn,
            event_seq: non_neg_u64(last_event_seq, "negative event_seq")?,
        })
    }

    /// Enqueues a coordinator synthesis `BotRun` after planned contributors have
    /// settled with at least one usable contribution (R014).
    pub async fn enqueue_coordinator_synthesis_run(
        &self,
        cmd: EnqueueCoordinatorSynthesisCommand,
    ) -> Result<RunTransitionReceipt, TurnStoreError> {
        let now_epoch = parse_utc_epoch_secs(&cmd.now)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let turn_row = load_turn_row_tx(&mut tx, &cmd.room_id, &cmd.turn_id)
            .await?
            .ok_or(TurnStoreError::NotFound)?;
        let turn_status = RoomTurnStatus::parse(&turn_row.status)
            .ok_or(TurnStoreError::CorruptData("invalid room_turns.status"))?;
        if turn_status.is_terminal() {
            return Err(TurnStoreError::IllegalStateTransition {
                entity: "turn",
                from: turn_status.as_str().to_owned(),
                to: "enqueue_coordinator_synthesis".to_owned(),
            });
        }

        // Recheck that the room is active and the coordinator is an active member bot.
        recheck_bot_execution_authority_tx(
            &mut tx,
            &cmd.room_id,
            &cmd.coordinator_principal_id,
            now_epoch,
            false,
            None,
        )
        .await?;

        // All existing runs in the turn must have settled with >= 1 completed contribution.
        let existing_runs = load_turn_runs_tx(&mut tx, &cmd.room_id, &cmd.turn_id).await?;
        if existing_runs
            .iter()
            .any(|r| !RoomBotRunStatus::parse(&r.status).is_some_and(RoomBotRunStatus::is_terminal))
        {
            return Err(TurnStoreError::Conflict {
                code: RoomConflictCode::StaleRevision,
                detail: "coordinator synthesis cannot enqueue before planned contributors settle"
                    .to_owned(),
            });
        }
        let usable_count = existing_runs
            .iter()
            .filter(|r| {
                r.status == RoomBotRunStatus::Completed.as_str() && r.contribution_id.is_some()
            })
            .count();
        if usable_count == 0 {
            return Err(TurnStoreError::Conflict {
                code: RoomConflictCode::BudgetExceeded,
                detail: "coordinator synthesis withheld because zero usable contributions remain"
                    .to_owned(),
            });
        }
        if existing_runs
            .iter()
            .any(|r| r.bot_principal_id == cmd.coordinator_principal_id.as_str())
        {
            return Err(TurnStoreError::Conflict {
                code: RoomConflictCode::StaleRevision,
                detail: "coordinator run is already present in this turn".to_owned(),
            });
        }

        let next_runs_used = turn_row
            .runs_used
            .checked_add(1)
            .ok_or(TurnStoreError::CorruptData("runs_used overflow"))?;
        if next_runs_used > turn_row.max_runs {
            return Err(TurnStoreError::Conflict {
                code: RoomConflictCode::BudgetExceeded,
                detail: format!(
                    "coordinator synthesis exceeds max_runs ({})",
                    turn_row.max_runs
                ),
            });
        }

        let run_id = derive_synthesis_run_id(
            &mut tx,
            &cmd.room_id,
            &cmd.turn_id,
            cmd.coordinator_principal_id.as_str(),
        )
        .await?;
        let queue_pos = next_bot_queue_position_tx(
            &mut tx,
            &cmd.room_id,
            cmd.coordinator_principal_id.as_str(),
        )
        .await?;

        sqlx::query(
            "INSERT INTO room_bot_runs ( \
                 run_id, turn_id, room_id, bot_principal_id, status, revision, \
                 execution_generation, queue_position, parent_run_id, hop_depth, \
                 input_cutoff_seq, contribution_id, failure_reason, \
                 tool_calls_used, tokens_used, started_at, completed_at, created_at \
             ) VALUES (?, ?, ?, ?, 'queued', 1, 1, ?, NULL, 0, ?, NULL, NULL, 0, 0, NULL, NULL, ?)",
        )
        .bind(&run_id)
        .bind(&cmd.turn_id)
        .bind(cmd.room_id.as_str())
        .bind(cmd.coordinator_principal_id.as_str())
        .bind(queue_pos)
        .bind(turn_row.input_cutoff_seq)
        .bind(&cmd.now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE room_turns SET runs_used = ?, updated_at = ? WHERE turn_id = ? AND room_id = ?",
        )
        .bind(next_runs_used)
        .bind(&cmd.now)
        .bind(&cmd.turn_id)
        .bind(cmd.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        let (_, last_event_seq) = advance_room_head(&mut tx, &cmd.room_id, false).await?;
        ensure_room_scoped_resource(&mut tx, &cmd.room_id, &run_id, &cmd.now).await?;
        let run_payload = build_bot_run_event_payload(
            &run_id,
            &cmd.turn_id,
            cmd.coordinator_principal_id.as_str(),
            RoomBotRunStatus::Queued,
            1,
            1,
            Some(queue_pos),
            None,
            None,
        )?;
        append_durable_event(
            &mut tx,
            &cmd.room_id,
            last_event_seq,
            "bot.run.updated",
            &run_id,
            1,
            "system",
            None,
            &cmd.now,
            &run_payload,
        )
        .await?;

        update_bot_availability_tx(&mut tx, &cmd.room_id, &cmd.coordinator_principal_id).await?;

        let updated_turn = load_turn_record_tx(&mut tx, &cmd.room_id, &cmd.turn_id).await?;
        let created_run = updated_turn
            .runs
            .iter()
            .find(|r| r.run_id == run_id)
            .cloned()
            .ok_or(TurnStoreError::CorruptData(
                "coordinator synthesis run missing from turn",
            ))?;

        tx.commit().await?;
        Ok(RunTransitionReceipt {
            run: created_run,
            turn: updated_turn,
            event_seq: non_neg_u64(last_event_seq, "negative event_seq")?,
        })
    }

    /// Evaluates plan-based completion settlement (`complete`, `partial`,
    /// `failed`, or `cancelled`) against the recorded plan, naming every missing
    /// contribution and its reason, and persists the settled turn + `turn.updated`
    /// durable event atomically (R014).
    pub async fn settle_turn(
        &self,
        cmd: SettleTurnCommand,
    ) -> Result<RoomTurnRecord, TurnStoreError> {
        let _ = parse_utc_epoch_secs(&cmd.now)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let turn_row = load_turn_row_tx(&mut tx, &cmd.room_id, &cmd.turn_id)
            .await?
            .ok_or(TurnStoreError::NotFound)?;
        let current_status = RoomTurnStatus::parse(&turn_row.status)
            .ok_or(TurnStoreError::CorruptData("invalid room_turns.status"))?;
        if current_status.is_terminal() {
            let record = load_turn_record_tx(&mut tx, &cmd.room_id, &cmd.turn_id).await?;
            tx.commit().await?;
            return Ok(record);
        }

        let runs = load_turn_runs_tx(&mut tx, &cmd.room_id, &cmd.turn_id).await?;
        if runs
            .iter()
            .any(|r| !RoomBotRunStatus::parse(&r.status).is_some_and(RoomBotRunStatus::is_terminal))
        {
            return Err(TurnStoreError::Conflict {
                code: RoomConflictCode::StaleRevision,
                detail: "cannot settle turn while one or more bot runs remain non-terminal"
                    .to_owned(),
            });
        }

        let planned_bots: Vec<String> =
            serde_json::from_str(&turn_row.planned_bot_principal_ids_json).map_err(|_| {
                TurnStoreError::CorruptData("invalid planned_bot_principal_ids_json")
            })?;

        let mut display_names: BTreeMap<String, String> = BTreeMap::new();
        for run in &runs {
            display_names
                .entry(run.bot_principal_id.clone())
                .or_insert_with(|| run.bot_display_name.clone());
        }
        for bot_id in &planned_bots {
            if !display_names.contains_key(bot_id) {
                let name: Option<String> =
                    sqlx::query_scalar("SELECT display_name FROM principals WHERE id = ?")
                        .bind(bot_id)
                        .fetch_optional(&mut *tx)
                        .await?;
                display_names.insert(bot_id.clone(), name.unwrap_or_else(|| bot_id.clone()));
            }
        }

        let mut missing_contributions = Vec::new();
        let mut recorded_missing_bots: BTreeSet<String> = BTreeSet::new();
        let mut usable_contributions = 0usize;
        let mut all_cancelled = !runs.is_empty();

        // Check every planned bot first in deterministic plan order.
        for planned_bot_id in &planned_bots {
            let bot_runs: Vec<&BotRunRow> = runs
                .iter()
                .filter(|r| r.bot_principal_id == *planned_bot_id)
                .collect();
            let completed = bot_runs.iter().any(|r| {
                r.status == RoomBotRunStatus::Completed.as_str() && r.contribution_id.is_some()
            });
            if completed {
                usable_contributions += 1;
                all_cancelled = false;
                continue;
            }
            let display_name = display_names
                .get(planned_bot_id)
                .cloned()
                .unwrap_or_else(|| planned_bot_id.clone());
            match bot_runs.last() {
                Some(run) => {
                    let run_status = RoomBotRunStatus::parse(&run.status)
                        .ok_or(TurnStoreError::CorruptData("invalid room_bot_runs.status"))?;
                    if run_status != RoomBotRunStatus::Cancelled {
                        all_cancelled = false;
                    }
                    let (reason, detail) =
                        classify_missing_contribution(run_status, run.failure_reason.as_deref());
                    recorded_missing_bots.insert(planned_bot_id.clone());
                    missing_contributions.push(MissingContributionRecord {
                        principal_id: planned_bot_id.clone(),
                        display_name,
                        reason: reason.as_str().to_owned(),
                        detail,
                    });
                }
                None => {
                    all_cancelled = false;
                    recorded_missing_bots.insert(planned_bot_id.clone());
                    missing_contributions.push(MissingContributionRecord {
                        principal_id: planned_bot_id.clone(),
                        display_name,
                        reason: MissingContributionReason::Unavailable.as_str().to_owned(),
                        detail: "Planned bot run was never scheduled.".to_owned(),
                    });
                }
            }
        }

        // Also inspect any non-planned runs (e.g. coordinator synthesis or handoffs).
        for run in &runs {
            if planned_bots.iter().any(|id| id == &run.bot_principal_id) {
                continue;
            }
            let run_status = RoomBotRunStatus::parse(&run.status)
                .ok_or(TurnStoreError::CorruptData("invalid room_bot_runs.status"))?;
            if run_status == RoomBotRunStatus::Completed && run.contribution_id.is_some() {
                usable_contributions += 1;
                all_cancelled = false;
                continue;
            }
            if run_status != RoomBotRunStatus::Cancelled {
                all_cancelled = false;
            }
            if recorded_missing_bots.insert(run.bot_principal_id.clone()) {
                let (reason, detail) =
                    classify_missing_contribution(run_status, run.failure_reason.as_deref());
                missing_contributions.push(MissingContributionRecord {
                    principal_id: run.bot_principal_id.clone(),
                    display_name: run.bot_display_name.clone(),
                    reason: reason.as_str().to_owned(),
                    detail,
                });
            }
        }

        let settled_status = if missing_contributions.is_empty() && usable_contributions > 0 {
            RoomTurnStatus::Complete
        } else if usable_contributions == 0 {
            if all_cancelled {
                RoomTurnStatus::Cancelled
            } else {
                RoomTurnStatus::Failed
            }
        } else {
            RoomTurnStatus::Partial
        };

        let missing_json = serde_json::to_string(&missing_contributions).map_err(|_| {
            TurnStoreError::CorruptData("failed to serialize missing_contributions")
        })?;
        let next_turn_rev = turn_row
            .revision
            .checked_add(1)
            .ok_or(TurnStoreError::CorruptData("turn revision overflow"))?;

        sqlx::query(
            "UPDATE room_turns SET \
                 status = ?, \
                 revision = ?, \
                 missing_contributions_json = ?, \
                 updated_at = ?, \
                 settled_at = ? \
             WHERE turn_id = ? AND room_id = ?",
        )
        .bind(settled_status.as_str())
        .bind(next_turn_rev)
        .bind(&missing_json)
        .bind(&cmd.now)
        .bind(&cmd.now)
        .bind(&cmd.turn_id)
        .bind(cmd.room_id.as_str())
        .execute(&mut *tx)
        .await?;

        let (_, event_seq) = advance_room_head(&mut tx, &cmd.room_id, false).await?;
        let turn_payload = serde_json::json!({
            "turn_id": &turn_row.turn_id,
            "trigger_contribution_id": &turn_row.trigger_contribution_id,
            "status": settled_status.as_str(),
            "revision": non_neg_u64(next_turn_rev, "negative turn revision")?,
            "input_cutoff_seq": non_neg_u64(turn_row.input_cutoff_seq, "negative input_cutoff_seq")?,
            "missing_count": missing_contributions.len(),
            "coordinator_synthesis_contribution_id": &turn_row.coordinator_synthesis_contribution_id,
        });
        append_durable_event(
            &mut tx,
            &cmd.room_id,
            event_seq,
            "turn.updated",
            &turn_row.turn_id,
            next_turn_rev,
            "system",
            None,
            &cmd.now,
            &turn_payload,
        )
        .await?;

        let settled = load_turn_record_tx(&mut tx, &cmd.room_id, &cmd.turn_id).await?;
        tx.commit().await?;
        Ok(settled)
    }
}

// ============================================================================
// Internal SQL & projection helpers
// ============================================================================

#[derive(sqlx::FromRow)]
struct RoomStateRow {
    room_kind: String,
    room_status: String,
    reply_policy_mode: String,
    coordinator_principal_id: Option<String>,
    policy_revision: i64,
    roster_revision: i64,
    expires_at: Option<String>,
    last_event_sequence: i64,
}

struct LoadedRoomState {
    room_kind: RoomKind,
    room_status: RoomStatus,
    reply_policy_mode: RoomReplyPolicyMode,
    coordinator_principal_id: Option<PrincipalId>,
    policy_revision: u64,
    roster_revision: u64,
    expires_at: Option<String>,
    last_event_sequence: u64,
}

struct ActiveReadCaller {
    visible_from_seq: u64,
}

#[derive(sqlx::FromRow)]
struct TurnRow {
    turn_id: String,
    room_id: String,
    revision: i64,
    initiator_principal_id: String,
    trigger_contribution_id: String,
    root_contribution_id: String,
    status: String,
    input_cutoff_seq: i64,
    policy_revision: i64,
    roster_revision: i64,
    mandate_version_id: Option<String>,
    rebrief_of_artifact_id: Option<String>,
    planned_bot_principal_ids_json: String,
    missing_contributions_json: String,
    max_bot_replies: i64,
    max_handoff_hops: i64,
    max_runs: i64,
    max_tool_calls: i64,
    token_budget: i64,
    run_timeout_seconds: i64,
    bot_replies_used: i64,
    max_hop_depth_used: i64,
    runs_used: i64,
    tool_calls_used: i64,
    tokens_used: i64,
    elapsed_ms: i64,
    coordinator_synthesis_contribution_id: Option<String>,
    created_at: String,
    updated_at: String,
    settled_at: Option<String>,
}

#[derive(sqlx::FromRow)]
struct BotRunRow {
    run_id: String,
    turn_id: String,
    room_id: String,
    bot_principal_id: String,
    bot_display_name: String,
    status: String,
    revision: i64,
    execution_generation: i64,
    queue_position: Option<i64>,
    parent_run_id: Option<String>,
    hop_depth: i64,
    input_cutoff_seq: i64,
    contribution_id: Option<String>,
    failure_reason: Option<String>,
    tool_calls_used: i64,
    tokens_used: i64,
    started_at: Option<String>,
    completed_at: Option<String>,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct BotQueueRow {
    run_id: String,
    turn_id: String,
    room_id: String,
    bot_principal_id: String,
    bot_display_name: String,
    status: String,
    execution_generation: i64,
    queue_position: Option<i64>,
    input_cutoff_seq: i64,
    trigger_contribution_id: String,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct BotMemberAuthRow {
    bot_paused: bool,
    kind: String,
    display_name: String,
    room_role: String,
    status: String,
    in_room_members: i64,
    history_visible_from_seq: i64,
    effective_permissions_json: Option<String>,
    personal_resource_access_granted: i64,
    private_publish_permission_granted: i64,
}

#[derive(sqlx::FromRow)]
struct DisclosureProposalRow {
    destination_room_id: String,
    audience_scope: String,
    content_sha256: String,
    status: String,
    expires_at: String,
    source_binding_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ParentMessageRow {
    contribution_id: String,
    room_seq: i64,
    root_contribution_id: Option<String>,
    parent_contribution_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct MessageProjectionRow {
    contribution_id: String,
    room_id: String,
    message_order: i64,
    revision: i64,
    author_principal_id: String,
    author_kind: String,
    author_display_name: String,
    author_handle: Option<String>,
    contribution_kind: String,
    title: String,
    body: String,
    summary: String,
    status: String,
    stance: Option<String>,
    root_contribution_id: Option<String>,
    parent_contribution_id: Option<String>,
    audience_json: String,
    addressed_principal_ids_json: String,
    turn_id: Option<String>,
    bot_run_id: Option<String>,
    handoff_id: Option<String>,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct HandoffRow {
    handoff_id: String,
    turn_id: String,
    room_id: String,
    requester_principal_id: String,
    target_principal_id: String,
    task: String,
    parent_run_id: String,
    originating_message_id: String,
    child_run_id: Option<String>,
    result_contribution_id: Option<String>,
    hop_depth: i64,
    status: String,
    rejection_reason: Option<String>,
    created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredDispatchMetadata {
    #[serde(default)]
    evidence_ids: Vec<String>,
    #[serde(default)]
    linked_contribution_ids: Vec<String>,
    #[serde(default)]
    latency_ms: Option<u64>,
    #[serde(default)]
    latency_display: Option<String>,
    #[serde(default)]
    dissent: bool,
    #[serde(default)]
    query: Option<String>,
}

async fn load_room_state_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<LoadedRoomState, TurnStoreError> {
    let row: Option<RoomStateRow> = sqlx::query_as(
        "SELECT rs.room_kind, rs.room_status, rs.reply_policy_mode, \
                rs.coordinator_principal_id, rs.policy_revision, rs.roster_revision, \
                rs.expires_at, \
                COALESCE(h.last_event_sequence, 0) AS last_event_sequence \
         FROM room_settings rs \
         LEFT JOIN room_mutation_heads h ON h.room_id = rs.room_id \
         WHERE rs.room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let row = match row {
        Some(r) => r,
        None => {
            let tomb: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM room_tombstones WHERE room_id = ?)",
            )
            .bind(room_id.as_str())
            .fetch_one(&mut *conn)
            .await?;
            if tomb {
                return Err(TurnStoreError::RoomExpired);
            }
            return Err(TurnStoreError::RoomNotFound);
        }
    };

    let room_kind = match row.room_kind.as_str() {
        "persistent" => RoomKind::Persistent,
        "temporary" => RoomKind::Temporary,
        _ => return Err(TurnStoreError::CorruptData("invalid room_kind")),
    };
    let room_status = match row.room_status.as_str() {
        "active" => RoomStatus::Active,
        "archived" => RoomStatus::Archived,
        "expired" => RoomStatus::Expired,
        _ => return Err(TurnStoreError::CorruptData("invalid room_status")),
    };
    let reply_policy_mode = match row.reply_policy_mode.as_str() {
        "explicit_only" => RoomReplyPolicyMode::ExplicitOnly,
        "coordinator_opt_in" => RoomReplyPolicyMode::CoordinatorOptIn,
        _ => return Err(TurnStoreError::CorruptData("invalid reply_policy_mode")),
    };
    let coordinator_principal_id = match row.coordinator_principal_id {
        Some(id) => Some(
            PrincipalId::parse(&id)
                .map_err(|_| TurnStoreError::CorruptData("invalid coordinator_principal_id"))?,
        ),
        None => None,
    };

    Ok(LoadedRoomState {
        room_kind,
        room_status,
        reply_policy_mode,
        coordinator_principal_id,
        policy_revision: non_neg_u64(row.policy_revision, "negative policy_revision")?,
        roster_revision: non_neg_u64(row.roster_revision, "negative roster_revision")?,
        expires_at: row.expires_at,
        last_event_sequence: non_neg_u64(row.last_event_sequence, "negative last_event_sequence")?,
    })
}

fn effective_room_status(
    state: &LoadedRoomState,
    now_epoch: u64,
) -> Result<RoomStatus, TurnStoreError> {
    if state.room_status == RoomStatus::Expired {
        return Ok(RoomStatus::Expired);
    }
    if state.room_kind == RoomKind::Temporary {
        if let Some(expires_at) = state.expires_at.as_deref() {
            if parse_utc_epoch_secs(expires_at)? <= now_epoch {
                return Ok(RoomStatus::Expired);
            }
        }
    }
    Ok(state.room_status)
}

async fn load_active_caller_for_read(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    actor_principal_id: &PrincipalId,
    effective_status: RoomStatus,
) -> Result<ActiveReadCaller, TurnStoreError> {
    if effective_status == RoomStatus::Expired {
        return Err(TurnStoreError::RoomExpired);
    }
    let row: Option<(String, i64, i64)> = sqlx::query_as(
        "SELECT rmd.status, \
                CASE WHEN rm.principal_id IS NOT NULL THEN 1 ELSE 0 END AS in_room_members, \
                rmd.history_visible_from_seq \
         FROM room_member_details rmd \
         LEFT JOIN room_members rm \
           ON rm.room_id = rmd.room_id AND rm.principal_id = rmd.principal_id \
         WHERE rmd.room_id = ? AND rmd.principal_id = ?",
    )
    .bind(room_id.as_str())
    .bind(actor_principal_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let Some((status, in_room_members, visible_from)) = row else {
        return Err(TurnStoreError::Forbidden);
    };
    if status != "active" || in_room_members != 1 {
        return Err(TurnStoreError::Forbidden);
    }
    Ok(ActiveReadCaller {
        visible_from_seq: non_neg_u64(visible_from, "negative history_visible_from_seq")?,
    })
}

async fn recheck_bot_execution_authority_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_principal_id: &PrincipalId,
    now_epoch: u64,
    requires_private_disclosure: bool,
    disclosure: Option<&DisclosureCheckRequirement>,
) -> Result<TurnExecutionAuthorization, TurnStoreError> {
    let state = load_room_state_tx(conn, room_id).await?;
    let effective_status = effective_room_status(&state, now_epoch)?;
    match effective_status {
        RoomStatus::Active => {}
        RoomStatus::Archived => {
            return Err(TurnStoreError::AuthorizationDenied {
                reason: MissingContributionReason::Cancelled,
                detail: "room is archived and read-only".to_owned(),
            });
        }
        RoomStatus::Expired => {
            return Err(TurnStoreError::AuthorizationDenied {
                reason: MissingContributionReason::Cancelled,
                detail: "temporary room has expired".to_owned(),
            });
        }
    }

    let member: Option<BotMemberAuthRow> = sqlx::query_as(
        "SELECT p.kind, p.display_name, rmd.room_role, rmd.status, \
                COALESCE(rmd.availability_status = 'paused', 0) AS bot_paused, \
                CASE WHEN rm.principal_id IS NOT NULL THEN 1 ELSE 0 END AS in_room_members, \
                rmd.history_visible_from_seq, rmd.effective_permissions_json, \
                rmd.personal_resource_access_granted, rmd.private_publish_permission_granted \
         FROM room_member_details rmd \
         JOIN principals p ON p.id = rmd.principal_id \
         LEFT JOIN room_members rm \
           ON rm.room_id = rmd.room_id AND rm.principal_id = rmd.principal_id \
         WHERE rmd.room_id = ? AND rmd.principal_id = ?",
    )
    .bind(room_id.as_str())
    .bind(bot_principal_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let Some(member) = member else {
        return Err(TurnStoreError::AuthorizationDenied {
            reason: MissingContributionReason::Removed,
            detail: "bot is not a member of the room".to_owned(),
        });
    };
    if member.kind != "bot" {
        return Err(TurnStoreError::AuthorizationDenied {
            reason: MissingContributionReason::Unavailable,
            detail: "target principal is not a registered bot".to_owned(),
        });
    }
    if member.status != "active" || member.in_room_members != 1 {
        return Err(TurnStoreError::AuthorizationDenied {
            reason: MissingContributionReason::Removed,
            detail: "bot membership was removed from the room".to_owned(),
        });
    }
    if member.bot_paused {
        return Err(TurnStoreError::AuthorizationDenied {
            reason: MissingContributionReason::Unavailable,
            detail: "bot is paused in this room".to_owned(),
        });
    }
    let bot_role = match member.room_role.as_str() {
        "member" => RoomMembershipRole::Member,
        "viewer" => {
            return Err(TurnStoreError::AuthorizationDenied {
                reason: MissingContributionReason::Removed,
                detail: "viewer bots are read-only and cannot execute or publish".to_owned(),
            });
        }
        _ => {
            return Err(TurnStoreError::AuthorizationDenied {
                reason: MissingContributionReason::Unavailable,
                detail: "invalid bot room role".to_owned(),
            });
        }
    };

    let effective_permissions: Vec<String> = match member.effective_permissions_json.as_deref() {
        Some(raw) => serde_json::from_str(raw)
            .map_err(|_| TurnStoreError::CorruptData("invalid effective_permissions_json"))?,
        None => Vec::new(),
    };
    if !effective_permissions
        .iter()
        .any(|perm| perm == BOT_DISPATCH_PERMISSION || perm == "publish_contribution")
    {
        return Err(TurnStoreError::AuthorizationDenied {
            reason: MissingContributionReason::ApprovalDenied,
            detail: "bot lacks effective room.dispatch permission".to_owned(),
        });
    }

    // If the bot is registered in the runtime `bots` registry, ensure it is not disabled
    // and that its `bot_room_grants` (if present) does not deny `publish_contribution`.
    let registered_bot: Option<(String, String)> =
        sqlx::query_as("SELECT bot_id, status FROM bots WHERE principal_id = ?")
            .bind(bot_principal_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
    if let Some((bot_id, bot_status)) = registered_bot {
        if bot_status != "active" {
            return Err(TurnStoreError::AuthorizationDenied {
                reason: MissingContributionReason::Unavailable,
                detail: format!("bot {bot_id} is disabled"),
            });
        }
        let denied_caps: Option<String> = sqlx::query_scalar(
            "SELECT denied_capabilities_json FROM bot_room_grants WHERE room_id = ? AND bot_id = ?",
        )
        .bind(room_id.as_str())
        .bind(&bot_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(denied_json) = denied_caps {
            let denied: Vec<String> = serde_json::from_str(&denied_json)
                .map_err(|_| TurnStoreError::CorruptData("invalid denied_capabilities_json"))?;
            if denied.iter().any(|c| c == "publish_contribution") {
                return Err(TurnStoreError::AuthorizationDenied {
                    reason: MissingContributionReason::ApprovalDenied,
                    detail: "room grant explicitly denies publish_contribution".to_owned(),
                });
            }
        }
    }

    // Recheck disclosure rights: joining a room never grants implicit private
    // publication rights (R005). Any private-derived output requires a verified,
    // approved, unexpired disclosure proposal bound to this room and content.
    if requires_private_disclosure && disclosure.is_none() {
        return Err(TurnStoreError::AuthorizationDenied {
            reason: MissingContributionReason::ApprovalDenied,
            detail: "private disclosure requires explicit owner approval".to_owned(),
        });
    }
    if let Some(req) = disclosure {
        let proposal: Option<DisclosureProposalRow> = sqlx::query_as(
            "SELECT destination_room_id, audience_scope, content_sha256, status, expires_at, \
                    source_binding_id \
             FROM disclosure_proposals \
             WHERE disclosure_id = ?",
        )
        .bind(&req.disclosure_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(proposal) = proposal else {
            return Err(TurnStoreError::AuthorizationDenied {
                reason: MissingContributionReason::ApprovalDenied,
                detail: format!("disclosure proposal {} not found", req.disclosure_id),
            });
        };
        if proposal.destination_room_id != room_id.as_str() {
            return Err(TurnStoreError::AuthorizationDenied {
                reason: MissingContributionReason::ApprovalDenied,
                detail: "disclosure destination_room_id does not match target room".to_owned(),
            });
        }
        if proposal.status != "approved" {
            return Err(TurnStoreError::AuthorizationDenied {
                reason: MissingContributionReason::ApprovalDenied,
                detail: format!("disclosure proposal is {}, not approved", proposal.status),
            });
        }
        if parse_utc_epoch_secs(&proposal.expires_at)? <= now_epoch {
            return Err(TurnStoreError::AuthorizationDenied {
                reason: MissingContributionReason::ApprovalDenied,
                detail: "disclosure proposal has expired".to_owned(),
            });
        }
        if let Some(expected_sha) = req.expected_content_sha256.as_deref() {
            if proposal.content_sha256 != expected_sha {
                return Err(TurnStoreError::AuthorizationDenied {
                    reason: MissingContributionReason::ApprovalDenied,
                    detail: "disclosure content_sha256 mismatch".to_owned(),
                });
            }
        }
        if let Some(expected_audience) = req.expected_audience_scope.as_deref() {
            if proposal.audience_scope != expected_audience {
                return Err(TurnStoreError::AuthorizationDenied {
                    reason: MissingContributionReason::ApprovalDenied,
                    detail: "disclosure audience_scope mismatch".to_owned(),
                });
            }
        }
        if let Some(binding_id) = proposal.source_binding_id.as_deref() {
            let binding_status: Option<String> =
                sqlx::query_scalar("SELECT status FROM service_bindings WHERE binding_id = ?")
                    .bind(binding_id)
                    .fetch_optional(&mut *conn)
                    .await?;
            if binding_status.as_deref() != Some("active") {
                return Err(TurnStoreError::AuthorizationDenied {
                    reason: MissingContributionReason::ApprovalDenied,
                    detail: "disclosure source service binding is revoked or inactive".to_owned(),
                });
            }
        }
    }

    Ok(TurnExecutionAuthorization {
        room_id: room_id.clone(),
        room_kind: state.room_kind,
        room_status: effective_status,
        reply_policy_mode: state.reply_policy_mode,
        coordinator_principal_id: state.coordinator_principal_id,
        policy_revision: state.policy_revision,
        roster_revision: state.roster_revision,
        bot_principal_id: bot_principal_id.clone(),
        bot_display_name: member.display_name,
        bot_role,
        bot_history_visible_from_seq: non_neg_u64(
            member.history_visible_from_seq,
            "negative history_visible_from_seq",
        )?,
        bot_effective_permissions: effective_permissions,
        personal_resource_access_granted: member.personal_resource_access_granted != 0,
        private_publish_permission_granted: member.private_publish_permission_granted != 0,
    })
}

async fn find_active_bot_run_in_room_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_principal_id: &PrincipalId,
) -> Result<Option<(String, String, String)>, TurnStoreError> {
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT run_id, turn_id, status FROM room_bot_runs \
         WHERE room_id = ? AND bot_principal_id = ? \
           AND status IN ('running', 'awaiting_approval') \
         LIMIT 1",
    )
    .bind(room_id.as_str())
    .bind(bot_principal_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row)
}

async fn find_fifo_head_queued_run_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_principal_id: &PrincipalId,
) -> Result<Option<String>, TurnStoreError> {
    let head: Option<String> = sqlx::query_scalar(
        "SELECT run_id FROM room_bot_runs \
         WHERE room_id = ? AND bot_principal_id = ? AND status = 'queued' \
         ORDER BY COALESCE(queue_position, 9223372036854775807) ASC, \
                  created_at ASC, run_id ASC \
         LIMIT 1",
    )
    .bind(room_id.as_str())
    .bind(bot_principal_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(head)
}

async fn compact_bot_queue_positions_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_principal_id: &PrincipalId,
    now: &str,
) -> Result<Option<i64>, TurnStoreError> {
    let queued: Vec<(String, String, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT run_id, turn_id, revision, execution_generation, queue_position \
         FROM room_bot_runs \
         WHERE room_id = ? AND bot_principal_id = ? AND status = 'queued' \
         ORDER BY COALESCE(queue_position, 9223372036854775807) ASC, \
                  created_at ASC, run_id ASC",
    )
    .bind(room_id.as_str())
    .bind(bot_principal_id.as_str())
    .fetch_all(&mut *conn)
    .await?;

    let mut last_seq = None;
    for (idx, (run_id, turn_id, old_rev, exec_gen, old_pos)) in queued.into_iter().enumerate() {
        let desired_pos = i64::try_from(idx + 1)
            .map_err(|_| TurnStoreError::CorruptData("queue_position overflow"))?;
        if old_pos == Some(desired_pos) {
            continue;
        }
        let next_rev = old_rev
            .checked_add(1)
            .ok_or(TurnStoreError::CorruptData("run revision overflow"))?;
        sqlx::query(
            "UPDATE room_bot_runs SET queue_position = ?, revision = ? \
             WHERE run_id = ? AND room_id = ? AND status = 'queued'",
        )
        .bind(desired_pos)
        .bind(next_rev)
        .bind(&run_id)
        .bind(room_id.as_str())
        .execute(&mut *conn)
        .await?;

        let (_, seq) = advance_room_head(conn, room_id, false).await?;
        let payload = build_bot_run_event_payload(
            &run_id,
            &turn_id,
            bot_principal_id.as_str(),
            RoomBotRunStatus::Queued,
            next_rev,
            exec_gen,
            Some(desired_pos),
            None,
            None,
        )?;
        append_durable_event(
            conn,
            room_id,
            seq,
            "bot.run.updated",
            &run_id,
            next_rev,
            "system",
            None,
            now,
            &payload,
        )
        .await?;
        last_seq = Some(seq);
    }
    Ok(last_seq)
}

async fn update_bot_availability_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_principal_id: &PrincipalId,
) -> Result<(), TurnStoreError> {
    let active_status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM room_bot_runs \
         WHERE room_id = ? AND bot_principal_id = ? \
           AND status IN ('running', 'awaiting_approval') \
         LIMIT 1",
    )
    .bind(room_id.as_str())
    .bind(bot_principal_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let (availability_status, availability_label) = match active_status.as_deref() {
        Some("running") => ("working", "Working"),
        Some("awaiting_approval") => ("awaiting_approval", "Awaiting approval"),
        _ => {
            let queued_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM room_bot_runs \
                 WHERE room_id = ? AND bot_principal_id = ? AND status = 'queued'",
            )
            .bind(room_id.as_str())
            .bind(bot_principal_id.as_str())
            .fetch_one(&mut *conn)
            .await?;
            if queued_count > 0 {
                ("queued", "Queued")
            } else {
                ("available", "Available")
            }
        }
    };

    sqlx::query(
        "UPDATE room_member_details SET \
             availability_status = ?, \
             availability_label = ? \
         WHERE room_id = ? AND principal_id = ? AND status = 'active' \
           AND availability_status IS NOT 'paused'",
    )
    .bind(availability_status)
    .bind(availability_label)
    .bind(room_id.as_str())
    .bind(bot_principal_id.as_str())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn sync_active_turn_status_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    turn_id: &str,
    now: &str,
) -> Result<Option<i64>, TurnStoreError> {
    let Some(turn_row) = load_turn_row_tx(conn, room_id, turn_id).await? else {
        return Ok(None);
    };
    let current = RoomTurnStatus::parse(&turn_row.status)
        .ok_or(TurnStoreError::CorruptData("invalid room_turns.status"))?;
    if current.is_terminal() {
        return Ok(None);
    }

    let statuses: Vec<String> =
        sqlx::query_scalar("SELECT status FROM room_bot_runs WHERE room_id = ? AND turn_id = ?")
            .bind(room_id.as_str())
            .bind(turn_id)
            .fetch_all(&mut *conn)
            .await?;

    let has_running = statuses.iter().any(|s| s == "running");
    let has_awaiting = statuses.iter().any(|s| s == "awaiting_approval");
    let has_queued = statuses.iter().any(|s| s == "queued");

    let desired = if has_running {
        RoomTurnStatus::Running
    } else if has_awaiting {
        RoomTurnStatus::AwaitingApproval
    } else if has_queued {
        if current == RoomTurnStatus::Queued {
            RoomTurnStatus::Queued
        } else {
            // Once a turn has started executing, keep it `running` while remaining
            // sibling or coordinator runs await their turn.
            RoomTurnStatus::Running
        }
    } else {
        // All runs are terminal; leave final settlement to `settle_turn`.
        current
    };

    if desired == current {
        return Ok(None);
    }

    let next_rev = turn_row
        .revision
        .checked_add(1)
        .ok_or(TurnStoreError::CorruptData("turn revision overflow"))?;
    sqlx::query(
        "UPDATE room_turns SET status = ?, revision = ?, updated_at = ? \
         WHERE turn_id = ? AND room_id = ?",
    )
    .bind(desired.as_str())
    .bind(next_rev)
    .bind(now)
    .bind(turn_id)
    .bind(room_id.as_str())
    .execute(&mut *conn)
    .await?;

    let (_, seq) = advance_room_head(conn, room_id, false).await?;
    let payload = serde_json::json!({
        "turn_id": &turn_row.turn_id,
        "trigger_contribution_id": &turn_row.trigger_contribution_id,
        "status": desired.as_str(),
        "revision": non_neg_u64(next_rev, "negative turn revision")?,
        "input_cutoff_seq": non_neg_u64(turn_row.input_cutoff_seq, "negative input_cutoff_seq")?,
        "missing_count": 0,
        "coordinator_synthesis_contribution_id": &turn_row.coordinator_synthesis_contribution_id,
    });
    append_durable_event(
        conn,
        room_id,
        seq,
        "turn.updated",
        &turn_row.turn_id,
        next_rev,
        "system",
        None,
        now,
        &payload,
    )
    .await?;
    Ok(Some(seq))
}

async fn load_turn_row_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    turn_id: &str,
) -> Result<Option<TurnRow>, TurnStoreError> {
    let row: Option<TurnRow> = sqlx::query_as(
        "SELECT turn_id, room_id, revision, initiator_principal_id, \
                trigger_contribution_id, root_contribution_id, status, \
                input_cutoff_seq, policy_revision, roster_revision, \
                mandate_version_id, rebrief_of_artifact_id, \
                planned_bot_principal_ids_json, missing_contributions_json, \
                max_bot_replies, max_handoff_hops, max_runs, max_tool_calls, \
                token_budget, run_timeout_seconds, bot_replies_used, \
                max_hop_depth_used, runs_used, tool_calls_used, tokens_used, \
                elapsed_ms, coordinator_synthesis_contribution_id, \
                created_at, updated_at, settled_at \
         FROM room_turns \
         WHERE room_id = ? AND turn_id = ?",
    )
    .bind(room_id.as_str())
    .bind(turn_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row)
}

async fn load_run_row_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    run_id: &str,
) -> Result<Option<BotRunRow>, TurnStoreError> {
    let row: Option<BotRunRow> = sqlx::query_as(
        "SELECT r.run_id, r.turn_id, r.room_id, r.bot_principal_id, \
                p.display_name AS bot_display_name, r.status, r.revision, \
                r.execution_generation, r.queue_position, r.parent_run_id, \
                r.hop_depth, r.input_cutoff_seq, r.contribution_id, \
                r.failure_reason, r.tool_calls_used, r.tokens_used, \
                r.started_at, r.completed_at, r.created_at \
         FROM room_bot_runs r \
         JOIN principals p ON p.id = r.bot_principal_id \
         WHERE r.room_id = ? AND r.run_id = ?",
    )
    .bind(room_id.as_str())
    .bind(run_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row)
}

async fn load_turn_runs_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    turn_id: &str,
) -> Result<Vec<BotRunRow>, TurnStoreError> {
    let rows: Vec<BotRunRow> = sqlx::query_as(
        "SELECT r.run_id, r.turn_id, r.room_id, r.bot_principal_id, \
                p.display_name AS bot_display_name, r.status, r.revision, \
                r.execution_generation, r.queue_position, r.parent_run_id, \
                r.hop_depth, r.input_cutoff_seq, r.contribution_id, \
                r.failure_reason, r.tool_calls_used, r.tokens_used, \
                r.started_at, r.completed_at, r.created_at \
         FROM room_bot_runs r \
         JOIN principals p ON p.id = r.bot_principal_id \
         WHERE r.room_id = ? AND r.turn_id = ? \
         ORDER BY r.created_at ASC, r.run_id ASC",
    )
    .bind(room_id.as_str())
    .bind(turn_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows)
}

async fn load_turn_record_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    turn_id: &str,
) -> Result<RoomTurnRecord, TurnStoreError> {
    let row = load_turn_row_tx(conn, room_id, turn_id)
        .await?
        .ok_or(TurnStoreError::NotFound)?;
    let run_rows = load_turn_runs_tx(conn, room_id, turn_id).await?;
    let handoff_rows: Vec<HandoffRow> = sqlx::query_as(
        "SELECT handoff_id, turn_id, room_id, requester_principal_id, target_principal_id, \
                task, parent_run_id, originating_message_id, child_run_id, \
                result_contribution_id, hop_depth, status, rejection_reason, created_at \
         FROM room_handoffs \
         WHERE room_id = ? AND turn_id = ? \
         ORDER BY created_at ASC, handoff_id ASC",
    )
    .bind(room_id.as_str())
    .bind(turn_id)
    .fetch_all(&mut *conn)
    .await?;

    let planned_bot_principal_ids: Vec<String> =
        serde_json::from_str(&row.planned_bot_principal_ids_json)
            .map_err(|_| TurnStoreError::CorruptData("invalid planned_bot_principal_ids_json"))?;
    let missing_contributions: Vec<MissingContributionRecord> =
        serde_json::from_str(&row.missing_contributions_json)
            .map_err(|_| TurnStoreError::CorruptData("invalid missing_contributions_json"))?;

    let mut runs = Vec::with_capacity(run_rows.len());
    for r in run_rows {
        let queue_position = match r.queue_position {
            Some(v) => Some(non_neg_u64(v, "negative queue_position")?),
            None => None,
        };
        runs.push(BotRunRecord {
            run_id: r.run_id,
            turn_id: r.turn_id,
            room_id: r.room_id,
            bot_principal_id: r.bot_principal_id,
            bot_display_name: r.bot_display_name,
            status: r.status,
            revision: non_neg_u64(r.revision, "negative run revision")?,
            execution_generation: non_neg_u64(
                r.execution_generation,
                "negative execution_generation",
            )?,
            queue_position,
            parent_run_id: r.parent_run_id,
            hop_depth: non_neg_u32(r.hop_depth, "negative hop_depth")?,
            input_cutoff_seq: non_neg_u64(r.input_cutoff_seq, "negative input_cutoff_seq")?,
            contribution_id: r.contribution_id,
            failure_reason: r.failure_reason,
            tool_calls_used: non_neg_u32(r.tool_calls_used, "negative run tool_calls_used")?,
            tokens_used: non_neg_u64(r.tokens_used, "negative run tokens_used")?,
            started_at: r.started_at,
            completed_at: r.completed_at,
            created_at: r.created_at,
        });
    }

    let mut handoffs = Vec::with_capacity(handoff_rows.len());
    for h in handoff_rows {
        handoffs.push(HandoffSummaryRecord {
            handoff_id: h.handoff_id,
            turn_id: h.turn_id,
            room_id: h.room_id,
            requester_principal_id: h.requester_principal_id,
            target_principal_id: h.target_principal_id,
            task: h.task,
            parent_run_id: h.parent_run_id,
            originating_message_id: h.originating_message_id,
            child_run_id: h.child_run_id,
            result_contribution_id: h.result_contribution_id,
            hop_depth: non_neg_u32(h.hop_depth, "negative handoff hop_depth")?,
            status: h.status,
            rejection_reason: h.rejection_reason,
            created_at: h.created_at,
        });
    }

    let budget_elapsed_ms = non_neg_u64(row.elapsed_ms, "negative elapsed_ms")?;
    let wall_time_ms = compute_parallel_wall_time_ms(
        &row.created_at,
        row.settled_at.as_deref(),
        &runs,
        budget_elapsed_ms,
    );
    let convened_via_desk = load_turn_convened_via_desk_tx(conn, room_id, &row.turn_id).await?;
    let is_collapsed_turn = convened_via_desk
        || planned_bot_principal_ids.len() > 1
        || runs.len() > 1
        || !handoffs.is_empty();

    let (convened_display, thread_summary) = if is_collapsed_turn {
        let dispatch_rows: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT m.contribution_id, m.author_principal_id, m.stance, rs.state_json \
             FROM room_messages m \
             LEFT JOIN resource_states rs \
               ON rs.room_id = m.room_id AND rs.resource_id = m.contribution_id \
             WHERE m.room_id = ? AND m.turn_id = ? AND m.contribution_kind = 'dispatch' \
             ORDER BY m.message_order ASC, m.contribution_id ASC",
        )
        .bind(room_id.as_str())
        .bind(&row.turn_id)
        .fetch_all(&mut *conn)
        .await?;

        let mut dispatch_ids = Vec::with_capacity(dispatch_rows.len());
        let mut dissent_by_principal: BTreeMap<String, bool> = BTreeMap::new();
        for (cid, author_pid, stance, state_json) in dispatch_rows {
            let meta_dissent = state_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<StoredDispatchMetadata>(raw).ok())
                .is_some_and(|meta| meta.dissent);
            let is_dissent = stance.as_deref() == Some("challenges") || meta_dissent;
            if is_dissent {
                dissent_by_principal.insert(author_pid, true);
            }
            dispatch_ids.push(cid);
        }
        for r in &runs {
            if let Some(cid) = r.contribution_id.as_ref() {
                if row.coordinator_synthesis_contribution_id.as_deref() != Some(cid.as_str())
                    && !dispatch_ids.contains(cid)
                {
                    dispatch_ids.push(cid.clone());
                }
            }
        }
        let summary = build_collapsed_thread_summary(
            &row.turn_id,
            &row.trigger_contribution_id,
            row.coordinator_synthesis_contribution_id.clone(),
            None,
            &row.status,
            &runs,
            &handoffs,
            &dissent_by_principal,
            dispatch_ids,
            wall_time_ms,
        );
        (summary.convened_display.clone(), Some(summary))
    } else {
        (None, None)
    };

    Ok(RoomTurnRecord {
        turn_id: row.turn_id,
        room_id: row.room_id,
        revision: non_neg_u64(row.revision, "negative turn revision")?,
        initiator_principal_id: row.initiator_principal_id,
        trigger_contribution_id: row.trigger_contribution_id,
        root_contribution_id: row.root_contribution_id,
        status: row.status,
        input_cutoff_seq: non_neg_u64(row.input_cutoff_seq, "negative input_cutoff_seq")?,
        policy_revision: non_neg_u64(row.policy_revision, "negative policy_revision")?,
        roster_revision: non_neg_u64(row.roster_revision, "negative roster_revision")?,
        mandate_version_id: row.mandate_version_id,
        rebrief_of_artifact_id: row.rebrief_of_artifact_id,
        planned_bot_principal_ids,
        runs,
        handoffs,
        missing_contributions,
        budget_usage: TurnBudgetUsageRecord {
            bot_replies_used: non_neg_u32(row.bot_replies_used, "negative bot_replies_used")?,
            max_bot_replies: non_neg_u32(row.max_bot_replies, "negative max_bot_replies")?,
            max_hop_depth_used: non_neg_u32(row.max_hop_depth_used, "negative max_hop_depth_used")?,
            max_handoff_hops: non_neg_u32(row.max_handoff_hops, "negative max_handoff_hops")?,
            runs_used: non_neg_u32(row.runs_used, "negative runs_used")?,
            max_runs: non_neg_u32(row.max_runs, "negative max_runs")?,
            tool_calls_used: non_neg_u32(row.tool_calls_used, "negative tool_calls_used")?,
            max_tool_calls: non_neg_u32(row.max_tool_calls, "negative max_tool_calls")?,
            tokens_used: non_neg_u64(row.tokens_used, "negative tokens_used")?,
            token_budget: non_neg_u64(row.token_budget, "negative token_budget")?,
            elapsed_ms: budget_elapsed_ms,
            run_timeout_seconds: non_neg_u64(
                row.run_timeout_seconds,
                "negative run_timeout_seconds",
            )?,
        },
        coordinator_synthesis_contribution_id: row.coordinator_synthesis_contribution_id,
        created_at: row.created_at,
        updated_at: row.updated_at,
        settled_at: row.settled_at,
        wall_time_ms: Some(wall_time_ms),
        convened_display,
        thread_summary,
    })
}

async fn load_parent_message_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    contribution_id: &ContributionId,
) -> Result<Option<ParentMessageRow>, TurnStoreError> {
    let row: Option<ParentMessageRow> = sqlx::query_as(
        "SELECT contribution_id, room_seq, root_contribution_id, parent_contribution_id \
         FROM room_messages \
         WHERE room_id = ? AND contribution_id = ?",
    )
    .bind(room_id.as_str())
    .bind(contribution_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row)
}

fn parent_row_to_domain_ref(
    room_id: &RoomId,
    row: &ParentMessageRow,
) -> Result<ParentContributionRef, TurnStoreError> {
    let contribution_id = ContributionId::parse(&row.contribution_id)
        .map_err(|_| TurnStoreError::CorruptData("invalid parent contribution_id"))?;
    let root_contribution_id = match row.root_contribution_id.as_deref() {
        Some(raw) => ContributionId::parse(raw)
            .map_err(|_| TurnStoreError::CorruptData("invalid parent root_contribution_id"))?,
        None => contribution_id.clone(),
    };
    let parent_contribution_id =
        match row.parent_contribution_id.as_deref() {
            Some(raw) => Some(ContributionId::parse(raw).map_err(|_| {
                TurnStoreError::CorruptData("invalid parent parent_contribution_id")
            })?),
            None => None,
        };
    Ok(ParentContributionRef {
        contribution_id,
        root_contribution_id,
        parent_contribution_id,
        room_id: room_id.clone(),
        room_seq: non_neg_u64(row.room_seq, "negative parent room_seq")?,
    })
}

async fn load_active_audience_summaries_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<Vec<PrincipalSummaryRecord>, TurnStoreError> {
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT p.id, p.kind, p.display_name, rmd.handle \
         FROM room_member_details rmd \
         JOIN principals p ON p.id = rmd.principal_id \
         JOIN room_members rm \
           ON rm.room_id = rmd.room_id AND rm.principal_id = rmd.principal_id \
         WHERE rmd.room_id = ? AND rmd.status = 'active' \
         ORDER BY p.id ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(&mut *conn)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(id, kind, display_name, handle)| PrincipalSummaryRecord {
            handle: handle.or_else(|| Some(format!("@{}", derive_member_handle(&id)))),
            principal_id: id,
            kind,
            display_name,
        })
        .collect())
}

async fn load_handoff_summary_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    handoff_id: &str,
) -> Result<Option<HandoffSummaryRecord>, TurnStoreError> {
    let row: Option<HandoffRow> = sqlx::query_as(
        "SELECT handoff_id, turn_id, room_id, requester_principal_id, target_principal_id, \
                task, parent_run_id, originating_message_id, child_run_id, \
                result_contribution_id, hop_depth, status, rejection_reason, created_at \
         FROM room_handoffs \
         WHERE room_id = ? AND handoff_id = ?",
    )
    .bind(room_id.as_str())
    .bind(handoff_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(h) = row else {
        return Ok(None);
    };
    Ok(Some(HandoffSummaryRecord {
        handoff_id: h.handoff_id,
        turn_id: h.turn_id,
        room_id: h.room_id,
        requester_principal_id: h.requester_principal_id,
        target_principal_id: h.target_principal_id,
        task: h.task,
        parent_run_id: h.parent_run_id,
        originating_message_id: h.originating_message_id,
        child_run_id: h.child_run_id,
        result_contribution_id: h.result_contribution_id,
        hop_depth: non_neg_u32(h.hop_depth, "negative handoff hop_depth")?,
        status: h.status,
        rejection_reason: h.rejection_reason,
        created_at: h.created_at,
    }))
}

async fn project_message_row(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    row: &MessageProjectionRow,
) -> Result<ContributionRecord, TurnStoreError> {
    let audience: Vec<PrincipalSummaryRecord> =
        serde_json::from_str(&row.audience_json).unwrap_or_default();
    let addressed_principal_ids: Vec<String> =
        serde_json::from_str(&row.addressed_principal_ids_json)
            .map_err(|_| TurnStoreError::CorruptData("invalid addressed_principal_ids_json"))?;

    let dispatch_meta: Option<StoredDispatchMetadata> = sqlx::query_scalar::<_, String>(
        "SELECT state_json FROM resource_states WHERE resource_id = ? AND room_id = ?",
    )
    .bind(&row.contribution_id)
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?
    .and_then(|raw| serde_json::from_str(&raw).ok());

    let (evidence_ids, linked_ids, latency_ms, latency_display, dissent, query) =
        match dispatch_meta {
            Some(meta) => (
                meta.evidence_ids,
                meta.linked_contribution_ids,
                meta.latency_ms,
                meta.latency_display,
                if row.contribution_kind == "message" {
                    None
                } else {
                    Some(meta.dissent)
                },
                meta.query,
            ),
            None => (
                Vec::new(),
                Vec::new(),
                None,
                None,
                if row.contribution_kind == "message" {
                    None
                } else {
                    Some(row.stance.as_deref() == Some("challenges"))
                },
                None,
            ),
        };

    let handoff = match row.handoff_id.as_deref() {
        Some(hid) => load_handoff_summary_tx(conn, room_id, hid).await?,
        None => None,
    };

    let author_handle = row.author_handle.clone().or_else(|| {
        Some(format!(
            "@{}",
            derive_member_handle(&row.author_principal_id)
        ))
    });

    Ok(ContributionRecord {
        contribution_id: row.contribution_id.clone(),
        room_id: row.room_id.clone(),
        order: non_neg_u64(row.message_order, "negative message_order")?,
        author: PrincipalSummaryRecord {
            principal_id: row.author_principal_id.clone(),
            kind: row.author_kind.clone(),
            display_name: row.author_display_name.clone(),
            handle: author_handle,
        },
        kind: row.contribution_kind.clone(),
        title: row.title.clone(),
        summary: row.summary.clone(),
        body: row.body.clone(),
        status: row.status.clone(),
        stance: row.stance.clone(),
        revision: non_neg_u64(row.revision, "negative message revision")?,
        created_at: row.created_at.clone(),
        evidence_ids,
        linked_contribution_ids: if linked_ids.is_empty() {
            None
        } else {
            Some(linked_ids)
        },
        latency_ms,
        latency_display,
        dissent,
        query,
        root_contribution_id: row.root_contribution_id.clone(),
        parent_contribution_id: row.parent_contribution_id.clone(),
        audience,
        addressed_principal_ids,
        turn_id: row.turn_id.clone(),
        bot_run_id: row.bot_run_id.clone(),
        handoff,
        pinned_by_me: false,
        pinned_in_room: false,
        in_collapsed_thread: None,
        linked_briefing_artifact_id: None,
        humans_only: None,
    })
}

async fn next_message_order_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<i64, TurnStoreError> {
    let current: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(message_order), 0) FROM room_messages WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_one(conn)
    .await?;
    current
        .checked_add(1)
        .ok_or(TurnStoreError::CorruptData("message_order overflow"))
}

async fn next_bot_queue_position_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_principal_id: &str,
) -> Result<i64, TurnStoreError> {
    let current: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(queue_position), 0) \
         FROM room_bot_runs \
         WHERE room_id = ? AND bot_principal_id = ? AND status = 'queued'",
    )
    .bind(room_id.as_str())
    .bind(bot_principal_id)
    .fetch_one(conn)
    .await?;
    current
        .checked_add(1)
        .ok_or(TurnStoreError::CorruptData("queue_position overflow"))
}

#[allow(clippy::too_many_arguments)]
async fn insert_message_search_document(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    contribution_id: &str,
    room_seq: i64,
    author_principal_id: Option<&str>,
    author_display_name: &str,
    title: &str,
    body: &str,
    created_at: &str,
) -> Result<(), TurnStoreError> {
    let hit_id = derive_search_hit_id(room_id, contribution_id);
    sqlx::query(
        "INSERT INTO room_search_documents ( \
             hit_id, room_id, kind, entity_id, room_seq, author_principal_id, \
             author_display_name, title, body, created_at \
         ) VALUES (?, ?, 'message', ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&hit_id)
    .bind(room_id.as_str())
    .bind(contribution_id)
    .bind(room_seq)
    .bind(author_principal_id)
    .bind(author_display_name)
    .bind(title)
    .bind(body)
    .bind(created_at)
    .execute(conn)
    .await?;
    Ok(())
}

async fn ensure_room_scoped_resource(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    resource_id: &str,
    created_at: &str,
) -> Result<(), TurnStoreError> {
    sqlx::query(
        "INSERT OR IGNORE INTO resources (id, owner_principal_id, room_id, created_at) \
         VALUES (?, NULL, ?, ?)",
    )
    .bind(resource_id)
    .bind(room_id.as_str())
    .bind(created_at)
    .execute(conn)
    .await?;
    Ok(())
}

async fn advance_room_head(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bump_revision: bool,
) -> Result<(i64, i64), TurnStoreError> {
    let current: Option<(i64, i64)> = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;

    let (next_revision, next_seq) = match current {
        Some((rev, seq)) => (
            if bump_revision {
                rev.checked_add(1)
                    .ok_or(TurnStoreError::CorruptData("room revision overflow"))?
            } else {
                rev.max(1)
            },
            seq.checked_add(1)
                .ok_or(TurnStoreError::CorruptData("room sequence overflow"))?,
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
        .execute(&mut *conn)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) VALUES (?, ?, ?)",
        )
        .bind(room_id.as_str())
        .bind(next_revision)
        .bind(next_seq)
        .execute(&mut *conn)
        .await?;
    }
    Ok((next_revision, next_seq))
}

#[allow(clippy::too_many_arguments)]
async fn append_durable_event(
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
) -> Result<(), TurnStoreError> {
    let event_id = derive_event_id(room_id, room_sequence, event_type, occurred_at);
    let payload_json = serde_json::to_string(payload)
        .map_err(|_| TurnStoreError::CorruptData("failed to serialize event payload"))?;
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
    .execute(conn)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_bot_run_event_payload(
    run_id: &str,
    turn_id: &str,
    bot_principal_id: &str,
    status: RoomBotRunStatus,
    revision: i64,
    execution_generation: i64,
    queue_position: Option<i64>,
    contribution_id: Option<&str>,
    failure_reason: Option<&str>,
) -> Result<serde_json::Value, TurnStoreError> {
    let queue_pos = match queue_position {
        Some(v) => Some(non_neg_u64(v, "negative queue_position")?),
        None => None,
    };
    Ok(serde_json::json!({
        "run_id": run_id,
        "turn_id": turn_id,
        "bot_principal_id": bot_principal_id,
        "status": status.as_str(),
        "revision": non_neg_u64(revision, "negative run revision")?,
        "execution_generation": non_neg_u64(execution_generation, "negative execution_generation")?,
        "queue_position": queue_pos,
        "contribution_id": contribution_id,
        "failure_reason": failure_reason,
    }))
}

fn format_encoded_failure_reason(reason: MissingContributionReason, detail: &str) -> String {
    let trimmed = detail.trim();
    let base = if trimmed.is_empty() {
        format!(
            "{}: bot run did not produce a contribution",
            reason.as_str()
        )
    } else if trimmed.starts_with(&format!("{}:", reason.as_str())) {
        trimmed.to_owned()
    } else {
        format!("{}: {trimmed}", reason.as_str())
    };
    base.chars().take(MAX_FAILURE_REASON_CHARS).collect()
}

fn classify_missing_contribution(
    status: RoomBotRunStatus,
    failure_reason: Option<&str>,
) -> (MissingContributionReason, String) {
    let raw = failure_reason.unwrap_or("").trim();
    if let Some((prefix, rest)) = raw.split_once(':') {
        if let Some(parsed) = MissingContributionReason::parse(prefix.trim()) {
            let detail_text = rest.trim();
            let detail = if detail_text.is_empty() {
                default_detail_for_reason(parsed).to_owned()
            } else {
                detail_text.chars().take(MAX_FAILURE_REASON_CHARS).collect()
            };
            return (parsed, detail);
        }
    }

    let reason = match status {
        RoomBotRunStatus::TimedOut => MissingContributionReason::TimedOut,
        RoomBotRunStatus::Cancelled => {
            if raw.contains("participant_removed") || raw.contains("removed") {
                MissingContributionReason::Removed
            } else {
                MissingContributionReason::Cancelled
            }
        }
        RoomBotRunStatus::RejectedStaleGeneration => MissingContributionReason::Cancelled,
        RoomBotRunStatus::Failed => {
            if raw.contains("budget") {
                MissingContributionReason::BudgetExceeded
            } else if raw.contains("approval") || raw.contains("disclosure") {
                MissingContributionReason::ApprovalDenied
            } else if raw.contains("removed") {
                MissingContributionReason::Removed
            } else if raw.contains("unavailable") || raw.contains("disabled") {
                MissingContributionReason::Unavailable
            } else {
                MissingContributionReason::Failed
            }
        }
        RoomBotRunStatus::Queued
        | RoomBotRunStatus::Running
        | RoomBotRunStatus::AwaitingApproval
        | RoomBotRunStatus::Completed => MissingContributionReason::Unavailable,
    };

    let detail = if raw.is_empty() {
        default_detail_for_reason(reason).to_owned()
    } else {
        raw.chars().take(MAX_FAILURE_REASON_CHARS).collect()
    };
    (reason, detail)
}

const fn default_detail_for_reason(reason: MissingContributionReason) -> &'static str {
    match reason {
        MissingContributionReason::Cancelled => "Run was cancelled before publication.",
        MissingContributionReason::Failed => "Run failed before producing a usable contribution.",
        MissingContributionReason::TimedOut => "Run exceeded the room execution timeout.",
        MissingContributionReason::Removed => "Participant was removed before completion.",
        MissingContributionReason::BudgetExceeded => "Run exceeded shared turn budget limits.",
        MissingContributionReason::ApprovalDenied => {
            "Required approval or disclosure authorization was denied."
        }
        MissingContributionReason::Unavailable => "Bot was unavailable to complete the run.",
    }
}

async fn derive_bot_contribution_id(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_principal_id: &PrincipalId,
    room_seq: i64,
    message_order: i64,
) -> Result<ContributionId, TurnStoreError> {
    for attempt in 0_u32..8 {
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq:turn:bot_contrib:v1\0");
        hasher.update(room_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(bot_principal_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(room_seq.to_le_bytes());
        hasher.update(message_order.to_le_bytes());
        hasher.update(attempt.to_le_bytes());
        let digest = hasher.finalize();
        let candidate = format!("ctb_{}", hex_prefix(&digest, 16));
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_messages WHERE contribution_id = ?)",
        )
        .bind(&candidate)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return ContributionId::parse(&candidate)
                .map_err(|_| TurnStoreError::CorruptData("derived invalid contribution_id"));
        }
    }
    Err(TurnStoreError::CorruptData(
        "failed to allocate unique bot contribution_id",
    ))
}

async fn derive_synthesis_run_id(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    turn_id: &str,
    coordinator_principal_id: &str,
) -> Result<String, TurnStoreError> {
    for attempt in 0_u32..8 {
        let mut hasher = Sha256::new();
        hasher.update(b"terminalq:turn:synthesis_run:v1\0");
        hasher.update(room_id.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(turn_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(coordinator_principal_id.as_bytes());
        hasher.update(attempt.to_le_bytes());
        let digest = hasher.finalize();
        let candidate = format!("run_{}", hex_prefix(&digest, 16));
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM room_bot_runs WHERE run_id = ?)")
                .bind(&candidate)
                .fetch_one(&mut *conn)
                .await?;
        if !exists {
            return Ok(candidate);
        }
    }
    Err(TurnStoreError::CorruptData(
        "failed to allocate unique synthesis run_id",
    ))
}

fn derive_search_hit_id(room_id: &RoomId, contribution_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:search_hit:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(contribution_id.as_bytes());
    let digest = hasher.finalize();
    format!("hit_{}", hex_prefix(&digest, 16))
}

fn derive_event_id(
    room_id: &RoomId,
    room_sequence: i64,
    event_type: &str,
    occurred_at: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:turn_event:v1\0");
    hasher.update(room_id.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(room_sequence.to_le_bytes());
    hasher.update(b"\0");
    hasher.update(event_type.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    let digest = hasher.finalize();
    format!("evt_{}", hex_prefix(&digest, 16))
}

fn derive_member_handle(principal_id: &str) -> String {
    let stripped = principal_id
        .strip_prefix("prn_")
        .unwrap_or(principal_id)
        .strip_suffix("_bot")
        .unwrap_or_else(|| principal_id.strip_prefix("prn_").unwrap_or(principal_id));
    if stripped.is_empty() {
        principal_id.to_owned()
    } else {
        stripped.to_owned()
    }
}

fn hex_prefix(bytes: &[u8], chars: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(chars);
    for &b in bytes {
        if out.len() >= chars {
            break;
        }
        out.push(HEX[(b >> 4) as usize] as char);
        if out.len() >= chars {
            break;
        }
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn validate_reply_body(body: &str) -> Result<(), TurnStoreError> {
    let char_len = body.chars().count();
    if body.trim().is_empty() || char_len == 0 || char_len > MAX_MESSAGE_BODY_CHARS {
        return Err(validation_error(
            "body",
            "invalid_length",
            "Bot reply body must be non-blank and at most 8000 characters.",
        ));
    }
    Ok(())
}

fn validation_error(
    field: &'static str,
    code: &'static str,
    message: &'static str,
) -> TurnStoreError {
    TurnStoreError::Validation(vec![RoomValidationError::new(field, code, message)])
}

fn parse_utc_epoch_secs(value: &str) -> Result<u64, TurnStoreError> {
    let dt = parse_utc_datetime(value)?;
    u64::try_from(dt.timestamp()).map_err(|_| {
        validation_error(
            "now",
            "invalid_timestamp",
            "Timestamp must not precede the Unix epoch.",
        )
    })
}

fn parse_utc_epoch_millis(value: &str) -> Result<u64, TurnStoreError> {
    let dt = parse_utc_datetime(value)?;
    u64::try_from(dt.timestamp_millis()).map_err(|_| {
        validation_error(
            "now",
            "invalid_timestamp",
            "Timestamp must not precede the Unix epoch.",
        )
    })
}

fn parse_utc_datetime(value: &str) -> Result<DateTime<chrono::Utc>, TurnStoreError> {
    if !value.ends_with('Z') {
        return Err(validation_error(
            "now",
            "invalid_timestamp",
            "Timestamp must be an RFC 3339 UTC string ending in Z.",
        ));
    }
    let dt = DateTime::parse_from_rfc3339(value).map_err(|_| {
        validation_error(
            "now",
            "invalid_timestamp",
            "Timestamp must be a valid RFC 3339 UTC date-time.",
        )
    })?;
    Ok(dt.with_timezone(&chrono::Utc))
}

fn non_neg_u64(value: i64, label: &'static str) -> Result<u64, TurnStoreError> {
    u64::try_from(value).map_err(|_| TurnStoreError::CorruptData(label))
}

fn non_neg_u32(value: i64, label: &'static str) -> Result<u32, TurnStoreError> {
    u32::try_from(value).map_err(|_| TurnStoreError::CorruptData(label))
}

// Re-export domain types that callers commonly pair with `TurnStore` without
// duplicating definitions.
pub use terminalq_domain::identity::PrincipalKind as TurnPrincipalKind;
pub use terminalq_domain::membership::{
    HistoryBoundary as TurnHistoryBoundary, RoomAction as TurnRoomAction,
    RoomMembershipRole as TurnRoomRole,
};
