//! Restart recovery and zero-execution history replay (`terminalq-03-runtime:T309`, R013).
//!
//! On process restart, any dispatched in-flight `BotRun` or `tool_calls` row
//! without confirmation is reconciled atomically into an `interrupted` /
//! `uncertain` outcome requiring reconciliation, with `execution_generation`
//! advanced to fence orphaned workers and stale leases cleared. Replaying
//! durable history executes inside a single read-only SQLite snapshot
//! transaction and initiates zero executions.

#![forbid(unsafe_code)]

use crate::bot_runs::{
    ACTIVE_TOOL_CALL_SELECT_COLUMNS, ActiveToolCallRow, BOT_RUN_SELECT_COLUMNS, BotRunRecord,
    BotRunRow, BotRunStoreError, CompletionOutcome, EventCauseKind, append_bot_run_status_event_tx,
    cancel_run_approvals_tx, decode_bot_run_row, insert_runtime_audit_record_tx, load_run_by_id_tx,
    reconcile_run_tool_calls_for_interruption_tx, transition_tool_call_terminal_tx,
};
use crate::events::{
    EventStoreError, RUNTIME_DURABLE_EVENT_TYPES, ReplayCursor, ReplayLimits, ReplayReset,
};
use crate::runtime_bots::{
    RuntimeConflictCode, RuntimeValidationError, is_valid_contract_identifier,
    validate_utc_timestamp,
};
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool};
use std::fmt;
use terminalq_domain::bot_run::{BotRunError, BotRunState, ExecutionGeneration};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, Revision};
use terminalq_domain::room::{ResourceId, RoomId};

const FAILURE_CODE_INTERRUPTED_ON_RESTART: &str = "interrupted_on_restart";
const FAILURE_CODE_INTERRUPTED_BEFORE_DISPATCH: &str = "interrupted_before_dispatch";
const DETAIL_INTERRUPTED_UNCERTAIN: &str = "Run or external invocation was dispatched before restart without confirmation and requires reconciliation.";
const DETAIL_INTERRUPTED_BEFORE_DISPATCH: &str =
    "Queued run was interrupted before dispatch during restart.";
const TOOL_UNCERTAIN_SUMMARY: &str =
    "Tool invocation was dispatched before restart without confirmation; requires reconciliation.";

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

/// A validated durable room event read inside a single read-only replay snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayedRoomEvent {
    event_id: EventId,
    room_id: RoomId,
    room_sequence: i64,
    event_type: String,
    entity_id: ResourceId,
    entity_revision: Revision,
    cause_kind: String,
    actor_principal_id: Option<PrincipalId>,
    occurred_at: String,
    payload_json: String,
}

impl ReplayedRoomEvent {
    pub fn event_id(&self) -> &str {
        self.event_id.as_str()
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub const fn room_sequence(&self) -> i64 {
        self.room_sequence
    }

    pub fn event_type(&self) -> &str {
        &self.event_type
    }

    pub fn entity_id(&self) -> &ResourceId {
        &self.entity_id
    }

    pub const fn entity_revision(&self) -> Revision {
        self.entity_revision
    }

    pub fn cause_kind(&self) -> &str {
        &self.cause_kind
    }

    pub fn actor_principal_id(&self) -> Option<&PrincipalId> {
        self.actor_principal_id.as_ref()
    }

    pub fn occurred_at(&self) -> &str {
        &self.occurred_at
    }

    pub fn payload_json(&self) -> &str {
        &self.payload_json
    }

    /// Builds the exact single-object data envelope declared by the SSE contract.
    pub fn envelope(&self) -> Result<Value, EventStoreError> {
        let payload: Value = serde_json::from_str(&self.payload_json)
            .map_err(|_| EventStoreError::CorruptData("invalid durable event payload"))?;
        if !payload.is_object() {
            return Err(EventStoreError::CorruptData(
                "durable event payload is not an object",
            ));
        }
        Ok(json!({
            "event_id": self.event_id(),
            "room_id": self.room_id.as_str(),
            "room_seq": self.room_sequence,
            "event_type": self.event_type,
            "entity_id": self.entity_id.as_str(),
            "entity_revision": self.entity_revision.get(),
            "cause": {
                "kind": self.cause_kind,
                "actor_principal_id": self.actor_principal_id.as_ref().map(PrincipalId::as_str),
                "request_id": null,
            },
            "occurred_at": self.occurred_at,
            "payload": payload,
        }))
    }
}

/// Read-only history replay report proving one consistent snapshot, zero side
/// effects and zero executions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryReplayReport {
    pub room_id: RoomId,
    pub latest_sequence: i64,
    pub events: Vec<ReplayedRoomEvent>,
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

