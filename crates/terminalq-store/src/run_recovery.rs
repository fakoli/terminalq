//! Restart recovery and zero-execution history replay (`terminalq-03-runtime:T309`, R013).
//!
//! On process restart, any dispatched in-flight `BotRun` or `tool_calls` row
//! without confirmation is reconciled atomically into an `interrupted` /
//! `uncertain` outcome requiring reconciliation, with `execution_generation`
//! advanced to fence orphaned workers and stale leases cleared. Replaying
//! durable history is strictly read-only and initiates zero executions.

#![forbid(unsafe_code)]

use crate::bot_runs::{
    ActiveToolCallRow, BOT_RUN_SELECT_COLUMNS, BotRunRecord, BotRunRow, BotRunStoreError,
    CompletionOutcome, EventCauseKind, append_bot_run_status_event_tx, cancel_run_approvals_tx,
    decode_bot_run_row, insert_runtime_audit_record_tx, load_run_by_id_tx,
    transition_tool_call_terminal_tx,
};
use crate::events::{
    DurableEvent, EventStore, EventStoreError, ReplayCursor, ReplayDecision, ReplayLimits,
    ReplayPageDecision, ReplayReset,
};
use crate::runtime_bots::{RuntimeValidationError, validate_utc_timestamp};
use sqlx::{SqliteConnection, SqlitePool};
use std::fmt;
use terminalq_domain::bot_run::{BotRunError, BotRunId, BotRunState, ExecutionGeneration};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::EventId;
use terminalq_domain::room::RoomId;

const FAILURE_CODE_INTERRUPTED_ON_RESTART: &str = "interrupted_on_restart";
const FAILURE_CODE_INTERRUPTED_BEFORE_DISPATCH: &str = "interrupted_before_dispatch";
const DETAIL_INTERRUPTED_UNCERTAIN: &str = "Run or external invocation was dispatched before restart without confirmation and requires reconciliation.";
const DETAIL_INTERRUPTED_BEFORE_DISPATCH: &str =
    "Queued run was interrupted before dispatch during restart.";
const TOOL_UNCERTAIN_SUMMARY: &str =
    "Tool invocation was dispatched before restart without confirmation; requires reconciliation.";
const TOOL_CANCELLED_ON_RESTART_SUMMARY: &str =
    "Pending tool invocation cancelled during restart recovery before execution.";

/// Command to run restart recovery across all rooms (or one specific room).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartRecoveryCommand {
    pub recovered_at: String,
    pub room_id: Option<RoomId>,
    pub actor_principal_id: Option<PrincipalId>,
}

/// Recovery result for a single reconciled `BotRun`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredRunRecord {
    pub run: BotRunRecord,
    pub previous_status: BotRunState,
    pub previous_generation: ExecutionGeneration,
    pub requires_reconciliation: bool,
    pub event_id: EventId,
    pub room_sequence: i64,
    pub uncertain_tool_call_ids: Vec<String>,
    pub cancelled_tool_call_ids: Vec<String>,
    pub cancelled_approval_ids: Vec<String>,
}

/// Summary returned by [`RunRecoveryStore::recover_on_restart`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartRecoveryReport {
    pub recovered_runs: Vec<RecoveredRunRecord>,
    pub orphaned_uncertain_tool_call_ids: Vec<String>,
    pub released_lease_count: usize,
    /// Always `0`: restart recovery never silently retries or initiates new executions.
    pub executions_initiated: usize,
}

/// Interrupted or uncertain run exposed for operator/user reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconciliationItem {
    pub run: BotRunRecord,
    pub uncertain_tool_call_ids: Vec<String>,
    pub requires_reconciliation: bool,
    pub retry_blocked_reason: Option<String>,
}

/// Read-only history replay report proving zero side effects and zero executions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryReplayReport {
    pub room_id: RoomId,
    pub latest_sequence: i64,
    pub events: Vec<DurableEvent>,
    pub runs: Vec<BotRunRecord>,
    pub reconciliation_items: Vec<ReconciliationItem>,
    /// Always `0`: replaying durable history never initiates executions.
    pub executions_initiated: usize,
}

/// Controlled failures returned by [`RunRecoveryStore`].
#[derive(Debug)]
pub enum RunRecoveryError {
    Validation(Vec<RuntimeValidationError>),
    RunStore(BotRunStoreError),
    EventStore(EventStoreError),
    ReplayReset {
        reason: ReplayReset,
        latest_sequence: i64,
    },
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for RunRecoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(
                    f,
                    "run recovery validation failed ({} error(s))",
                    errors.len()
                )
            }
            Self::RunStore(error) => write!(f, "run recovery store error: {error}"),
            Self::EventStore(error) => write!(f, "run recovery event store error: {error}"),
            Self::ReplayReset {
                reason,
                latest_sequence,
            } => write!(
                f,
                "history replay requires reset ({reason:?}) at sequence {latest_sequence}"
            ),
            Self::Storage(error) => write!(f, "run recovery storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt run recovery data: {detail}"),
        }
    }
}

impl std::error::Error for RunRecoveryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RunStore(error) => Some(error),
            Self::EventStore(error) => Some(error),
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for RunRecoveryError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<BotRunStoreError> for RunRecoveryError {
    fn from(error: BotRunStoreError) -> Self {
        Self::RunStore(error)
    }
}

impl From<EventStoreError> for RunRecoveryError {
    fn from(error: EventStoreError) -> Self {
        Self::EventStore(error)
    }
}

/// Cloneable SQLite store for restart recovery and read-only history replay.
#[derive(Debug, Clone)]
pub struct RunRecoveryStore {
    pool: SqlitePool,
}