            let deleted_lease = sqlx::query("DELETE FROM bot_run_leases WHERE run_id = ?")
                .bind(run.run_id.as_str())
                .execute(&mut *tx)
                .await?;
            let deleted_rows = usize::try_from(deleted_lease.rows_affected()).unwrap_or(0);
            let had_lease = deleted_rows > 0;
            released_lease_count += deleted_rows;

            let cancelled_approval_ids = cancel_run_approvals_tx(
                &mut tx,
                &run.room_id,
                &run.run_id,
                cmd.actor_principal_id.as_ref(),
                &cmd.recovered_at,
            )
            .await?;

            let (uncertain_tool_call_ids, cancelled_tool_call_ids, had_existing_uncertain) =
                reconcile_run_tool_calls_for_interruption_tx(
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
                || had_existing_uncertain;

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

            let updated = sqlx::query(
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
            if updated.rows_affected() != 1 {
                return Err(RunRecoveryError::RunStore(BotRunStoreError::Conflict {
                    code: RuntimeConflictCode::StaleRevision,
                    detail: "bot run changed concurrently during restart recovery".to_owned(),
                }));
            }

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

        // Clean up any stale leases left behind within the target scope.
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
        let mut tx = self.pool.begin().await?;
        let items = load_reconciliation_items_tx(&mut tx, room_id).await?;
        tx.rollback().await?;
        Ok(items)
    }

    /// Replays durable room history for an authorized principal and inspects
    /// run/reconciliation state inside ONE consistent read-only SQLite snapshot
    /// transaction without mutating the database or initiating any execution.
    pub async fn replay_room_history_readonly(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: Option<ReplayCursor>,
        limits: ReplayLimits,
    ) -> Result<HistoryReplayReport, RunRecoveryError> {
        let event_cap =
            i64::try_from(limits.event_cap).map_err(|_| EventStoreError::InvalidCursor)?;
        let byte_cap =
            i64::try_from(limits.byte_cap).map_err(|_| EventStoreError::InvalidCursor)?;
        if event_cap < 1 || byte_cap < 1 {
            return Err(EventStoreError::InvalidCursor.into());
        }
        if matches!(after_sequence, Some(ReplayCursor::Sequence(sequence)) if sequence < 0) {
            return Err(EventStoreError::InvalidCursor.into());
        }

        // Single read-only DEFERRED transaction holds one consistent MVCC
        // snapshot across authorization, event replay, bot_runs and tool_calls.
        let mut tx = self.pool.begin().await?;

        let room_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ?)")
                .bind(room_id.as_str())
                .fetch_one(&mut *tx)
                .await?;
        if !room_exists {
            return Err(EventStoreError::RoomNotFound.into());
        }
        let authorized: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ?)",
        )
        .bind(room_id.as_str())
        .bind(principal_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        if !authorized {
            return Err(EventStoreError::Unauthorized.into());
        }

        let latest_sequence: i64 = sqlx::query_scalar(
            "SELECT COALESCE(
                 (SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?), 0
             )",
        )
        .bind(room_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        if latest_sequence < 0 {
            return Err(EventStoreError::CorruptData("negative room event watermark").into());
        }

        let start_cursor = match after_sequence.unwrap_or(ReplayCursor::Sequence(0)) {
            ReplayCursor::Sequence(sequence) => sequence,
            ReplayCursor::AheadOfStore => {
                return Err(RunRecoveryError::ReplayReset {
                    reason: ReplayReset::SequenceGap,
                    latest_sequence,
                });
            }
        };
        if start_cursor > latest_sequence {
            return Err(RunRecoveryError::ReplayReset {
                reason: ReplayReset::SequenceGap,
                latest_sequence,
            });
        }

        if start_cursor < latest_sequence {
            let earliest_sequence: Option<i64> = sqlx::query_scalar(
                "SELECT MIN(room_sequence) FROM durable_events WHERE room_id = ?",
            )
            .bind(room_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            let Some(earliest_sequence) = earliest_sequence else {
                return Err(RunRecoveryError::ReplayReset {
                    reason: ReplayReset::ReplayExpired,
                    latest_sequence,
                });
            };
            let expected_first = start_cursor
                .checked_add(1)
                .ok_or(EventStoreError::InvalidCursor)?;
            if earliest_sequence > expected_first {
                return Err(RunRecoveryError::ReplayReset {
                    reason: ReplayReset::ReplayExpired,
                    latest_sequence,
                });
            }
        }

        let mut events = Vec::new();
        let mut cursor = start_cursor;
        while cursor < latest_sequence {
            let page = read_replay_page_in_tx(
                &mut tx,
                room_id,
                cursor,
                latest_sequence,
                event_cap,
                byte_cap,
            )
            .await?;
            if page.is_empty() {
                break;
            }
            cursor = page
                .last()
                .map(ReplayedRoomEvent::room_sequence)
                .unwrap_or(latest_sequence);
            events.extend(page);
        }

        let sql = format!(
            "SELECT {BOT_RUN_SELECT_COLUMNS} FROM bot_runs
             WHERE room_id = ?
             ORDER BY created_at ASC, run_id ASC"
        );
        let run_rows: Vec<BotRunRow> = sqlx::query_as(&sql)
            .bind(room_id.as_str())
            .fetch_all(&mut *tx)
            .await?;
        let runs: Vec<BotRunRecord> = run_rows
            .into_iter()
            .map(decode_bot_run_row)
            .collect::<Result<_, _>>()?;
        let reconciliation_items = load_reconciliation_items_tx(&mut tx, Some(room_id)).await?;

        tx.rollback().await?;

        Ok(HistoryReplayReport {
            room_id: room_id.clone(),
            latest_sequence,
            events,
            runs,
            reconciliation_items,
            executions_initiated: 0,
        })
    }
}