impl RunRecoveryStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Reconciles any active runs and unconfirmed in-flight tool invocations
    /// present on restart inside a single `BEGIN IMMEDIATE` transaction.
    ///
    /// - Dispatched in-flight runs (`running`, `awaiting_approval`, runs with an
    ///   active lease, `started_at IS NOT NULL`, or any `running`/`uncertain`
    ///   tool call) are marked `interrupted` with
    ///   `has_uncertain_external_effect = true` and
    ///   `completion_outcome = 'interrupted_uncertain'`, requiring explicit
    ///   reconciliation before any retry.
    /// - Purely queued runs that were never dispatched (`queued`, no lease,
    ///   `started_at IS NULL`, no `running`/`uncertain` tool calls) are marked
    ///   `interrupted` with `has_uncertain_external_effect = false`.
    /// - Every reconciled run advances `execution_generation` to fence orphaned
    ///   workers, drops its execution lease, cancels pending/approved unconsumed
    ///   approvals, marks `running` tool calls `uncertain` and unstarted tool
    ///   calls `cancelled`, and appends ordered durable events + audit records.
    /// - Safe and idempotent across repeated restarts: initiates zero executions.
    pub async fn recover_on_restart(
        &self,
        cmd: RestartRecoveryCommand,
    ) -> Result<RestartRecoveryReport, RunRecoveryError> {
        if let Err(err) = validate_utc_timestamp(&cmd.recovered_at, "recovered_at") {
            return Err(RunRecoveryError::Validation(vec![err]));
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let active_runs = load_active_runs_tx(&mut tx, cmd.room_id.as_ref()).await?;
        let mut recovered_runs = Vec::with_capacity(active_runs.len());
        let mut released_lease_count = 0usize;

        for run in active_runs {
            let previous_status = run.status;
            let previous_generation = run.execution_generation;

            let had_lease: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM bot_run_leases WHERE run_id = ?)")
                    .bind(run.run_id.as_str())
                    .fetch_one(&mut *tx)
                    .await?;
            if had_lease {
                let deleted = sqlx::query("DELETE FROM bot_run_leases WHERE run_id = ?")
                    .bind(run.run_id.as_str())
                    .execute(&mut *tx)
                    .await?;
                released_lease_count += usize::try_from(deleted.rows_affected()).unwrap_or(0);
            }

            let cancelled_approval_ids = cancel_run_approvals_tx(
                &mut tx,
                &run.room_id,
                &run.run_id,
                cmd.actor_principal_id.as_ref(),
                &cmd.recovered_at,
            )
            .await?;

            let (uncertain_tool_call_ids, cancelled_tool_call_ids, existing_uncertain_tools) =
                reconcile_run_tool_calls_tx(
                    &mut tx,
                    &run.room_id,
                    &run.run_id,
                    cmd.actor_principal_id.as_ref(),
                    &cmd.recovered_at,
                )
                .await?;

            let dispatched_without_confirmation = matches!(
                previous_status,
                BotRunState::Running | BotRunState::AwaitingApproval
            ) || had_lease
                || run.started_at.is_some()
                || run.has_uncertain_external_effect
                || !uncertain_tool_call_ids.is_empty()
                || existing_uncertain_tools > 0;

            let next_generation = run
                .execution_generation
                .checked_next()
                .map_err(|_| BotRunStoreError::Domain(BotRunError::GenerationOverflow))?;
            let next_revision = run
                .revision
                .checked_next()
                .map_err(|_| BotRunStoreError::CorruptData("bot run revision overflow"))?;

            let (completion_outcome, failure_code, failure_detail, audit_outcome_code) =
                if dispatched_without_confirmation {
                    (
                        Some(CompletionOutcome::InterruptedUncertain.as_str()),
                        FAILURE_CODE_INTERRUPTED_ON_RESTART,
                        DETAIL_INTERRUPTED_UNCERTAIN,
                        "interrupted_uncertain",
                    )
                } else {
                    (
                        None,
                        FAILURE_CODE_INTERRUPTED_BEFORE_DISPATCH,
                        DETAIL_INTERRUPTED_BEFORE_DISPATCH,
                        "interrupted_before_dispatch",
                    )
                };

            sqlx::query(
                "UPDATE bot_runs
                 SET status = 'interrupted',
                     revision = ?,
                     execution_generation = ?,
                     has_uncertain_external_effect = ?,
                     completion_outcome = ?,
                     failure_code = ?,
                     failure_detail = ?,
                     completed_at = ?,
                     updated_at = ?
                 WHERE run_id = ? AND revision = ? AND execution_generation = ?",
            )
            .bind(next_revision.as_i64())
            .bind(next_generation.as_i64())
            .bind(i64::from(dispatched_without_confirmation))
            .bind(completion_outcome)
            .bind(failure_code)
            .bind(failure_detail)
            .bind(&cmd.recovered_at)
            .bind(&cmd.recovered_at)
            .bind(run.run_id.as_str())
            .bind(run.revision.as_i64())
            .bind(run.execution_generation.as_i64())
            .execute(&mut *tx)
            .await?;

            let updated_run = load_run_by_id_tx(&mut tx, &run.run_id).await?;
            let (event_id, room_sequence) = append_bot_run_status_event_tx(
                &mut tx,
                &updated_run,
                EventCauseKind::System,
                cmd.actor_principal_id.as_ref(),
                &cmd.recovered_at,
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
                "run_recovered",
                "fail_closed",
                updated_run.policy_revision.as_i64(),
                audit_outcome_code,
                failure_detail,
                &cmd.recovered_at,
                updated_run.revision.get(),
            )
            .await?;

            recovered_runs.push(RecoveredRunRecord {
                run: updated_run,
                previous_status,
                previous_generation,
                requires_reconciliation: dispatched_without_confirmation,
                event_id,
                room_sequence,
                uncertain_tool_call_ids,
                cancelled_tool_call_ids,
                cancelled_approval_ids,
            });
        }

        // Reconcile any remaining in-flight `running` tool calls whose parent
        // run was already terminal before recovery started.
        let orphaned_uncertain_tool_call_ids = reconcile_orphaned_running_tool_calls_tx(
            &mut tx,
            cmd.room_id.as_ref(),
            cmd.actor_principal_id.as_ref(),
            &cmd.recovered_at,
        )
        .await?;

        // Clean up any stale leases left behind (e.g. if a test seeded a lease
        // independently within the target room scope).
        let extra_deleted = match cmd.room_id.as_ref() {
            Some(room_id) => {
                sqlx::query("DELETE FROM bot_run_leases WHERE room_id = ?")
                    .bind(room_id.as_str())
                    .execute(&mut *tx)
                    .await?
            }
            None => {
                sqlx::query("DELETE FROM bot_run_leases")
                    .execute(&mut *tx)
                    .await?
            }
        };
        released_lease_count += usize::try_from(extra_deleted.rows_affected()).unwrap_or(0);

        tx.commit().await?;

        Ok(RestartRecoveryReport {
            recovered_runs,
            orphaned_uncertain_tool_call_ids,
            released_lease_count,
            executions_initiated: 0,
        })
    }

    /// Lists every interrupted or uncertain run requiring reconciliation
    /// (strictly read-only; initiates zero executions).
    pub async fn list_reconciliation_items(
        &self,
        room_id: Option<&RoomId>,
    ) -> Result<Vec<ReconciliationItem>, RunRecoveryError> {
        let mut conn = self.pool.acquire().await?;
        load_reconciliation_items_tx(&mut conn, room_id).await
    }

    /// Replays durable room history for an authorized principal and inspects
    /// run/reconciliation state without mutating the database or initiating any
    /// execution.
    pub async fn replay_room_history_readonly(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: Option<ReplayCursor>,
        limits: ReplayLimits,
    ) -> Result<HistoryReplayReport, RunRecoveryError> {
        let event_store = EventStore::new(self.pool.clone());
        let window = match event_store
            .replay(principal_id, room_id, after_sequence, limits)
            .await?
        {
            ReplayDecision::Events(window) => window,
            ReplayDecision::Reset {
                reason,
                latest_sequence,
            } => {
                return Err(RunRecoveryError::ReplayReset {
                    reason,
                    latest_sequence,
                });
            }
        };

        let mut cursor = match after_sequence {
            Some(ReplayCursor::Sequence(seq)) => seq,
            Some(ReplayCursor::AheadOfStore) => window.latest_sequence(),
            None => 0,
        };
        let mut events = Vec::new();
        while cursor < window.latest_sequence() {
            match event_store
                .replay_page(
                    principal_id,
                    room_id,
                    cursor,
                    window.latest_sequence(),
                    limits,
                )
                .await?
            {
                ReplayPageDecision::Events(page) => {
                    let page_events = page.into_events();
                    if page_events.is_empty() {
                        break;
                    }
                    cursor = page_events
                        .last()
                        .map(DurableEvent::room_sequence)
                        .unwrap_or(window.latest_sequence());
                    events.extend(page_events);
                }
                ReplayPageDecision::Reset { reason } => {
                    return Err(RunRecoveryError::ReplayReset {
                        reason,
                        latest_sequence: window.latest_sequence(),
                    });
                }
            }
        }

        let mut conn = self.pool.acquire().await?;
        let sql = format!(
            "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
             WHERE room_id = ?
             ORDER BY created_at ASC, run_id ASC"
        );
        let run_rows: Vec<BotRunRow> = sqlx::query_as(&sql)
            .bind(room_id.as_str())
            .fetch_all(&mut *conn)
            .await?;
        let runs: Vec<BotRunRecord> = run_rows
            .into_iter()
            .map(decode_bot_run_row)
            .collect::<Result<_, _>>()?;
        let reconciliation_items = load_reconciliation_items_tx(&mut conn, Some(room_id)).await?;

        Ok(HistoryReplayReport {
            room_id: room_id.clone(),
            latest_sequence: window.latest_sequence(),
            events,
            runs,
            reconciliation_items,
            executions_initiated: 0,
        })
    }
}

async fn load_active_runs_tx(
    conn: &mut SqliteConnection,
    room_id: Option<&RoomId>,
) -> Result<Vec<BotRunRecord>, RunRecoveryError> {
    let rows: Vec<BotRunRow> = match room_id {
        Some(room_id) => {
            let sql = format!(
                "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
                 WHERE room_id = ?
                   AND status IN ('queued', 'running', 'awaiting_approval')
                 ORDER BY created_at ASC, run_id ASC"
            );
            sqlx::query_as(&sql)
                .bind(room_id.as_str())
                .fetch_all(conn)
                .await?
        }
        None => {
            let sql = format!(
                "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
                 WHERE status IN ('queued', 'running', 'awaiting_approval')
                 ORDER BY created_at ASC, run_id ASC"
            );
            sqlx::query_as(&sql).fetch_all(conn).await?
        }
    };
    rows.into_iter()
        .map(decode_bot_run_row)
        .map(|res| res.map_err(RunRecoveryError::from))
        .collect()
}

async fn reconcile_run_tool_calls_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    run_id: &BotRunId,
    actor_principal_id: Option<&PrincipalId>,
    recovered_at: &str,
) -> Result<(Vec<String>, Vec<String>, i64), RunRecoveryError> {
    let existing_uncertain: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM tool_calls WHERE room_id = ? AND run_id = ? AND status = 'uncertain'",
    )
    .bind(room_id.as_str())
    .bind(run_id.as_str())
    .fetch_one(&mut *conn)
    .await?;

    let rows: Vec<ActiveToolCallRow> = sqlx::query_as(
        "SELECT tool_call_id, run_id, turn_id, bot_id, tool_id, tool_version, status,
                revision, execution_generation, execution_mode, approval_id,
                evidence_ids_json, safe_input_summary
         FROM tool_calls
         WHERE room_id = ? AND run_id = ?
           AND status IN ('requested', 'awaiting_approval', 'authorized', 'running')
         ORDER BY requested_at ASC, tool_call_id ASC",
    )
    .bind(room_id.as_str())
    .bind(run_id.as_str())
    .fetch_all(&mut *conn)
    .await?;

    let mut uncertain_ids = Vec::new();
    let mut cancelled_ids = Vec::new();
    for row in rows {
        let was_running = row.6 == "running";
        if was_running {
            let id = transition_tool_call_terminal_tx(
                conn,
                room_id,
                row,
                "uncertain",
                TOOL_UNCERTAIN_SUMMARY,
                actor_principal_id,
                recovered_at,
            )
            .await?;
            uncertain_ids.push(id);
        } else {
            let id = transition_tool_call_terminal_tx(
                conn,
                room_id,
                row,
                "cancelled",
                TOOL_CANCELLED_ON_RESTART_SUMMARY,
                actor_principal_id,
                recovered_at,
            )
            .await?;
            cancelled_ids.push(id);
        }
    }
    Ok((uncertain_ids, cancelled_ids, existing_uncertain))
}