type DurableEventRow = (
    String,
    String,
    i64,
    String,
    String,
    i64,
    String,
    Option<String>,
    String,
    String,
);

async fn read_replay_page_in_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    after_sequence: i64,
    through_sequence: i64,
    event_cap: i64,
    byte_cap: i64,
) -> Result<Vec<ReplayedRoomEvent>, RunRecoveryError> {
    let expected_first = after_sequence
        .checked_add(1)
        .ok_or(EventStoreError::InvalidCursor)?;
    let metadata: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT room_sequence,
                length(CAST(event_id AS BLOB)) + length(CAST(room_id AS BLOB)) +
                length(CAST(event_type AS BLOB)) + length(CAST(entity_id AS BLOB)) +
                length(CAST(cause_kind AS BLOB)) +
                length(CAST(COALESCE(actor_principal_id, '') AS BLOB)) +
                length(CAST(occurred_at AS BLOB)) + length(CAST(payload_json AS BLOB)) + 128
         FROM durable_events
         WHERE room_id = ? AND room_sequence > ? AND room_sequence <= ?
         ORDER BY room_sequence ASC
         LIMIT ?",
    )
    .bind(room_id.as_str())
    .bind(after_sequence)
    .bind(through_sequence)
    .bind(event_cap)
    .fetch_all(&mut *conn)
    .await?;

    if metadata.is_empty() {
        return Err(RunRecoveryError::ReplayReset {
            reason: ReplayReset::SequenceGap,
            latest_sequence: through_sequence,
        });
    }

    let mut expected_sequence = expected_first;
    let mut selected_bytes = 0_i64;
    let mut page_end = None;
    for (sequence, encoded_bytes) in metadata {
        if sequence != expected_sequence || encoded_bytes < 0 {
            return Err(RunRecoveryError::ReplayReset {
                reason: ReplayReset::SequenceGap,
                latest_sequence: through_sequence,
            });
        }
        if page_end.is_none() && encoded_bytes > byte_cap {
            return Err(EventStoreError::ReplayEventTooLarge.into());
        }
        let Some(next_bytes) = selected_bytes.checked_add(encoded_bytes) else {
            return Err(EventStoreError::CorruptData("event byte count overflow").into());
        };
        if next_bytes > byte_cap {
            break;
        }
        selected_bytes = next_bytes;
        page_end = Some(sequence);
        expected_sequence = expected_sequence
            .checked_add(1)
            .ok_or(EventStoreError::CorruptData("event sequence overflow"))?;
    }
    let page_end = page_end.ok_or(EventStoreError::ReplayEventTooLarge)?;

    let rows: Vec<DurableEventRow> = sqlx::query_as(
        "SELECT event_id, room_id, room_sequence, event_type, entity_id,
                entity_revision, cause_kind, actor_principal_id, occurred_at, payload_json
         FROM durable_events
         WHERE room_id = ? AND room_sequence > ? AND room_sequence <= ?
         ORDER BY room_sequence ASC",
    )
    .bind(room_id.as_str())
    .bind(after_sequence)
    .bind(page_end)
    .fetch_all(&mut *conn)
    .await?;

    let expected_count = usize::try_from(page_end - after_sequence)
        .map_err(|_| EventStoreError::CorruptData("invalid replay page size"))?;
    if rows.len() != expected_count {
        return Err(RunRecoveryError::ReplayReset {
            reason: ReplayReset::SequenceGap,
            latest_sequence: through_sequence,
        });
    }

    let mut events = Vec::with_capacity(rows.len());
    let mut expected_sequence = expected_first;
    for row in rows {
        let event = decode_replayed_event(row)?;
        if event.room_id != *room_id || event.room_sequence != expected_sequence {
            return Err(RunRecoveryError::ReplayReset {
                reason: ReplayReset::SequenceGap,
                latest_sequence: through_sequence,
            });
        }
        expected_sequence = expected_sequence
            .checked_add(1)
            .ok_or(EventStoreError::CorruptData("event sequence overflow"))?;
        events.push(event);
    }
    Ok(events)
}