#[derive(sqlx::FromRow)]
struct OrphanedToolCallRow {
    room_id: String,
    tool_call_id: String,
    run_id: String,
    turn_id: String,
    bot_id: String,
    tool_id: String,
    tool_version: String,
    status: String,
    revision: i64,
    execution_generation: i64,
    execution_mode: String,
    approval_id: Option<String>,
    evidence_ids_json: String,
    safe_input_summary: String,
}

async fn reconcile_orphaned_running_tool_calls_tx(
    conn: &mut SqliteConnection,
    room_id: Option<&RoomId>,
    actor_principal_id: Option<&PrincipalId>,
    recovered_at: &str,
) -> Result<Vec<String>, RunRecoveryError> {
    let raw: Vec<OrphanedToolCallRow> = match room_id {
        Some(room_id) => sqlx::query_as(
            "SELECT room_id, tool_call_id, run_id, turn_id, bot_id, tool_id, tool_version, status,
                        revision, execution_generation, execution_mode, approval_id,
                        evidence_ids_json, safe_input_summary
                 FROM tool_calls
                 WHERE room_id = ? AND status = 'running'
                 ORDER BY requested_at ASC, tool_call_id ASC",
        )
        .bind(room_id.as_str())
        .fetch_all(&mut *conn)
        .await?,
        None => sqlx::query_as(
            "SELECT room_id, tool_call_id, run_id, turn_id, bot_id, tool_id, tool_version, status,
                        revision, execution_generation, execution_mode, approval_id,
                        evidence_ids_json, safe_input_summary
                 FROM tool_calls
                 WHERE status = 'running'
                 ORDER BY requested_at ASC, tool_call_id ASC",
        )
        .fetch_all(&mut *conn)
        .await?,
    };

    let mut orphaned_ids = Vec::with_capacity(raw.len());
    for item in raw {
        let room_id = RoomId::parse(item.room_id)
            .map_err(|_| RunRecoveryError::CorruptData("invalid tool_call room_id"))?;
        let row: ActiveToolCallRow = (
            item.tool_call_id,
            item.run_id,
            item.turn_id,
            item.bot_id,
            item.tool_id,
            item.tool_version,
            item.status,
            item.revision,
            item.execution_generation,
            item.execution_mode,
            item.approval_id,
            item.evidence_ids_json,
            item.safe_input_summary,
        );
        let id = transition_tool_call_terminal_tx(
            conn,
            &room_id,
            row,
            "uncertain",
            TOOL_UNCERTAIN_SUMMARY,
            actor_principal_id,
            recovered_at,
        )
        .await?;
        orphaned_ids.push(id);
    }
    Ok(orphaned_ids)
}

async fn load_reconciliation_items_tx(
    conn: &mut SqliteConnection,
    room_id: Option<&RoomId>,
) -> Result<Vec<ReconciliationItem>, RunRecoveryError> {
    let rows: Vec<BotRunRow> = match room_id {
        Some(room_id) => {
            let sql = format!(
                "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
                 WHERE room_id = ?
                   AND (
                       status = 'interrupted'
                       OR has_uncertain_external_effect = 1
                       OR EXISTS (
                           SELECT 1 FROM tool_calls tc
                           WHERE tc.run_id = bot_runs.run_id AND tc.status = 'uncertain'
                       )
                   )
                 ORDER BY created_at ASC, run_id ASC"
            );
            sqlx::query_as(&sql)
                .bind(room_id.as_str())
                .fetch_all(&mut *conn)
                .await?
        }
        None => {
            let sql = format!(
                "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
                 WHERE status = 'interrupted'
                    OR has_uncertain_external_effect = 1
                    OR EXISTS (
                        SELECT 1 FROM tool_calls tc
                        WHERE tc.run_id = bot_runs.run_id AND tc.status = 'uncertain'
                    )
                 ORDER BY created_at ASC, run_id ASC"
            );
            sqlx::query_as(&sql).fetch_all(&mut *conn).await?
        }
    };

    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let run = decode_bot_run_row(row)?;
        let uncertain_tool_call_ids: Vec<(String,)> = sqlx::query_as(
            "SELECT tool_call_id FROM tool_calls
             WHERE run_id = ? AND status = 'uncertain'
             ORDER BY requested_at ASC, tool_call_id ASC",
        )
        .bind(run.run_id.as_str())
        .fetch_all(&mut *conn)
        .await?;
        let uncertain_tool_call_ids: Vec<String> = uncertain_tool_call_ids
            .into_iter()
            .map(|(id,)| id)
            .collect();
        let requires_reconciliation =
            run.has_uncertain_external_effect || !uncertain_tool_call_ids.is_empty();
        let domain_run = run.to_domain_run()?;
        let retry_blocked_reason = match domain_run.require_safe_recovery() {
            Ok(()) if uncertain_tool_call_ids.is_empty() => None,
            Ok(()) => Some(
                "run has uncertain tool invocations that require explicit reconciliation"
                    .to_owned(),
            ),
            Err(error) => Some(error.to_string()),
        };
        items.push(ReconciliationItem {
            run,
            uncertain_tool_call_ids,
            requires_reconciliation,
            retry_blocked_reason,
        });
    }
    Ok(items)
}