fn decode_replayed_event(row: DurableEventRow) -> Result<ReplayedRoomEvent, EventStoreError> {
    let (
        event_id,
        room_id,
        room_sequence,
        event_type,
        entity_id,
        entity_revision,
        cause_kind,
        actor_principal_id,
        occurred_at,
        payload_json,
    ) = row;
    if room_sequence < 1 {
        return Err(EventStoreError::CorruptData("invalid room sequence"));
    }
    if !is_valid_contract_identifier(&room_id) {
        return Err(EventStoreError::CorruptData("invalid room id"));
    }
    if !is_valid_contract_identifier(&entity_id) {
        return Err(EventStoreError::CorruptData("invalid entity id"));
    }
    if actor_principal_id
        .as_deref()
        .is_some_and(|actor| !is_valid_contract_identifier(actor))
    {
        return Err(EventStoreError::CorruptData("invalid actor principal id"));
    }
    if entity_revision < 1 {
        return Err(EventStoreError::CorruptData("invalid entity revision"));
    }
    let entity_id = ResourceId::parse(entity_id)
        .map_err(|_| EventStoreError::CorruptData("invalid entity id"))?;
    let entity_revision = Revision::from_i64(entity_revision)
        .map_err(|_| EventStoreError::CorruptData("invalid entity revision"))?;
    let is_declared_event_type = matches!(
        event_type.as_str(),
        "submission.filing" | "contribution.created" | "artifact.published" | "mandate.updated"
    ) || RUNTIME_DURABLE_EVENT_TYPES.contains(&event_type.as_str());
    if !is_declared_event_type {
        return Err(EventStoreError::CorruptData("undeclared event type"));
    }
    if !matches!(cause_kind.as_str(), "submission" | "mutation" | "system") {
        return Err(EventStoreError::CorruptData("invalid event cause kind"));
    }
    validate_utc_timestamp(&occurred_at, "occurred_at")
        .map_err(|_| EventStoreError::CorruptData("event timestamp is not canonical UTC"))?;
    crate::tx::validate_persisted_event_payload(
        &event_type,
        &payload_json,
        &entity_id,
        entity_revision,
    )
    .map_err(EventStoreError::CorruptData)?;
    Ok(ReplayedRoomEvent {
        event_id: EventId::parse(event_id)
            .map_err(|_| EventStoreError::CorruptData("invalid event id"))?,
        room_id: RoomId::parse(room_id)
            .map_err(|_| EventStoreError::CorruptData("invalid room id"))?,
        room_sequence,
        event_type,
        entity_id,
        entity_revision,
        cause_kind,
        actor_principal_id: actor_principal_id
            .map(PrincipalId::parse)
            .transpose()
            .map_err(|_| EventStoreError::CorruptData("invalid actor principal id"))?,
        occurred_at,
        payload_json,
    })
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

async fn reconcile_orphaned_running_tool_calls_tx(
    conn: &mut SqliteConnection,
    room_id: Option<&RoomId>,
    actor_principal_id: Option<&PrincipalId>,
    recovered_at: &str,
) -> Result<Vec<String>, RunRecoveryError> {
    let rows: Vec<ActiveToolCallRow> = match room_id {
        Some(room_id) => {
            let sql = format!(
                "SELECT {ACTIVE_TOOL_CALL_SELECT_COLUMNS}
                 FROM tool_calls
                 WHERE room_id = ? AND status = 'running'
                 ORDER BY requested_at ASC, tool_call_id ASC"
            );
            sqlx::query_as(&sql)
                .bind(room_id.as_str())
                .fetch_all(&mut *conn)
                .await?
        }
        None => {
            let sql = format!(
                "SELECT {ACTIVE_TOOL_CALL_SELECT_COLUMNS}
                 FROM tool_calls
                 WHERE status = 'running'
                 ORDER BY requested_at ASC, tool_call_id ASC"
            );
            sqlx::query_as(&sql).fetch_all(&mut *conn).await?
        }
    };

    let mut orphaned_ids = Vec::with_capacity(rows.len());
    for row in rows {
        let room_id = RoomId::parse(row.room_id.clone())
            .map_err(|_| RunRecoveryError::CorruptData("invalid tool_call room_id"))?;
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

        // Surface uncertain tool invocations explicitly even when the owning run
        // reached another terminal state (e.g. completed with an orphaned tool call).
        let retry_blocked_reason = if !uncertain_tool_call_ids.is_empty()
            && run.has_uncertain_external_effect
        {
            Some(format!(
                "run {} has uncertain external effects and {} uncertain tool invocation(s) requiring reconciliation",
                run.run_id,
                uncertain_tool_call_ids.len()
            ))
        } else if !uncertain_tool_call_ids.is_empty() {
            Some(format!(
                "run {} has {} uncertain tool invocation(s) requiring reconciliation before retry",
                run.run_id,
                uncertain_tool_call_ids.len()
            ))
        } else if run.has_uncertain_external_effect {
            Some(
                BotRunError::UncertainExternalEffectBlocksRetry {
                    run_id: run.run_id.clone(),
                }
                .to_string(),
            )
        } else {
            None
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
