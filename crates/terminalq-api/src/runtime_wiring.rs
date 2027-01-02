//! Live runtime pipeline and lifecycle maintenance wiring for `tq start`
//! (`TQ-104`, `TQ-113`, `TQ-129`).
//!
//! Connects:
//! - Startup restart recovery (`RunRecoveryStore::recover_on_restart` plus
//!   reconciliation of any crashed in-flight `room_bot_runs`),
//! - `TurnScheduler` executing turns through `RunExecutor`, `ContextAssembler`,
//!   `ToolBroker`, `ReadOnlyToolSuite`/`ReadOnlySuiteWorker`,
//!   `SyntheticHarnessAdapter` / opt-in `LocalAnvilAdapter`, and live
//!   `RuntimeCancellationRegistry` harness/worker handle registration with
//!   synchronous cancellation propagation,
//! - Bounded background lifecycle maintenance sweeps (temporary-room expiry
//!   purges, resumable `PurgeWorker`, and `idempotency_records` TTL pruning)
//!   with cooperative yielding, sanitized failure telemetry, and graceful
//!   `watch`-channel shutdown.

#![forbid(unsafe_code)]

use crate::auth::{LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID};
use crate::bot_extensions_store::BotExtensionsStore;
use crate::bot_heartbeat::spawn_bot_heartbeat_supervisor;
use crate::bot_tools_live::{
    LocalDocumentToolContext, execute_live_tool_with_context, extract_slash_thesis_recall_tickers,
    format_prior_thesis_recall_evidence, plan_live_tool_calls, recall_authorized_prior_theses,
};
use crate::config::Mode;
use crate::runtime_routes::{ActiveHarnessEntry, ActiveWorkerEntry, RuntimeCancellationRegistry};
use crate::server::ServerError;
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::json;
use sqlx::SqlitePool;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};
use terminalq_domain::approval::DisclosureAudience;
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotId, BotOutputType, BotVersion, DEFAULT_LOCAL_ENDPOINT_ID,
    HarnessId, ModelSelection, RoomBotGrants, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{
    BotRunId, ExecutionGeneration, MAX_RUN_TIME_BUDGET_MS, TurnBudget, TurnId,
};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::membership::{
    BotCapabilityDisclosure, HistoryBoundary, RoomMember, RoomMemberStatus, RoomMembershipRole,
};
use terminalq_domain::policy::{PolicyMode, PolicyService, PrincipalRole, RoomPolicyContext};
use terminalq_domain::room::{ResourceId, Room, RoomId};
use terminalq_domain::room_policy::RoomStatus;
use terminalq_runtime::context::{ContextAssembler, EmptyMemoryQueryProvider};
use terminalq_runtime::execution::{
    AuthorizedEvidence, CompletionPolicy, CompletionPolicyConfig, ExecutionPlan, OutputValidator,
    RoomCompletionProfile, RunExecutionError, RunExecutionRequest, RunExecutionStores, RunExecutor,
    StoreApprovalVerifier, ValidationPolicy,
};
use terminalq_runtime::harness::{
    BoxFuture, DEFAULT_CONTEXT_WINDOW_TOKENS, DEFAULT_LOCAL_ANVIL_HARNESS_ID,
    DEFAULT_SYNTHETIC_ENDPOINT_ID, DEFAULT_SYNTHETIC_HARNESS_ID, ExecutionRestrictions,
    HarnessAdapter, HarnessCancelHandle, HarnessCapabilities, HarnessExecutionHandle,
    HarnessExecutionRequest, HarnessHealth, HarnessStartError, HarnessVersion, LocalAnvilAdapter,
    LocalAnvilConfig, MAX_CONTEXT_WINDOW_TOKENS, RestrictionVerification, RestrictionViolation,
    SyntheticClock, SyntheticHarnessAdapter, SyntheticHarnessConfig, SyntheticIdGenerator,
    SyntheticScriptedResponse, TerminalOutcomeDetail, default_synthetic_model, outcome_channel,
};
use terminalq_runtime::revocation_bus::RevocationBus;
use terminalq_runtime::scheduler::{
    BotExecutionOutcome, BoxedExecutionFuture, IsolatedRunContext, RunLifecycleHandle,
    ScheduledBotExecutor, SchedulerConfig, SystemSchedulerClock, TurnScheduler,
    build_context_assembly_inputs, build_synthesis_supplemental_evidence,
    outcome_from_run_execution_result,
};
use terminalq_runtime::tools::{
    ApprovalVerifier, CacheStatus, EvidenceEnvelope, EvidenceId, EvidenceSourceKind,
    EvidenceVisibility, ExecutionMode as ToolExecutionMode, INITIAL_READONLY_TOOL_VERSION,
    InMemoryDocumentProvider, ReadOnlySuiteWorker, ReadOnlyToolSuite, SourceReference,
    StaticPortfolioProvider, TOOL_ID_DETERMINISTIC_CALCULATE, TOOL_ID_DOCUMENT_RETRIEVE,
    TOOL_ID_PORTFOLIO_INSPECT, ToolBroker, ToolCallId, ToolEffectClass, ToolManifestRegistry,
    ToolWorkerDispatcher, register_initial_readonly_manifests,
};
use terminalq_store::approvals::ApprovalStore;
use terminalq_store::bot_runs::{
    BotRunStore, BotRunStoreError, CreateRootRunCommand, EventCauseKind,
    ExecutionMode as StoreExecutionMode,
};
use terminalq_store::deletion_journal::{PrivacyJournal, PurgeWorker};
use terminalq_store::dispatch::EventDispatchHandle;
use terminalq_store::room_lifecycle::{
    DEFAULT_EXPIRY_POLICY_REASON, RoomLifecycleError, RoomLifecycleStore,
};
use terminalq_store::run_recovery::{
    RestartRecoveryCommand, RestartRecoveryReport, RunRecoveryStore,
};
use terminalq_store::runtime_audit::RuntimeAuditStore;
use terminalq_store::runtime_bots::{
    ProcessingDestinationKind, ProcessingDestinationRecord, ProcessingPolicyRecord,
    RegisterBotCommand, RuntimeBotStore, RuntimeBotStoreError, StoredBotRoomGrant,
    UpsertBotRoomGrantCommand,
};
use terminalq_store::tool_calls::ToolCallStore;
use terminalq_store::turns::{
    MissingContributionReason, RoomBotRunStatus, SettleTurnCommand, TerminateRunCommand, TurnStore,
    TurnStoreError,
};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

/// Default periodic interval for background lifecycle maintenance sweeps
/// (temporary-room expiry, `PurgeWorker`, and idempotency TTL pruning).
pub const DEFAULT_MAINTENANCE_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Default fallback poll cadence for the background `TurnScheduler` loop.
pub const DEFAULT_SCHEDULER_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Default maximum expired temporary rooms purged per maintenance tick so boot
/// and concurrent API requests never stall.
pub const DEFAULT_MAX_EXPIRED_ROOMS_PER_TICK: usize = 16;

/// Default maximum `PurgeWorker` surfaces processed per maintenance tick
/// (`4` complete 7-surface deletion jobs per tick).
pub const DEFAULT_MAX_PURGE_SURFACES_PER_TICK: usize = 28;

/// Default maximum `PurgeWorker` jobs inspected per maintenance tick.
pub const DEFAULT_MAX_PURGE_JOBS_PER_TICK: usize = 8;

/// Default retention window for `idempotency_records` before background pruning.
pub const DEFAULT_IDEMPOTENCY_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Default maximum `idempotency_records` rows deleted per maintenance tick.
pub const DEFAULT_MAX_IDEMPOTENCY_PRUNES_PER_TICK: usize = 256;

/// Bounded wait allowed for background tasks to exit gracefully on shutdown
/// before falling back to abort.
const SHUTDOWN_JOIN_GRACE: Duration = Duration::from_secs(2);

/// Deterministic evidence identifier used strictly for synthetic room-context grounding.
const ROOM_CONTEXT_EVIDENCE_ID: &str = "ev_room_context";

/// Fixed UTC baseline used for deterministic synthetic adapter/tool timestamps.
const SYNTHETIC_EPOCH_MS: u64 = 1_768_035_600_000;
const SYNTHETIC_EPOCH_RFC3339: &str = "2026-01-10T09:00:00Z";

// Sanitized room-visible failure detail messages (never expose internal SQL,
// table names, file paths, or backend diagnostics in room state/SSE).
const SAFE_ERR_INVALID_PARAMS: &str = "Bot run parameters failed validation.";
const SAFE_ERR_STORAGE_UNAVAILABLE: &str = "Runtime storage is temporarily unavailable.";
const SAFE_ERR_BOT_CONFIG_UNAVAILABLE: &str =
    "Bot runtime configuration or room grant is unavailable.";
const SAFE_ERR_NO_ROOM_GRANT: &str = "Bot does not have an active room grant.";
const SAFE_ERR_EXECUTION_FAILED: &str = "Bot run execution failed.";
const SAFE_ERR_HARNESS_UNAVAILABLE: &str = "Runtime harness is unavailable.";
const SAFE_ERR_LIVE_NOT_CONFIGURED: &str = "Live local runtime adapter is not configured.";

/// Configuration for the supervised lifecycle maintenance background worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleMaintenanceConfig {
    pub sweep_interval: Duration,
    pub max_expired_rooms_per_tick: usize,
    pub max_purge_surfaces_per_tick: usize,
    pub max_purge_jobs_per_tick: usize,
    pub idempotency_ttl: Duration,
    pub max_idempotency_prunes_per_tick: usize,
}

impl Default for LifecycleMaintenanceConfig {
    fn default() -> Self {
        Self {
            sweep_interval: DEFAULT_MAINTENANCE_SWEEP_INTERVAL,
            max_expired_rooms_per_tick: DEFAULT_MAX_EXPIRED_ROOMS_PER_TICK,
            max_purge_surfaces_per_tick: DEFAULT_MAX_PURGE_SURFACES_PER_TICK,
            max_purge_jobs_per_tick: DEFAULT_MAX_PURGE_JOBS_PER_TICK,
            idempotency_ttl: DEFAULT_IDEMPOTENCY_TTL,
            max_idempotency_prunes_per_tick: DEFAULT_MAX_IDEMPOTENCY_PRUNES_PER_TICK,
        }
    }
}

/// Summary of work and sanitized per-phase error telemetry captured during a
/// single bounded lifecycle maintenance tick (`F8`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaintenanceTickReport {
    pub expired_rooms_purged: usize,
    pub expiry_errors: usize,
    pub purge_jobs_completed: usize,
    pub purge_surfaces_executed: usize,
    pub purge_error: Option<String>,
    pub idempotency_records_pruned: usize,
    pub idempotency_error: Option<String>,
}

/// Runs startup restart recovery once after acquiring store ownership and before
/// serving HTTP requests (`TQ-113`):
/// 1. Executes `RunRecoveryStore::recover_on_restart` so pre-existing `bot_runs`,
///    `tool_calls`, and stale `bot_run_leases` transition atomically to
///    `interrupted`/`uncertain` with incremented `execution_generation`.
/// 2. Reconciles any pre-existing `running` or `awaiting_approval` rows in
///    `room_bot_runs` so crashed runs never block per-bot room FIFO slots,
///    propagating unexpected storage/transaction failures fail-closed (`F3`).
pub async fn run_startup_recovery(
    pool: &SqlitePool,
    recovered_at: &str,
) -> Result<RestartRecoveryReport, ServerError> {
    let recovery_store = RunRecoveryStore::new(pool.clone());
    let report = recovery_store
        .recover_on_restart(RestartRecoveryCommand {
            recovered_at: recovered_at.to_owned(),
            room_id: None,
            actor_principal_id: None,
        })
        .await
        .map_err(|error| ServerError::Store {
            message: format!("cannot recover interrupted bot runs on startup: {error}"),
        })?;

    reconcile_interrupted_room_runs(pool, recovered_at).await?;
    Ok(report)
}

async fn reconcile_interrupted_room_runs(
    pool: &SqlitePool,
    recovered_at: &str,
) -> Result<(), ServerError> {
    let active_room_runs: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT room_id, turn_id, run_id, execution_generation \
         FROM room_bot_runs \
         WHERE status IN ('running', 'awaiting_approval') \
         ORDER BY room_id ASC, turn_id ASC, run_id ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| ServerError::Store {
        message: format!("cannot inspect active room bot runs during startup recovery: {error}"),
    })?;

    if active_room_runs.is_empty() {
        return Ok(());
    }

    let turn_store = TurnStore::new(pool.clone());
    let mut touched_turns: BTreeSet<(String, String)> = BTreeSet::new();

    for (raw_room_id, turn_id, run_id, generation) in active_room_runs {
        let room_id = RoomId::parse(&raw_room_id).map_err(|_| ServerError::Store {
            message: "invalid room_id encountered during startup room-run reconciliation"
                .to_owned(),
        })?;
        let expected_generation = u64::try_from(generation).map_err(|_| ServerError::Store {
            message: "invalid execution_generation encountered during startup room-run recovery"
                .to_owned(),
        })?;

        match turn_store
            .terminate_run(TerminateRunCommand {
                room_id,
                run_id,
                expected_execution_generation: Some(expected_generation),
                terminal_status: RoomBotRunStatus::Failed,
                reason: MissingContributionReason::Failed,
                detail: "Run was interrupted by a server restart before completion.".to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
                elapsed_ms: 0,
                now: recovered_at.to_owned(),
            })
            .await
        {
            Ok(_) => {
                touched_turns.insert((raw_room_id, turn_id));
            }
            Err(
                TurnStoreError::IllegalStateTransition { .. }
                | TurnStoreError::StaleExecutionGeneration { .. }
                | TurnStoreError::NotFound,
            ) => {}
            Err(error) => {
                return Err(ServerError::Store {
                    message: format!(
                        "cannot reconcile interrupted room bot run on startup: {error}"
                    ),
                });
            }
        }
    }

    for (raw_room_id, turn_id) in touched_turns {
        let room_id = RoomId::parse(&raw_room_id).map_err(|_| ServerError::Store {
            message: "invalid room_id encountered during startup turn settlement".to_owned(),
        })?;
        match turn_store
            .settle_turn(SettleTurnCommand {
                room_id,
                turn_id,
                now: recovered_at.to_owned(),
            })
            .await
        {
            Ok(_) => {}
            // Expected when a turn still has another queued sibling run or was
            // already settled concurrently.
            Err(TurnStoreError::IllegalStateTransition { .. } | TurnStoreError::NotFound) => {}
            Err(error) => {
                return Err(ServerError::Store {
                    message: format!("cannot settle reconciled room turn on startup: {error}"),
                });
            }
        }
    }

    Ok(())
}

/// Executes one bounded lifecycle maintenance sweep across:
/// - Expired temporary rooms (capped at `config.max_expired_rooms_per_tick`),
/// - Pending deletion jobs via `PurgeWorker` (capped at `config.max_purge_jobs_per_tick`
///   and `config.max_purge_surfaces_per_tick`),
/// - Expired `idempotency_records` (capped at `config.max_idempotency_prunes_per_tick`).
///
/// Phases execute independently and record sanitized per-phase failure telemetry
/// on [`MaintenanceTickReport`] rather than silently discarding errors (`F8`).
#[allow(clippy::too_many_arguments)]
pub async fn run_maintenance_tick(
    pool: &SqlitePool,
    privacy_journal: Option<&PrivacyJournal>,
    policy_mode: PolicyMode,
    cancellation_registry: &RuntimeCancellationRegistry,
    dispatcher: &EventDispatchHandle,
    config: &LifecycleMaintenanceConfig,
    now_dt: DateTime<Utc>,
    shutdown_rx: &watch::Receiver<bool>,
) -> MaintenanceTickReport {
    let mut report = MaintenanceTickReport::default();
    let now_rfc3339 = now_dt.to_rfc3339_opts(SecondsFormat::Secs, true);

    if *shutdown_rx.borrow() {
        return report;
    }

    // 1. Bounded temporary-room expiry sweep.
    let (expired_purged, expiry_errors) = sweep_expired_temporary_rooms_bounded(
        pool,
        cancellation_registry,
        dispatcher,
        config.max_expired_rooms_per_tick,
        now_dt,
        &now_rfc3339,
        shutdown_rx,
    )
    .await;
    report.expired_rooms_purged = expired_purged;
    report.expiry_errors = expiry_errors;

    if *shutdown_rx.borrow() {
        return report;
    }
    tokio::task::yield_now().await;

    // 2. Bounded resumable PurgeWorker sweep across all 7 purge surfaces (`F9`).
    if let Some(journal) = privacy_journal {
        let worker = PurgeWorker::new(pool.clone(), journal.clone(), policy_mode)
            .with_max_surfaces_per_run(config.max_purge_surfaces_per_tick)
            .with_max_jobs_per_run(config.max_purge_jobs_per_tick);
        match worker.run_once(&now_rfc3339).await {
            Ok(purge_report) => {
                let surfaces_executed: usize = purge_report
                    .jobs
                    .iter()
                    .map(|job| job.surfaces_processed_this_run.len())
                    .sum();
                let completed = usize::try_from(purge_report.completed_jobs).unwrap_or(usize::MAX);
                report.purge_jobs_completed = completed;
                report.purge_surfaces_executed = surfaces_executed;
                if purge_report.failed_jobs > 0 {
                    report.purge_error = Some("purge_job_surface_failed".to_owned());
                }
                if completed > 0 || surfaces_executed > 0 {
                    dispatcher.wake();
                }
            }
            Err(_) => {
                report.purge_error = Some("purge_worker_unavailable".to_owned());
            }
        }
    } else if config.max_purge_surfaces_per_tick > 0 && config.max_purge_jobs_per_tick > 0 {
        report.purge_error = Some("privacy_journal_unavailable".to_owned());
    }

    if *shutdown_rx.borrow() {
        return report;
    }
    tokio::task::yield_now().await;

    // 3. Bounded idempotency_records TTL pruning.
    match prune_expired_idempotency_records(
        pool,
        now_dt,
        config.idempotency_ttl,
        config.max_idempotency_prunes_per_tick,
    )
    .await
    {
        Ok(pruned) => report.idempotency_records_pruned = pruned,
        Err(code) => report.idempotency_error = Some(code.to_owned()),
    }

    report
}

async fn sweep_expired_temporary_rooms_bounded(
    pool: &SqlitePool,
    cancellation_registry: &RuntimeCancellationRegistry,
    dispatcher: &EventDispatchHandle,
    max_rooms_per_tick: usize,
    now_dt: DateTime<Utc>,
    now_rfc3339: &str,
    shutdown_rx: &watch::Receiver<bool>,
) -> (usize, usize) {
    if max_rooms_per_tick == 0 {
        return (0, 0);
    }

    // Inspect a bounded candidate window ordered by earliest expiration so one
    // tick never loads or mutates an unbounded table.
    let candidate_limit = i64::try_from(max_rooms_per_tick.saturating_mul(4)).unwrap_or(64);
    let candidates: Vec<(String, String, Option<String>, Option<String>)> = match sqlx::query_as(
        "SELECT rs.room_id, rs.room_status, rs.expires_at, rt.expired_at \
         FROM room_settings rs \
         LEFT JOIN room_tombstones rt ON rt.room_id = rs.room_id \
         WHERE rs.room_kind = 'temporary' \
           AND ( \
               rs.room_status = 'active' \
               OR (rs.room_status = 'expired' AND (rt.room_id IS NULL OR rt.purged_at IS NULL)) \
           ) \
         ORDER BY rs.expires_at ASC, rs.room_id ASC \
         LIMIT ?",
    )
    .bind(candidate_limit)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return (0, 1),
    };

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let mut purged_count = 0usize;
    let mut error_count = 0usize;

    for (raw_room_id, status_str, expires_at, tombstone_expired_at) in candidates {
        if *shutdown_rx.borrow() || purged_count >= max_rooms_per_tick {
            break;
        }
        let deadline_str = match status_str.as_str() {
            "active" => expires_at.as_deref(),
            "expired" => tombstone_expired_at.as_deref().or(expires_at.as_deref()),
            _ => continue,
        };
        let Some(deadline_raw) = deadline_str else {
            continue;
        };
        let Ok(deadline_dt) = DateTime::parse_from_rfc3339(deadline_raw) else {
            error_count = error_count.saturating_add(1);
            continue;
        };
        if deadline_dt.with_timezone(&Utc) > now_dt {
            continue;
        }
        let Ok(room_id) = RoomId::parse(&raw_room_id) else {
            error_count = error_count.saturating_add(1);
            continue;
        };

        match lifecycle
            .expire_temporary_room(&room_id, now_rfc3339, Some(DEFAULT_EXPIRY_POLICY_REASON))
            .await
        {
            Ok(expiry_report) => {
                purged_count = purged_count.saturating_add(1);
                if !expiry_report.cancelled_run_ids.is_empty() {
                    let run_set: HashSet<String> =
                        expiry_report.cancelled_run_ids.into_iter().collect();
                    let empty_tc = HashSet::new();
                    let _ = cancellation_registry.signal_ids(
                        &run_set,
                        &empty_tc,
                        "temporary_room_expired",
                    );
                }
                dispatcher.wake();
            }
            // Concurrent promotion/archive/renewal/already-purged race is benign.
            Err(RoomLifecycleError::Conflict { .. } | RoomLifecycleError::NotFound) => {}
            Err(_) => {
                error_count = error_count.saturating_add(1);
            }
        }

        // Cooperatively yield between rooms so concurrent API requests keep
        // low tail latency even during large expiry waves.
        tokio::task::yield_now().await;
    }

    (purged_count, error_count)
}

async fn prune_expired_idempotency_records(
    pool: &SqlitePool,
    now_dt: DateTime<Utc>,
    ttl: Duration,
    max_prunes_per_tick: usize,
) -> Result<usize, &'static str> {
    if max_prunes_per_tick == 0 {
        return Ok(0);
    }

    let chrono_ttl =
        chrono::Duration::from_std(ttl).unwrap_or_else(|_| chrono::Duration::seconds(24 * 60 * 60));
    let cutoff = now_dt - chrono_ttl;
    let scan_limit = i64::try_from(max_prunes_per_tick.saturating_mul(2)).unwrap_or(512);

    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT rowid, created_at FROM idempotency_records ORDER BY created_at ASC LIMIT ?",
    )
    .bind(scan_limit)
    .fetch_all(pool)
    .await
    .map_err(|_| "idempotency_query_failed")?;

    let mut expired_rowids = Vec::new();
    for (rowid, created_at) in rows {
        if expired_rowids.len() >= max_prunes_per_tick {
            break;
        }
        let Ok(parsed) = DateTime::parse_from_rfc3339(&created_at) else {
            continue;
        };
        if parsed.with_timezone(&Utc) <= cutoff {
            expired_rowids.push(rowid);
        }
    }

    if expired_rowids.is_empty() {
        return Ok(0);
    }

    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| "idempotency_tx_begin_failed")?;
    let mut deleted = 0usize;
    for rowid in expired_rowids {
        let res = sqlx::query("DELETE FROM idempotency_records WHERE rowid = ?")
            .bind(rowid)
            .execute(&mut *tx)
            .await
            .map_err(|_| "idempotency_delete_failed")?;
        deleted = deleted.saturating_add(usize::try_from(res.rows_affected()).unwrap_or(0));
    }
    tx.commit()
        .await
        .map_err(|_| "idempotency_tx_commit_failed")?;
    Ok(deleted)
}

// ============================================================================
// LinkedCancelHarnessAdapter: Synchronous cancel propagation into live harness
// ============================================================================

/// Shared map linking active scheduled `BotRunId`s to their scheduler-owned
/// parent [`HarnessCancelHandle`] so `start()` synchronously attaches the real
/// adapter cancel handle (`F4`).
type RunCancelLinkMap = Arc<Mutex<HashMap<BotRunId, HarnessCancelHandle>>>;

struct LinkedCancelHarnessAdapter {
    inner: Arc<dyn HarnessAdapter>,
    run_cancels: RunCancelLinkMap,
    normalize_local_anvil_payload: bool,
}

impl LinkedCancelHarnessAdapter {
    fn new(
        inner: Arc<dyn HarnessAdapter>,
        run_cancels: RunCancelLinkMap,
        normalize_local_anvil_payload: bool,
    ) -> Self {
        Self {
            inner,
            run_cancels,
            normalize_local_anvil_payload,
        }
    }
}

/// Normalizes `LocalAnvilAdapter`'s strict OpenAI JSON schema (`observations`,
/// `interpretations`, `citations` as `array<string> | null`) while preserving
/// the compact shape parsed natively by `OutputValidator::parse_structured_draft`.
/// Converts `null` arrays to empty arrays and strips blank string entries so
/// mixed object/string shapes never trigger spurious `MalformedOutput` errors.
fn normalize_local_anvil_contribution_payload(payload: &mut serde_json::Value) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    for field in ["observations", "interpretations", "citations"] {
        if let Some(val) = obj.get_mut(field) {
            if val.is_null() {
                *val = serde_json::Value::Array(Vec::new());
            } else if let serde_json::Value::Array(items) = val {
                items.retain(|item| match item.as_str() {
                    Some(text) => !text.trim().is_empty(),
                    None => true,
                });
            }
        }
    }
}

impl HarnessAdapter for LinkedCancelHarnessAdapter {
    fn id(&self) -> &HarnessId {
        self.inner.id()
    }

    fn version(&self) -> &HarnessVersion {
        self.inner.version()
    }

    fn capabilities(&self) -> HarnessCapabilities {
        self.inner.capabilities()
    }

    fn verify_restrictions(
        &self,
        restrictions: &ExecutionRestrictions,
    ) -> Result<RestrictionVerification, RestrictionViolation> {
        self.inner.verify_restrictions(restrictions)
    }

    fn health(&self) -> BoxFuture<'_, HarnessHealth> {
        self.inner.health()
    }

    fn start(
        &self,
        request: HarnessExecutionRequest,
    ) -> BoxFuture<'_, Result<HarnessExecutionHandle, HarnessStartError>> {
        let run_id = request.run_id.clone();
        let run_cancels = Arc::clone(&self.run_cancels);
        let normalize = self.normalize_local_anvil_payload;
        let start_fut = self.inner.start(request);
        Box::pin(async move {
            let mut handle = start_fut.await?;
            let parent = run_cancels
                .lock()
                .ok()
                .and_then(|guard| guard.get(&run_id).cloned());
            if let Some(parent_cancel) = parent {
                parent_cancel.link_child(handle.cancel.clone());
            }
            if normalize {
                let (out_tx, out_rx) = outcome_channel(
                    handle.run_id.clone(),
                    handle.execution_generation,
                    handle.versions.clone(),
                );
                let inner_outcome = handle.outcome;
                tokio::spawn(async move {
                    let mut terminal = inner_outcome.wait().await;
                    if let TerminalOutcomeDetail::Completed {
                        output_type: BotOutputType::Contribution,
                        ref mut payload,
                    } = terminal.detail
                    {
                        normalize_local_anvil_contribution_payload(payload);
                    }
                    let _ = out_tx.send(terminal);
                });
                handle.outcome = out_rx;
            }
            Ok(handle)
        })
    }
}

struct RunCancelLinkGuard {
    run_cancels: RunCancelLinkMap,
    run_id: BotRunId,
}

impl Drop for RunCancelLinkGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.run_cancels.lock() {
            guard.remove(&self.run_id);
        }
    }
}

// ============================================================================
// ServerRuntimeExecutor: Real TurnScheduler -> RunExecutor + ToolBroker bridge
// ============================================================================

/// Production [`ScheduledBotExecutor`] wired into `server.rs` (`TQ-104`).
///
/// Executes each scheduled `BotRun` through the real PRD-03 runtime stack:
/// `ContextAssembler`, `ToolManifestRegistry` (with the read-only tool suite
/// registered), `ToolBroker` + `ReadOnlySuiteWorker` + `StoreApprovalVerifier`,
/// `SyntheticHarnessAdapter` (synthetic mode) or opt-in `LocalAnvilAdapter`
/// (live mode), `OutputValidator`, `CompletionPolicy`, `RunExecutor`, and live
/// `RuntimeCancellationRegistry` registration/unregistration with synchronous
/// harness cancellation propagation.
pub struct ServerRuntimeExecutor {
    pool: SqlitePool,
    mode: Mode,
    revocation_bus: Arc<RevocationBus>,
    cancellation_registry: RuntimeCancellationRegistry,
    run_cancels: RunCancelLinkMap,
    run_executor: Option<Arc<RunExecutor>>,
    harness_id: HarnessId,
    default_model: ModelSelection,
    local_endpoint_id: String,
    local_anvil_endpoint_url: Option<String>,
    bot_extensions: Option<BotExtensionsStore>,
    unavailable_reason: Option<&'static str>,
}

impl fmt::Debug for ServerRuntimeExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerRuntimeExecutor")
            .field("mode", &self.mode)
            .field("harness_id", &self.harness_id)
            .field("default_model", &self.default_model)
            .field("executor_ready", &self.run_executor.is_some())
            .finish()
    }
}

impl ServerRuntimeExecutor {
    /// Builds the wired runtime executor for `Mode::Synthetic` or `Mode::Live`.
    ///
    /// In `Mode::Synthetic`, wires deterministic `SyntheticHarnessAdapter` with
    /// the read-only tool suite (`document_retrieve`, `portfolio_inspect`,
    /// `deterministic_calculate`) and zero network sockets.
    ///
    /// In `Mode::Live`, wires `LocalAnvilAdapter` strictly when a loopback
    /// endpoint URL is explicitly supplied; otherwise fails closed with zero
    /// synthetic fallback.
    pub fn build(
        pool: SqlitePool,
        mode: Mode,
        revocation_bus: Arc<RevocationBus>,
        cancellation_registry: RuntimeCancellationRegistry,
        local_anvil_endpoint_url: Option<String>,
    ) -> Self {
        Self::build_with_model(
            pool,
            mode,
            revocation_bus,
            cancellation_registry,
            local_anvil_endpoint_url,
            None,
        )
    }

    /// Builds the mode-appropriate runtime executor with an optional explicit
    /// live model identifier from `home/live/config.toml`.
    pub fn build_with_model(
        pool: SqlitePool,
        mode: Mode,
        revocation_bus: Arc<RevocationBus>,
        cancellation_registry: RuntimeCancellationRegistry,
        local_anvil_endpoint_url: Option<String>,
        local_anvil_model_id: Option<String>,
    ) -> Self {
        Self::build_with_model_and_extensions(
            pool,
            mode,
            revocation_bus,
            cancellation_registry,
            local_anvil_endpoint_url,
            local_anvil_model_id,
            None,
        )
    }

    /// Builds the mode-appropriate runtime executor with optional live model
    /// and [`BotExtensionsStore`] for RPG attributes, skills, live web/finance
    /// tools, and MCP bridge execution.
    pub fn build_with_model_and_extensions(
        pool: SqlitePool,
        mode: Mode,
        revocation_bus: Arc<RevocationBus>,
        cancellation_registry: RuntimeCancellationRegistry,
        local_anvil_endpoint_url: Option<String>,
        local_anvil_model_id: Option<String>,
        bot_extensions: Option<BotExtensionsStore>,
    ) -> Self {
        let operator = Principal::new(
            PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).expect("valid local owner principal"),
            PrincipalKind::Human,
            LOCAL_OWNER_DISPLAY_NAME,
        )
        .expect("valid local owner");

        let mut manifest_registry = ToolManifestRegistry::new();
        let _ = register_initial_readonly_manifests(
            &mut manifest_registry,
            &operator,
            SYNTHETIC_EPOCH_RFC3339,
        );
        let shared_registry = Arc::new(RwLock::new(manifest_registry));

        let doc_provider = Arc::new(InMemoryDocumentProvider::new(
            Vec::new(),
            CacheStatus::CacheHit,
            EvidenceVisibility::Room,
        ));
        let portfolio_provider = Arc::new(StaticPortfolioProvider::demo(
            "pf_synthetic_default",
            SYNTHETIC_EPOCH_RFC3339,
        ));
        let readonly_suite = Arc::new(ReadOnlyToolSuite::with_initial_tools(
            doc_provider,
            portfolio_provider,
        ));
        let readonly_worker = Arc::new(ReadOnlySuiteWorker::new(
            readonly_suite,
            Arc::clone(&shared_registry),
        ));
        let approval_verifier: Arc<dyn ApprovalVerifier> = Arc::new(StoreApprovalVerifier::new(
            ApprovalStore::new(pool.clone()),
            tokio::runtime::Handle::current(),
        ));
        let tool_broker = Arc::new(ToolBroker::new(
            Arc::clone(&shared_registry),
            approval_verifier,
            readonly_worker as Arc<dyn ToolWorkerDispatcher>,
        ));

        let stores = RunExecutionStores::new(
            BotRunStore::new(pool.clone()),
            ToolCallStore::new(pool.clone()),
            ApprovalStore::new(pool.clone()),
            RuntimeAuditStore::new(pool.clone()),
        );

        let context_assembler = match mode {
            Mode::Synthetic => Arc::new(ContextAssembler::synthetic(Arc::clone(&revocation_bus))),
            Mode::Live => Arc::new(ContextAssembler::new(
                PolicyService::new(PolicyMode::Live),
                Arc::clone(&revocation_bus),
                Arc::new(EmptyMemoryQueryProvider),
            )),
        };

        let run_cancels: RunCancelLinkMap = Arc::new(Mutex::new(HashMap::new()));

        match mode {
            Mode::Synthetic => {
                let default_payload = json!({
                    "summary": "Grounded synthetic review complete based on room context.",
                    "observations": [
                        {
                            "text": "Reviewed the active room message history up to the turn input cutoff.",
                            "evidence_ids": [ROOM_CONTEXT_EVIDENCE_ID]
                        }
                    ],
                    "interpretations": [
                        {
                            "text": "Response prepared within room policy and bounded execution limits.",
                            "supporting_evidence_ids": [ROOM_CONTEXT_EVIDENCE_ID],
                            "based_on_observations": [0]
                        }
                    ],
                    "citations": [ROOM_CONTEXT_EVIDENCE_ID]
                });
                let default_response = SyntheticScriptedResponse::completed(default_payload)
                    .expect("valid default synthetic scripted response");
                let clock =
                    SyntheticClock::stepped(SYNTHETIC_EPOCH_MS, 50).expect("valid synthetic clock");
                let config = SyntheticHarnessConfig::new(clock, SyntheticIdGenerator::default())
                    .with_default_response(default_response);
                let inner_harness: Arc<dyn HarnessAdapter> = Arc::new(
                    SyntheticHarnessAdapter::new(config).expect("valid synthetic harness adapter"),
                );
                let harness: Arc<dyn HarnessAdapter> = Arc::new(LinkedCancelHarnessAdapter::new(
                    inner_harness,
                    Arc::clone(&run_cancels),
                    false,
                ));
                let executor = RunExecutor::new(
                    context_assembler,
                    shared_registry,
                    tool_broker,
                    harness,
                    OutputValidator::default(),
                    CompletionPolicy::new(CompletionPolicyConfig::default()),
                    stores,
                );
                Self {
                    pool,
                    mode,
                    revocation_bus,
                    cancellation_registry,
                    run_cancels,
                    run_executor: Some(Arc::new(executor)),
                    harness_id: HarnessId::parse(DEFAULT_SYNTHETIC_HARNESS_ID)
                        .expect("valid synthetic harness id"),
                    default_model: default_synthetic_model(),
                    local_endpoint_id: DEFAULT_SYNTHETIC_ENDPOINT_ID.to_owned(),
                    local_anvil_endpoint_url: None,
                    bot_extensions: None,
                    unavailable_reason: None,
                }
            }
            Mode::Live => {
                let harness_id = HarnessId::parse(DEFAULT_LOCAL_ANVIL_HARNESS_ID)
                    .expect("valid local anvil harness id");
                let configured_model_id = local_anvil_model_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("local-configured");
                let default_model =
                    ModelSelection::new(DEFAULT_LOCAL_ENDPOINT_ID, configured_model_id)
                        .unwrap_or_else(|_| {
                            ModelSelection::new(DEFAULT_LOCAL_ENDPOINT_ID, "local-configured")
                                .expect("valid default live model selection")
                        });
                if let Some((endpoint_url, header)) = local_anvil_endpoint_url.and_then(|url| {
                    crate::router_access::authorization(&url)
                        .ok()
                        .map(|header| (url, header))
                }) {
                    let mut config = LocalAnvilConfig::loopback(endpoint_url.clone());
                    config.local_router_auth_header = header;
                    config.max_context_tokens = Some(MAX_CONTEXT_WINDOW_TOKENS);
                    match LocalAnvilAdapter::new(config) {
                        Ok(adapter) => {
                            let inner_harness: Arc<dyn HarnessAdapter> = Arc::new(adapter);
                            let harness: Arc<dyn HarnessAdapter> =
                                Arc::new(LinkedCancelHarnessAdapter::new(
                                    inner_harness,
                                    Arc::clone(&run_cancels),
                                    true,
                                ));
                            // Live mode never fabricates synthetic `document_retrieve`/`CacheHit`
                            // tool evidence for plain room-context turns (`F5`), while still
                            // enforcing safety, non-fabrication of `ev_*` citations, and full
                            // strict grounding whenever brokered tool evidence is present.
                            let live_validator = OutputValidator::new(ValidationPolicy {
                                require_observation_interpretation_separation: false,
                                allow_conversational_without_tool_evidence: true,
                                ..ValidationPolicy::default()
                            });
                            let executor = RunExecutor::new(
                                context_assembler,
                                shared_registry,
                                tool_broker,
                                harness,
                                live_validator,
                                CompletionPolicy::new(CompletionPolicyConfig::default()),
                                stores,
                            );
                            Self {
                                pool,
                                mode,
                                revocation_bus,
                                cancellation_registry,
                                run_cancels,
                                run_executor: Some(Arc::new(executor)),
                                harness_id,
                                default_model,
                                local_endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
                                local_anvil_endpoint_url: Some(endpoint_url),
                                bot_extensions,
                                unavailable_reason: None,
                            }
                        }
                        Err(_) => Self {
                            pool,
                            mode,
                            revocation_bus,
                            cancellation_registry,
                            run_cancels,
                            run_executor: None,
                            harness_id,
                            default_model,
                            local_endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
                            local_anvil_endpoint_url: None,
                            bot_extensions,
                            unavailable_reason: Some(SAFE_ERR_LIVE_NOT_CONFIGURED),
                        },
                    }
                } else {
                    Self {
                        pool,
                        mode,
                        revocation_bus,
                        cancellation_registry,
                        run_cancels,
                        run_executor: None,
                        harness_id,
                        default_model,
                        local_endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
                        local_anvil_endpoint_url: None,
                        bot_extensions,
                        unavailable_reason: Some(SAFE_ERR_LIVE_NOT_CONFIGURED),
                    }
                }
            }
        }
    }

    async fn execute_inner(
        &self,
        ctx: IsolatedRunContext,
        lifecycle: RunLifecycleHandle,
    ) -> BotExecutionOutcome {
        let Ok(run_id) = BotRunId::parse(&ctx.run_id) else {
            return BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: SAFE_ERR_INVALID_PARAMS.to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
            };
        };
        let Ok(turn_id) = TurnId::parse(&ctx.turn_id) else {
            return BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: SAFE_ERR_INVALID_PARAMS.to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
            };
        };
        let Ok(execution_generation) = ExecutionGeneration::new(ctx.execution_generation) else {
            return BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: SAFE_ERR_INVALID_PARAMS.to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
            };
        };

        let existing_bot_id = match self.lookup_registered_bot_id(&ctx.bot_principal_id).await {
            Ok(found) => found,
            Err(_) => {
                return BotExecutionOutcome::Failed {
                    reason: MissingContributionReason::Failed,
                    detail: SAFE_ERR_STORAGE_UNAVAILABLE.to_owned(),
                    tool_calls_used: 0,
                    tokens_used: 0,
                };
            }
        };
        let resolved_bot_id = existing_bot_id
            .clone()
            .unwrap_or_else(|| fallback_bot_id_for_principal(&ctx.bot_principal_id));
        let worker_id = format!("wrk_{}", ctx.run_id);

        // Register live harness and worker cancellation handles so external
        // `/runs/{run_id}/cancel` and scheduler wall timeouts synchronously
        // cancel the active adapter handle (`F4`).
        self.cancellation_registry
            .register_harness(ActiveHarnessEntry {
                run_id: run_id.clone(),
                root_run_id: run_id.clone(),
                turn_id: turn_id.clone(),
                room_id: ctx.room_id.clone(),
                bot_id: resolved_bot_id.clone(),
                handle: lifecycle.cancel_handle().clone(),
            });
        self.cancellation_registry
            .register_worker(ActiveWorkerEntry {
                worker_id: worker_id.clone(),
                tool_call_id: None,
                run_id: run_id.clone(),
                root_run_id: run_id.clone(),
                turn_id: turn_id.clone(),
                room_id: ctx.room_id.clone(),
                bot_id: resolved_bot_id.clone(),
                token: lifecycle.worker_cancel_token(),
            });
        let _cancel_reg_guard = CancellationRegistrationGuard {
            registry: self.cancellation_registry.clone(),
            run_id: run_id.clone(),
            worker_id,
        };

        if let Ok(mut guard) = self.run_cancels.lock() {
            guard.insert(run_id.clone(), lifecycle.cancel_handle().clone());
        }
        let _link_guard = RunCancelLinkGuard {
            run_cancels: Arc::clone(&self.run_cancels),
            run_id: run_id.clone(),
        };

        if lifecycle.is_cancelled() {
            return BotExecutionOutcome::Cancelled {
                detail: lifecycle
                    .cancel_handle()
                    .reason()
                    .unwrap_or_else(|| "cancelled_before_start".to_owned()),
            };
        }

        let Some(run_executor) = self.run_executor.as_ref() else {
            return BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Unavailable,
                detail: self
                    .unavailable_reason
                    .unwrap_or(SAFE_ERR_HARNESS_UNAVAILABLE)
                    .to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
            };
        };

        let prepared = match self
            .prepare_run_execution_request(
                &ctx,
                &run_id,
                &turn_id,
                execution_generation,
                existing_bot_id,
                &lifecycle,
            )
            .await
        {
            Ok(req) => req,
            Err(outcome) => return *outcome,
        };

        let exec_result = run_executor.execute_run(prepared).await;

        match exec_result {
            Ok(result) => {
                let mut outcome =
                    outcome_from_run_execution_result(&result, ctx.is_coordinator_synthesis);
                if let BotExecutionOutcome::Publish(ref mut draft) = outcome {
                    draft.title = if ctx.is_coordinator_synthesis {
                        format!("{} Synthesis", ctx.bot_display_name)
                    } else {
                        format!("{} Dispatch", ctx.bot_display_name)
                    };
                }
                outcome
            }
            Err(RunExecutionError::StaleExecutionGeneration { .. }) => {
                BotExecutionOutcome::Cancelled {
                    detail: "Run was superseded before completion.".to_owned(),
                }
            }
            Err(_) => BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: SAFE_ERR_EXECUTION_FAILED.to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
            },
        }
    }

    async fn lookup_registered_bot_id(
        &self,
        bot_principal_id: &PrincipalId,
    ) -> Result<Option<BotId>, sqlx::Error> {
        let existing: Option<String> =
            sqlx::query_scalar("SELECT bot_id FROM bots WHERE principal_id = ?")
                .bind(bot_principal_id.as_str())
                .fetch_optional(&self.pool)
                .await?;
        Ok(existing.and_then(|raw| BotId::parse(raw).ok()))
    }

    async fn prepare_run_execution_request(
        &self,
        ctx: &IsolatedRunContext,
        run_id: &BotRunId,
        turn_id: &TurnId,
        execution_generation: ExecutionGeneration,
        existing_bot_id: Option<BotId>,
        lifecycle: &RunLifecycleHandle,
    ) -> Result<RunExecutionRequest, Box<BotExecutionOutcome>> {
        let now_dt = DateTime::parse_from_rfc3339(&ctx.started_at)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| DateTime::<Utc>::from(SystemTime::now()));
        let now_str = now_dt.to_rfc3339_opts(SecondsFormat::Secs, true);
        let lease_expires_at = (now_dt
            + chrono::Duration::seconds(
                i64::try_from(ctx.run_timeout_seconds.max(60)).unwrap_or(60),
            ))
        .to_rfc3339_opts(SecondsFormat::Secs, true);

        let policy_revision =
            Revision::new(ctx.policy_revision.max(1)).expect("policy_revision >= 1");

        // Load room owner and initiator display names fail-closed (never mask
        // storage failures as fallback identities).
        let room_owner_id: String =
            sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
                .bind(ctx.room_id.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| safe_storage_failure())?
                .ok_or_else(safe_storage_failure)?;
        let owner_pid =
            PrincipalId::parse(&room_owner_id).map_err(|_| safe_validation_failure())?;

        let initiator_name: String =
            sqlx::query_scalar("SELECT display_name FROM principals WHERE id = ?")
                .bind(ctx.initiator_principal_id.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| safe_storage_failure())?
                .unwrap_or_else(|| "Room Member".to_owned());
        let owner_name: String =
            sqlx::query_scalar("SELECT display_name FROM principals WHERE id = ?")
                .bind(owner_pid.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| safe_storage_failure())?
                .unwrap_or_else(|| LOCAL_OWNER_DISPLAY_NAME.to_owned());

        let initiating_user = Principal::new(
            ctx.initiator_principal_id.clone(),
            PrincipalKind::Human,
            &initiator_name,
        )
        .map_err(|_| safe_validation_failure())?;
        let owner_principal = Principal::new(owner_pid.clone(), PrincipalKind::Human, &owner_name)
            .map_err(|_| safe_validation_failure())?;
        let acting_bot_principal = Principal::new(
            ctx.bot_principal_id.clone(),
            PrincipalKind::Bot,
            &ctx.bot_display_name,
        )
        .map_err(|_| safe_validation_failure())?;

        let (
            bot_definition,
            bot_version_for_store,
            room_bot_grants,
            destination_record,
            effective_context_tokens,
        ) = self
            .resolve_bot_and_room_grants(
                ctx,
                &owner_principal,
                &acting_bot_principal,
                existing_bot_id,
                policy_revision,
                &now_str,
            )
            .await?;

        let budget_time_ms = ctx
            .run_timeout_seconds
            .saturating_mul(1_000)
            .clamp(1_000, MAX_RUN_TIME_BUDGET_MS);
        let budget = TurnBudget::new(budget_time_ms, effective_context_tokens, 8, 2)
            .map_err(|_| safe_validation_failure())?;

        let store_mode = match self.mode {
            Mode::Synthetic => StoreExecutionMode::Synthetic,
            Mode::Live => StoreExecutionMode::Live,
        };

        // Ensure durable `bot_runs` row exists for RunExecutor lease & generation fencing.
        let bot_run_store = BotRunStore::new(self.pool.clone());
        match bot_run_store
            .create_root_run(CreateRootRunCommand {
                run_id: run_id.clone(),
                turn_id: turn_id.clone(),
                room_id: ctx.room_id.clone(),
                bot_id: bot_definition.bot_id().clone(),
                bot_version: Some(bot_version_for_store),
                initiating_principal_id: ctx.initiator_principal_id.clone(),
                execution_mode: store_mode,
                selected_harness_id: Some(bot_definition.harness().clone()),
                selected_model_id: Some(bot_definition.model_selection().model_id().to_owned()),
                destination: destination_record,
                policy_revision,
                budget,
                cause_kind: EventCauseKind::System,
                occurred_at: now_str.clone(),
            })
            .await
        {
            Ok(_) => {}
            Err(BotRunStoreError::Conflict { .. }) => {
                // Already created for this run_id; proceed cleanly.
            }
            Err(BotRunStoreError::Forbidden { .. }) => {
                return Err(Box::new(BotExecutionOutcome::Failed {
                    reason: MissingContributionReason::ApprovalDenied,
                    detail: SAFE_ERR_NO_ROOM_GRANT.to_owned(),
                    tool_calls_used: 0,
                    tokens_used: 0,
                }));
            }
            Err(_) => return Err(safe_storage_failure()),
        }

        let room = Room::new(
            ctx.room_id.clone(),
            &owner_principal,
            vec![
                owner_pid.clone(),
                ctx.initiator_principal_id.clone(),
                ctx.bot_principal_id.clone(),
            ],
        )
        .map_err(|_| safe_validation_failure())?;
        let room_context = RoomPolicyContext::new(room, policy_revision)
            .with_allowed_bot(bot_definition.bot_id().clone());

        let initiator_role = if ctx.initiator_principal_id == owner_pid {
            PrincipalRole::Owner
        } else {
            PrincipalRole::Member
        };
        let initiator_membership_role = if ctx.initiator_principal_id == owner_pid {
            RoomMembershipRole::Owner
        } else {
            RoomMembershipRole::Member
        };
        let initiating_member = RoomMember::new(
            &initiating_user,
            sanitize_handle(initiating_user.display_name(), "member"),
            initiator_membership_role,
            RoomMemberStatus::Active,
            HistoryBoundary::explicit_range(0, None, "room history").expect("valid boundary"),
            None,
        )
        .map_err(|_| safe_validation_failure())?;

        let bot_disclosure = BotCapabilityDisclosure::new(
            owner_principal.display_name(),
            format!("local:{}", self.local_endpoint_id),
            vec!["read_room_context".to_owned()],
            vec!["read_room_context".to_owned()],
            false,
            false,
        )
        .expect("valid bot disclosure");
        let bot_member = RoomMember::new(
            &acting_bot_principal,
            sanitize_handle(&ctx.bot_display_name, "bot"),
            RoomMembershipRole::Member,
            RoomMemberStatus::Active,
            HistoryBoundary::explicit_range(0, None, "room history").expect("valid boundary"),
            Some(bot_disclosure),
        )
        .map_err(|_| safe_validation_failure())?;

        let tool_exec_mode = match self.mode {
            Mode::Synthetic => ToolExecutionMode::Synthetic,
            Mode::Live => ToolExecutionMode::Live,
        };
        let (messages, artifacts) = build_context_assembly_inputs(ctx);
        // Never fabricate `document_retrieve` / `CacheHit` tool receipts in
        // `Mode::Live` (`F5`); synthetic room-context evidence fixtures stay
        // strictly confined to `Mode::Synthetic`.
        let pre_authorized_evidence = match self.mode {
            Mode::Synthetic => {
                vec![build_synthetic_room_context_evidence(ctx, run_id, &now_str)]
            }
            Mode::Live => Vec::new(),
        };

        // In Mode::Live, plan & execute up to 3 equipped live tools / web / MCP calls
        // strictly gated by:
        // 1. Both the bot's declared capabilities and the room grant allowing `ReadRoomContext`
        //    (never send room message text to the tool planner when room context is restricted);
        // 2. The bot's loadout and SSRF-hardened egress policy;
        // 3. Skipping the extra planner LLM round-trip when the bot only has local
        //    `deterministic_calculate` and the prompt has no calculation cue.
        let can_read_room_context = room_bot_grants
            .allowed_capabilities()
            .contains(&BotCapability::ReadRoomContext)
            && bot_definition
                .declared_capabilities()
                .contains(&BotCapability::ReadRoomContext);
        let mut supplemental_evidence = build_synthesis_supplemental_evidence(ctx);
        if matches!(self.mode, Mode::Live) && can_read_room_context && !lifecycle.is_cancelled() {
            let trigger_body = messages
                .iter()
                .rev()
                .find(|m| m.is_triggering_message)
                .or_else(|| messages.last())
                .map(|m| m.body.as_str())
                .unwrap_or("");
            let recall_tickers = extract_slash_thesis_recall_tickers(trigger_body);
            if !recall_tickers.is_empty() {
                let caller_pid = initiating_user.id().as_str();
                let recalled_theses = recall_authorized_prior_theses(
                    &self.pool,
                    ctx.room_id.as_str(),
                    caller_pid,
                    &recall_tickers,
                    &now_str,
                )
                .await;
                if let Some(evidence) = format_prior_thesis_recall_evidence(
                    &recalled_theses,
                    ctx.input_cutoff_seq,
                    ctx.room_id.clone(),
                    owner_pid.clone(),
                ) {
                    supplemental_evidence.push(evidence);
                }
            }
        }
        if matches!(self.mode, Mode::Live) && can_read_room_context && !ctx.is_coordinator_synthesis
        {
            if let (Some(ext), Some(endpoint_url)) = (
                self.bot_extensions.as_ref(),
                self.local_anvil_endpoint_url.as_deref(),
            ) {
                if let Ok(resolved) = ext
                    .resolve_bot_loadout(bot_definition.bot_id().as_str())
                    .await
                {
                    let trigger_body = messages
                        .iter()
                        .rev()
                        .find(|m| m.is_triggering_message)
                        .or_else(|| messages.last())
                        .map(|m| m.body.as_str())
                        .unwrap_or("");
                    let has_live_web_tool = resolved.effective_egress_policy.internet_enabled
                        && resolved.effective_tool_ids.iter().any(|t| {
                            matches!(
                                t.as_str(),
                                "web_search"
                                    | "web_fetch"
                                    | "market_quotes"
                                    | "market_history"
                                    | "fred_macro"
                                    | "sec_edgar"
                                    | "sec_financials"
                                    | "sec_insiders"
                                    | "sec_filing_section"
                                    | "quant_metrics"
                                    | "compare_tickers"
                            )
                        });
                    let has_mcp_tools = !resolved.effective_mcps.is_empty();
                    let has_calc_tool = resolved
                        .effective_tool_ids
                        .iter()
                        .any(|t| t == "deterministic_calculate");
                    let document_retrieve_equipped = resolved
                        .effective_tool_ids
                        .iter()
                        .any(|t| t == "document_retrieve");
                    let (local_doc_ctx, has_local_doc_tool) = if document_retrieve_equipped {
                        let caller_pid = initiating_user.id().as_str().to_owned();
                        let allow_owner_private = if caller_pid == owner_pid.as_str() {
                            crate::documents_api::room_is_strictly_owner_private(
                                &self.pool,
                                ctx.room_id.as_str(),
                                owner_pid.as_str(),
                            )
                            .await
                            .unwrap_or(false)
                        } else {
                            false
                        };
                        let history_visible_from_seq = if caller_pid == owner_pid.as_str() {
                            1
                        } else {
                            sqlx::query_scalar::<_, i64>(
                                "SELECT history_visible_from_seq FROM room_member_details
                                 WHERE room_id = ?1 AND principal_id = ?2 LIMIT 1",
                            )
                            .bind(ctx.room_id.as_str())
                            .bind(&caller_pid)
                            .fetch_optional(&self.pool)
                            .await
                            .ok()
                            .flatten()
                            .and_then(|v| u64::try_from(v).ok())
                            .unwrap_or(u64::MAX)
                            .max(1)
                        };
                        let has_docs = sqlx::query_scalar::<_, i64>(
                            "SELECT COUNT(*) FROM documents
                             WHERE room_id = ?1
                               AND (
                                   (scope = 'room_shared' AND room_seq >= ?4)
                                   OR (?3 = 1 AND scope = 'owner_private' AND owner_principal_id = ?2)
                               )
                             LIMIT 1",
                        )
                        .bind(ctx.room_id.as_str())
                        .bind(&caller_pid)
                        .bind(i64::from(allow_owner_private))
                        .bind(i64::try_from(history_visible_from_seq).unwrap_or(i64::MAX))
                        .fetch_one(&self.pool)
                        .await
                        .unwrap_or(0)
                            > 0;
                        let ctx_opt = has_docs.then(|| LocalDocumentToolContext {
                            pool: self.pool.clone(),
                            room_id: ctx.room_id.as_str().to_owned(),
                            caller_principal_id: caller_pid,
                            allow_owner_private,
                            history_visible_from_seq,
                        });
                        (ctx_opt, has_docs)
                    } else {
                        (None, false)
                    };
                    let should_plan_tools = has_live_web_tool
                        || has_mcp_tools
                        || has_local_doc_tool
                        || (has_calc_tool && prompt_has_calculation_cue(trigger_body));
                    if should_plan_tools
                        && !trigger_body.trim().is_empty()
                        && !lifecycle.is_cancelled()
                    {
                        let mcp_configs: Vec<_> = resolved
                            .effective_mcps
                            .iter()
                            .map(|m| m.to_bridge_config())
                            .collect();
                        let planned = plan_live_tool_calls(
                            endpoint_url,
                            bot_definition.model_selection().model_id(),
                            &ctx.bot_display_name,
                            bot_definition.role(),
                            resolved.loadout.attributes.tool_initiative,
                            trigger_body,
                            &resolved.effective_tool_ids,
                            &resolved.effective_egress_policy,
                            &mcp_configs,
                        )
                        .await;
                        for (idx, call) in planned.iter().enumerate() {
                            if lifecycle.is_cancelled() {
                                break;
                            }
                            let outcome = execute_live_tool_with_context(
                                call,
                                &resolved.effective_tool_ids,
                                &resolved.effective_egress_policy,
                                &mcp_configs,
                                local_doc_ctx.as_ref(),
                            )
                            .await;
                            supplemental_evidence.push(outcome.to_supplemental_evidence(
                                idx,
                                ctx.input_cutoff_seq,
                                ctx.room_id.clone(),
                                owner_pid.clone(),
                            ));
                        }
                    }
                }
            }
        }
        let contribution_id = ResourceId::parse(format!("cnt_{}", run_id.as_str()))
            .unwrap_or_else(|_| ResourceId::parse("cnt_run_output").expect("valid resource id"));

        let execution_plan = ExecutionPlan::new(
            format!("plan_{}", run_id.as_str()),
            RoomCompletionProfile::General,
            tool_exec_mode,
        );

        let requested_destination = Some(
            bot_definition
                .processing_policy()
                .default_destination()
                .clone(),
        );

        Ok(RunExecutionRequest {
            run_id: run_id.clone(),
            turn_id: turn_id.clone(),
            root_run_id: run_id.clone(),
            execution_generation,
            lease_owner: format!("server_scheduler_{}", std::process::id()),
            lease_acquired_at: now_str.clone(),
            lease_expires_at,
            completed_at: now_str,
            room_id: ctx.room_id.clone(),
            room_status: RoomStatus::Active,
            input_cutoff_seq: ctx.input_cutoff_seq,
            policy_revision,
            enqueued_revocation_epoch: self.revocation_bus.epoch(),
            initiating_user,
            initiating_session_id: format!("sess_turn_{}", ctx.turn_id),
            initiating_role: initiator_role,
            initiating_member,
            acting_bot_principal,
            bot_member,
            bot_definition,
            room_bot_grants,
            room_context,
            room_capture_policy: None,
            requested_destination,
            disclosure_authorization: None,
            disclosure_data_scope: None,
            target_audience: DisclosureAudience::Room(ctx.room_id.clone()),
            restrictions: ExecutionRestrictions::unprivileged_default(),
            expected_output_type: BotOutputType::Contribution,
            budget,
            byte_budget_override: None,
            allow_partial_truncation: true,
            max_memory_items: 8,
            delegation: None,
            messages,
            artifacts,
            preloaded_tool_evidence: Vec::new(),
            supplemental_evidence,
            planned_tools: Vec::new(),
            pre_observed_sources: Default::default(),
            pre_authorized_evidence,
            known_contributions: Vec::new(),
            required_conflicts: Vec::new(),
            required_dissent_contribution_ids: BTreeSet::new(),
            execution_plan,
            synthesis_completed: ctx.is_coordinator_synthesis,
            contribution_id,
            worker_cancel_token: Some(lifecycle.worker_cancel_token()),
        })
    }

    /// Resolves durable bot registration and room grants without overriding
    /// persisted restrictions (`F2`):
    /// - Propagates SQLite lookup errors fail-closed.
    /// - Preserves persisted `BotDefinitionSpec` capabilities, tools, output
    ///   types, and processing policy verbatim.
    /// - Preserves any persisted `StoredBotRoomGrant` verbatim (never replacing
    ///   it with permissive defaults).
    /// - Only auto-provisions an initial synthetic bot/grant in `Mode::Synthetic`
    ///   when no persisted bot or grant exists yet; in `Mode::Live`, missing
    ///   registrations or grants fail closed immediately.
    async fn resolve_bot_and_room_grants(
        &self,
        ctx: &IsolatedRunContext,
        owner: &Principal,
        bot_principal: &Principal,
        existing_bot_id: Option<BotId>,
        policy_revision: Revision,
        now_str: &str,
    ) -> Result<
        (
            BotDefinition,
            BotVersion,
            RoomBotGrants,
            ProcessingDestinationRecord,
            u64,
        ),
        Box<BotExecutionOutcome>,
    > {
        let bot_store = RuntimeBotStore::new(self.pool.clone());

        let bot_id = match existing_bot_id {
            Some(found) => found,
            None => {
                if matches!(self.mode, Mode::Live) {
                    return Err(Box::new(BotExecutionOutcome::Failed {
                        reason: MissingContributionReason::ApprovalDenied,
                        detail: SAFE_ERR_NO_ROOM_GRANT.to_owned(),
                        tool_calls_used: 0,
                        tokens_used: 0,
                    }));
                }
                let synthetic_bot_id = fallback_bot_id_for_principal(&ctx.bot_principal_id);
                let proc_policy_rec = synthetic_default_processing_policy(&self.local_endpoint_id);
                match bot_store
                    .register_bot(RegisterBotCommand {
                        bot_id: synthetic_bot_id.clone(),
                        principal_id: Some(bot_principal.id().clone()),
                        operator_principal_id: owner.id().clone(),
                        display_name: ctx.bot_display_name.clone(),
                        role: "Room Specialist Bot".to_owned(),
                        instructions:
                            "Provide concise, grounded responses based on authorized room context."
                                .to_owned(),
                        instructions_summary: "Grounded room specialist".to_owned(),
                        harness_id: self.harness_id.clone(),
                        model_selection: self.default_model.clone(),
                        declared_capabilities: default_readonly_capabilities(),
                        required_tools: default_readonly_tools(),
                        supported_output_types: BTreeSet::from([
                            BotOutputType::Contribution,
                            BotOutputType::EvidenceSummary,
                            BotOutputType::CalculationReport,
                        ]),
                        processing_policy: proc_policy_rec,
                        occurred_at: now_str.to_owned(),
                    })
                    .await
                {
                    Ok(_) | Err(RuntimeBotStoreError::Conflict { .. }) => synthetic_bot_id,
                    Err(_) => return Err(safe_bot_config_failure()),
                }
            }
        };

        let detail = bot_store
            .get_bot_detail(&bot_id, Some(&ctx.room_id))
            .await
            .map_err(|err| map_bot_store_failure(&err))?;
        let current_ver = detail
            .versions
            .iter()
            .find(|v| v.version == detail.bot.current_version)
            .or_else(|| detail.versions.last())
            .ok_or_else(safe_bot_config_failure)?;

        let raw_instructions: String = sqlx::query_scalar(
            "SELECT instructions FROM bot_versions WHERE bot_id = ? AND version = ?",
        )
        .bind(bot_id.as_str())
        .bind(i64::from(current_ver.version))
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| safe_storage_failure())?
        .ok_or_else(safe_bot_config_failure)?;

        let (instructions, effective_context_tokens) = if matches!(self.mode, Mode::Live) {
            if let Some(ref ext) = self.bot_extensions {
                match ext.resolve_bot_loadout(bot_id.as_str()).await {
                    Ok(resolved) => {
                        let assembled = resolved.assemble_prompt_layers(
                            &current_ver.display_name,
                            &current_ver.role,
                            &raw_instructions,
                            BotOutputType::Contribution,
                            ctx.is_coordinator_synthesis,
                        );
                        (
                            assembled.rendered_system_prompt,
                            assembled.budget.effective_context_tokens,
                        )
                    }
                    Err(_) => (raw_instructions, DEFAULT_CONTEXT_WINDOW_TOKENS),
                }
            } else {
                (raw_instructions, DEFAULT_CONTEXT_WINDOW_TOKENS)
            }
        } else {
            (raw_instructions, 16_000)
        };

        let definition = current_ver
            .to_domain_definition(owner, instructions)
            .map_err(|_| safe_bot_config_failure())?;
        let version = definition.version();
        let supported_output_types = current_ver
            .parsed_output_types()
            .map_err(|_| safe_bot_config_failure())?;

        // Load persisted room grant fail-closed: NEVER treat SQLite errors as
        // missing grants, and NEVER overwrite an existing restricted grant!
        let existing_grant = bot_store
            .get_room_grant(&ctx.room_id, &bot_id)
            .await
            .map_err(|err| map_bot_store_failure(&err))?;

        let stored_grant = match existing_grant {
            Some(grant) => grant,
            None => {
                if matches!(self.mode, Mode::Live) {
                    return Err(Box::new(BotExecutionOutcome::Failed {
                        reason: MissingContributionReason::ApprovalDenied,
                        detail: SAFE_ERR_NO_ROOM_GRANT.to_owned(),
                        tool_calls_used: 0,
                        tokens_used: 0,
                    }));
                }
                let synthetic_policy = synthetic_default_processing_policy(&self.local_endpoint_id);
                bot_store
                    .upsert_room_grant(UpsertBotRoomGrantCommand {
                        room_id: ctx.room_id.clone(),
                        bot_id: bot_id.clone(),
                        granted_by_principal_id: owner.id().clone(),
                        policy_revision,
                        expected_policy_revision: None,
                        allowed_capabilities: definition.declared_capabilities().clone(),
                        allowed_tool_ids: definition.required_tools().clone(),
                        room_processing_policy: synthetic_policy,
                        personal_resource_access_granted: false,
                        private_publish_permission_granted: false,
                        updated_at: now_str.to_owned(),
                    })
                    .await
                    .map_err(|err| map_bot_store_failure(&err))?
            }
        };

        let room_bot_grants = build_domain_room_bot_grants(
            &ctx.room_id,
            policy_revision,
            &stored_grant,
            supported_output_types,
        )?;
        let destination_record = stored_grant
            .effective_processing_policy
            .default_destination
            .clone();

        Ok((
            definition,
            version,
            room_bot_grants,
            destination_record,
            effective_context_tokens,
        ))
    }
}

impl ScheduledBotExecutor for ServerRuntimeExecutor {
    fn execute(
        &self,
        ctx: IsolatedRunContext,
        lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        let pool = self.pool.clone();
        let mode = self.mode;
        let revocation_bus = Arc::clone(&self.revocation_bus);
        let cancellation_registry = self.cancellation_registry.clone();
        let run_cancels = Arc::clone(&self.run_cancels);
        let run_executor = self.run_executor.clone();
        let harness_id = self.harness_id.clone();
        let default_model = self.default_model.clone();
        let local_endpoint_id = self.local_endpoint_id.clone();
        let local_anvil_endpoint_url = self.local_anvil_endpoint_url.clone();
        let bot_extensions = self.bot_extensions.clone();
        let unavailable_reason = self.unavailable_reason;

        Box::pin(async move {
            let runner = ServerRuntimeExecutor {
                pool,
                mode,
                revocation_bus,
                cancellation_registry,
                run_cancels,
                run_executor,
                harness_id,
                default_model,
                local_endpoint_id,
                local_anvil_endpoint_url,
                bot_extensions,
                unavailable_reason,
            };
            runner.execute_inner(ctx, lifecycle).await
        })
    }
}

struct CancellationRegistrationGuard {
    registry: RuntimeCancellationRegistry,
    run_id: BotRunId,
    worker_id: String,
}

impl Drop for CancellationRegistrationGuard {
    fn drop(&mut self) {
        self.registry.unregister_harness(&self.run_id);
        self.registry.unregister_worker(&self.worker_id);
    }
}

fn safe_storage_failure() -> Box<BotExecutionOutcome> {
    Box::new(BotExecutionOutcome::Failed {
        reason: MissingContributionReason::Failed,
        detail: SAFE_ERR_STORAGE_UNAVAILABLE.to_owned(),
        tool_calls_used: 0,
        tokens_used: 0,
    })
}

fn safe_bot_config_failure() -> Box<BotExecutionOutcome> {
    Box::new(BotExecutionOutcome::Failed {
        reason: MissingContributionReason::Failed,
        detail: SAFE_ERR_BOT_CONFIG_UNAVAILABLE.to_owned(),
        tool_calls_used: 0,
        tokens_used: 0,
    })
}

fn safe_validation_failure() -> Box<BotExecutionOutcome> {
    Box::new(BotExecutionOutcome::Failed {
        reason: MissingContributionReason::Failed,
        detail: SAFE_ERR_INVALID_PARAMS.to_owned(),
        tool_calls_used: 0,
        tokens_used: 0,
    })
}

fn map_bot_store_failure(err: &RuntimeBotStoreError) -> Box<BotExecutionOutcome> {
    match err {
        RuntimeBotStoreError::Storage(_) => safe_storage_failure(),
        RuntimeBotStoreError::Forbidden { .. } => Box::new(BotExecutionOutcome::Failed {
            reason: MissingContributionReason::ApprovalDenied,
            detail: SAFE_ERR_NO_ROOM_GRANT.to_owned(),
            tool_calls_used: 0,
            tokens_used: 0,
        }),
        _ => safe_bot_config_failure(),
    }
}

fn synthetic_default_processing_policy(local_endpoint_id: &str) -> ProcessingPolicyRecord {
    let local_dest = ProcessingDestinationRecord {
        kind: ProcessingDestinationKind::Local,
        endpoint_id: Some(local_endpoint_id.to_owned()),
        destination_id: None,
        provider_id: None,
    };
    let mut proc_policy_rec = ProcessingPolicyRecord::local_default();
    proc_policy_rec.default_destination = local_dest;
    proc_policy_rec.allowed_local_endpoints = vec![
        DEFAULT_SYNTHETIC_ENDPOINT_ID.to_owned(),
        DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
    ];
    proc_policy_rec
}

fn build_domain_room_bot_grants(
    room_id: &RoomId,
    policy_revision: Revision,
    grant: &StoredBotRoomGrant,
    supported_output_types: BTreeSet<BotOutputType>,
) -> Result<RoomBotGrants, Box<BotExecutionOutcome>> {
    let mut allowed_capabilities = BTreeSet::new();
    for raw_cap in &grant.granted_capabilities {
        let cap = parse_capability_str(raw_cap).ok_or_else(safe_bot_config_failure)?;
        allowed_capabilities.insert(cap);
    }
    let mut allowed_tools = BTreeSet::new();
    for raw_tool in &grant.allowed_tool_ids {
        let tool = ToolId::parse(raw_tool).map_err(|_| safe_bot_config_failure())?;
        allowed_tools.insert(tool);
    }
    let processing_policy = grant
        .effective_processing_policy
        .to_domain()
        .map_err(|_| safe_bot_config_failure())?;
    let grant_rev =
        Revision::new(grant.policy_revision.max(policy_revision.get())).unwrap_or(policy_revision);

    Ok(RoomBotGrants::new(
        room_id.clone(),
        grant_rev,
        allowed_capabilities,
        allowed_tools,
        supported_output_types,
        processing_policy,
    ))
}

fn parse_capability_str(value: &str) -> Option<BotCapability> {
    match value {
        "read_room_context" => Some(BotCapability::ReadRoomContext),
        "read_memory" => Some(BotCapability::ReadMemory),
        "read_documents" => Some(BotCapability::ReadDocuments),
        "inspect_portfolio" => Some(BotCapability::InspectPortfolio),
        "deterministic_calculation" => Some(BotCapability::DeterministicCalculation),
        "delegate_handoff" => Some(BotCapability::DelegateHandoff),
        "publish_contribution" => Some(BotCapability::PublishContribution),
        _ => None,
    }
}

fn default_readonly_capabilities() -> BTreeSet<BotCapability> {
    BTreeSet::from([
        BotCapability::ReadRoomContext,
        BotCapability::ReadDocuments,
        BotCapability::InspectPortfolio,
        BotCapability::DeterministicCalculation,
        BotCapability::PublishContribution,
    ])
}

fn default_readonly_tools() -> BTreeSet<ToolId> {
    BTreeSet::from([
        ToolId::parse(TOOL_ID_DOCUMENT_RETRIEVE).expect("valid document_retrieve tool id"),
        ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).expect("valid portfolio_inspect tool id"),
        ToolId::parse(TOOL_ID_DETERMINISTIC_CALCULATE)
            .expect("valid deterministic_calculate tool id"),
    ])
}

fn fallback_bot_id_for_principal(principal_id: &PrincipalId) -> BotId {
    let raw = principal_id.as_str();
    let candidate = if let Some(stripped) = raw.strip_prefix("prn_") {
        format!("bot_{stripped}")
    } else if raw.starts_with("bot_") {
        raw.to_owned()
    } else {
        format!("bot_{raw}")
    };
    BotId::parse(&candidate).unwrap_or_else(|_| BotId::parse("bot_room_default").expect("valid id"))
}

fn sanitize_handle(display_name: &str, fallback: &str) -> String {
    let mut handle = String::new();
    for ch in display_name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' || lower == '-' {
            handle.push(lower);
        }
    }
    if handle.is_empty() || !handle.as_bytes()[0].is_ascii_alphabetic() {
        fallback.to_owned()
    } else {
        handle.truncate(32);
        handle
    }
}

/// Constructs a synthetic room-context evidence envelope strictly for
/// `Mode::Synthetic` runs (`F5`). Never invoked in `Mode::Live`.
fn build_synthetic_room_context_evidence(
    ctx: &IsolatedRunContext,
    run_id: &BotRunId,
    now_str: &str,
) -> AuthorizedEvidence {
    let evidence_id =
        EvidenceId::parse(ROOM_CONTEXT_EVIDENCE_ID).expect("valid room context evidence id");
    let call_id = ToolCallId::parse(format!("tc_{}", run_id.as_str()))
        .unwrap_or_else(|_| ToolCallId::parse("tc_room_context").expect("valid tool call id"));
    let locator = format!(
        "synthetic://room/{}/cutoff/{}",
        ctx.room_id.as_str(),
        ctx.input_cutoff_seq
    );
    let source_ref = SourceReference::new(
        locator,
        "Synthetic Room Context",
        EvidenceSourceKind::Document,
        Some(evidence_id.clone()),
    )
    .expect("valid synthetic room context source ref");
    let envelope = EvidenceEnvelope {
        call_id,
        evidence_id,
        run_id: run_id.clone(),
        tool_id: ToolId::parse(TOOL_ID_DOCUMENT_RETRIEVE).expect("valid tool id"),
        tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION)
            .expect("valid tool version"),
        effect_class: ToolEffectClass::ReadOnly,
        source_refs: vec![source_ref],
        observation_time: now_str.to_owned(),
        retrieved_at: now_str.to_owned(),
        execution_mode: ToolExecutionMode::Synthetic,
        cache_status: CacheStatus::CacheHit,
        warnings: Vec::new(),
        visibility: EvidenceVisibility::Room,
        confidence: None,
        revoked: false,
        redacted_reason: None,
        calculation_lineage: None,
        output: json!({
            "room_id": ctx.room_id.as_str(),
            "input_cutoff_seq": ctx.input_cutoff_seq,
            "message_count": ctx.bounded_room_context.messages.len(),
        }),
    };
    AuthorizedEvidence {
        envelope,
        authorized_for_audience: true,
        origin_room_id: Some(ctx.room_id.clone()),
        owner_principal_id: None,
    }
}

// ============================================================================
// BackgroundRuntimeSupervisor: Graceful shutdown for Scheduler + Lifecycle Workers
// ============================================================================

/// Supervises the background `TurnScheduler` worker and lifecycle maintenance
/// worker (temporary-room expiry sweep, `PurgeWorker`, and idempotency TTL
/// pruning) with coordinated `watch`-channel graceful shutdown.
pub struct BackgroundRuntimeSupervisor {
    shutdown_tx: watch::Sender<bool>,
    scheduler: TurnScheduler,
    scheduler_wakeup: Arc<Notify>,
    maintenance_wakeup: Arc<Notify>,
    last_maintenance_report: Arc<Mutex<Option<MaintenanceTickReport>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    shutdown_completed: AtomicBool,
}

impl fmt::Debug for BackgroundRuntimeSupervisor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let task_count = self.tasks.lock().map(|guard| guard.len()).unwrap_or(0);
        f.debug_struct("BackgroundRuntimeSupervisor")
            .field("active_tasks", &task_count)
            .field("shutdown_signalled", &*self.shutdown_tx.borrow())
            .field(
                "shutdown_completed",
                &self.shutdown_completed.load(Ordering::Acquire),
            )
            .finish()
    }
}

impl BackgroundRuntimeSupervisor {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        pool: SqlitePool,
        mode: Mode,
        policy_mode: PolicyMode,
        revocation_bus: Arc<RevocationBus>,
        cancellation_registry: RuntimeCancellationRegistry,
        dispatcher: EventDispatchHandle,
        privacy_journal: Option<PrivacyJournal>,
        custom_executor: Option<Arc<dyn ScheduledBotExecutor>>,
        scheduler_config: SchedulerConfig,
        maintenance_config: LifecycleMaintenanceConfig,
        auto_scheduler_enabled: bool,
        local_anvil_endpoint_url: Option<String>,
    ) -> Self {
        Self::start_with_model(
            pool,
            mode,
            policy_mode,
            revocation_bus,
            cancellation_registry,
            dispatcher,
            privacy_journal,
            custom_executor,
            scheduler_config,
            maintenance_config,
            auto_scheduler_enabled,
            local_anvil_endpoint_url,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_model(
        pool: SqlitePool,
        mode: Mode,
        policy_mode: PolicyMode,
        revocation_bus: Arc<RevocationBus>,
        cancellation_registry: RuntimeCancellationRegistry,
        dispatcher: EventDispatchHandle,
        privacy_journal: Option<PrivacyJournal>,
        custom_executor: Option<Arc<dyn ScheduledBotExecutor>>,
        scheduler_config: SchedulerConfig,
        maintenance_config: LifecycleMaintenanceConfig,
        auto_scheduler_enabled: bool,
        local_anvil_endpoint_url: Option<String>,
        local_anvil_model_id: Option<String>,
    ) -> Self {
        Self::start_with_model_and_extensions(
            pool,
            mode,
            policy_mode,
            revocation_bus,
            cancellation_registry,
            dispatcher,
            privacy_journal,
            custom_executor,
            scheduler_config,
            maintenance_config,
            auto_scheduler_enabled,
            local_anvil_endpoint_url,
            local_anvil_model_id,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_model_and_extensions(
        pool: SqlitePool,
        mode: Mode,
        policy_mode: PolicyMode,
        revocation_bus: Arc<RevocationBus>,
        cancellation_registry: RuntimeCancellationRegistry,
        dispatcher: EventDispatchHandle,
        privacy_journal: Option<PrivacyJournal>,
        custom_executor: Option<Arc<dyn ScheduledBotExecutor>>,
        scheduler_config: SchedulerConfig,
        maintenance_config: LifecycleMaintenanceConfig,
        auto_scheduler_enabled: bool,
        local_anvil_endpoint_url: Option<String>,
        local_anvil_model_id: Option<String>,
        bot_extensions: Option<BotExtensionsStore>,
    ) -> Self {
        let heartbeat_endpoint = local_anvil_endpoint_url.clone();
        let heartbeat_extensions = bot_extensions.clone();
        let executor: Arc<dyn ScheduledBotExecutor> = custom_executor.unwrap_or_else(|| {
            Arc::new(ServerRuntimeExecutor::build_with_model_and_extensions(
                pool.clone(),
                mode,
                Arc::clone(&revocation_bus),
                cancellation_registry.clone(),
                local_anvil_endpoint_url,
                local_anvil_model_id,
                bot_extensions,
            ))
        });

        let scheduler = TurnScheduler::new(TurnStore::new(pool.clone()), revocation_bus, executor)
            .with_clock(Arc::new(SystemSchedulerClock))
            .with_config(scheduler_config);

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let scheduler_wakeup = scheduler.wakeup_handle();
        let maintenance_wakeup = Arc::new(Notify::new());
        let last_maintenance_report = Arc::new(Mutex::new(None));
        let mut tasks = Vec::new();

        if auto_scheduler_enabled {
            let loop_scheduler = scheduler.clone();
            let loop_wakeup = Arc::clone(&scheduler_wakeup);
            let loop_dispatcher = dispatcher.clone();
            let loop_shutdown = shutdown_rx.clone();
            tasks.push(tokio::spawn(run_scheduler_loop(
                loop_scheduler,
                loop_wakeup,
                loop_dispatcher,
                loop_shutdown,
                DEFAULT_SCHEDULER_POLL_INTERVAL,
            )));
            if matches!(mode, Mode::Live) {
                if let Some(ext) = heartbeat_extensions {
                    tasks.push(spawn_bot_heartbeat_supervisor(
                        pool.clone(),
                        ext,
                        dispatcher.clone(),
                        heartbeat_endpoint,
                        shutdown_rx.clone(),
                    ));
                }
            }
        }

        let maint_wakeup = Arc::clone(&maintenance_wakeup);
        let maint_shutdown = shutdown_rx;
        let maint_report_slot = Arc::clone(&last_maintenance_report);
        tasks.push(tokio::spawn(run_maintenance_loop(
            pool,
            privacy_journal,
            policy_mode,
            cancellation_registry,
            dispatcher,
            maintenance_config,
            maint_wakeup,
            maint_shutdown,
            maint_report_slot,
        )));

        Self {
            shutdown_tx,
            scheduler,
            scheduler_wakeup,
            maintenance_wakeup,
            last_maintenance_report,
            tasks: Mutex::new(tasks),
            shutdown_completed: AtomicBool::new(false),
        }
    }

    /// Returns the live [`TurnScheduler`] wired into this server instance.
    pub fn scheduler(&self) -> &TurnScheduler {
        &self.scheduler
    }

    /// Returns a cheap wake handle for mutation routes (`create_message`,
    /// `create_handoff`, cancel handlers) to wake the scheduler immediately.
    pub fn scheduler_wakeup(&self) -> Arc<Notify> {
        Arc::clone(&self.scheduler_wakeup)
    }

    /// Wakes the background `TurnScheduler` worker immediately.
    pub fn wake_scheduler(&self) {
        self.scheduler_wakeup.notify_one();
    }

    /// Wakes the background lifecycle maintenance worker immediately so expiry,
    /// purge, and idempotency sweeps execute without waiting for the next tick.
    pub fn trigger_maintenance_sweep(&self) {
        self.maintenance_wakeup.notify_one();
    }

    /// Returns the most recent bounded maintenance tick report, if any tick has completed.
    pub fn last_maintenance_report(&self) -> Option<MaintenanceTickReport> {
        self.last_maintenance_report
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Returns `true` if graceful shutdown has been initiated.
    pub fn is_shutdown_signalled(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    /// Returns `true` once all supervised background tasks have stopped cleanly.
    pub fn is_stopped(&self) -> bool {
        if self.shutdown_completed.load(Ordering::Acquire) {
            return true;
        }
        self.tasks
            .lock()
            .map(|guard| guard.iter().all(JoinHandle::is_finished))
            .unwrap_or(true)
    }

    /// Signals graceful shutdown to all background workers, cancels any
    /// in-flight scheduled runs synchronously, and awaits task completion cleanly.
    pub async fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.scheduler.cancel_all_active("server_shutdown");
        self.scheduler_wakeup.notify_waiters();
        self.maintenance_wakeup.notify_waiters();

        let handles = self
            .tasks
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();

        for mut handle in handles {
            if tokio::time::timeout(SHUTDOWN_JOIN_GRACE, &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                let _ = handle.await;
            }
        }
        self.shutdown_completed.store(true, Ordering::Release);
    }
}

impl Drop for BackgroundRuntimeSupervisor {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.scheduler.cancel_all_active("server_dropped");
        self.scheduler_wakeup.notify_waiters();
        self.maintenance_wakeup.notify_waiters();
        if let Ok(mut guard) = self.tasks.lock() {
            for handle in guard.drain(..) {
                handle.abort();
            }
        }
        self.shutdown_completed.store(true, Ordering::Release);
    }
}

async fn wait_for_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    if *shutdown_rx.borrow() {
        return;
    }
    while shutdown_rx.changed().await.is_ok() {
        if *shutdown_rx.borrow() {
            return;
        }
    }
}

async fn run_scheduler_loop(
    scheduler: TurnScheduler,
    wakeup: Arc<Notify>,
    dispatcher: EventDispatchHandle,
    mut shutdown_rx: watch::Receiver<bool>,
    poll_interval: Duration,
) {
    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let drain_outcome = tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut shutdown_rx) => {
                scheduler.cancel_all_active("server_shutdown");
                break;
            }
            outcome = scheduler.drive_all() => outcome,
        };

        if let Ok(report) = drain_outcome {
            if !report.executed_run_ids.is_empty() || !report.settled_turn_ids.is_empty() {
                dispatcher.wake();
            }
        }

        tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut shutdown_rx) => break,
            _ = wakeup.notified() => {}
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_maintenance_loop(
    pool: SqlitePool,
    privacy_journal: Option<PrivacyJournal>,
    policy_mode: PolicyMode,
    cancellation_registry: RuntimeCancellationRegistry,
    dispatcher: EventDispatchHandle,
    config: LifecycleMaintenanceConfig,
    wakeup: Arc<Notify>,
    mut shutdown_rx: watch::Receiver<bool>,
    last_report: Arc<Mutex<Option<MaintenanceTickReport>>>,
) {
    let sweep_interval = if config.sweep_interval.is_zero() {
        Duration::from_millis(50)
    } else {
        config.sweep_interval
    };

    loop {
        tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut shutdown_rx) => break,
            _ = wakeup.notified() => {}
            _ = tokio::time::sleep(sweep_interval) => {}
        }

        if *shutdown_rx.borrow() {
            break;
        }

        let now_dt = DateTime::<Utc>::from(SystemTime::now());
        let report = run_maintenance_tick(
            &pool,
            privacy_journal.as_ref(),
            policy_mode,
            &cancellation_registry,
            &dispatcher,
            &config,
            now_dt,
            &shutdown_rx,
        )
        .await;
        if let Ok(mut guard) = last_report.lock() {
            *guard = Some(report);
        }
    }
}

fn prompt_has_calculation_cue(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    let has_digit = lower.chars().any(|c| c.is_ascii_digit());
    if !has_digit {
        return false;
    }
    if lower.contains('+')
        || lower.contains('*')
        || lower.contains('/')
        || lower.contains('^')
        || lower.contains('%')
        || lower.contains('=')
    {
        return true;
    }
    const CALC_KEYWORDS: &[&str] = &[
        "calculate",
        "compute",
        "cagr",
        "bps",
        "basis point",
        "ratio",
        "percent",
        "margin",
        "compound",
        "return on",
        "spread",
        "divide",
        "multiply",
    ];
    CALC_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

#[cfg(test)]
mod normalize_payload_tests {
    use super::*;

    #[test]
    fn normalize_local_anvil_contribution_preserves_compact_shape_and_strips_blanks() {
        let mut payload = json!({
            "summary": "Pinterest trades on the NYSE as PINS.",
            "observations": ["Asked about Pinterest ticker.", "  "],
            "interpretations": ["NYSE: PINS", ""],
            "citations": null
        });
        normalize_local_anvil_contribution_payload(&mut payload);

        let validator = OutputValidator::new(ValidationPolicy {
            require_observation_interpretation_separation: false,
            allow_conversational_without_tool_evidence: true,
            ..ValidationPolicy::default()
        });
        let ctx = terminalq_runtime::execution::GroundingContext::new(
            RoomId::parse("room_live_norm").expect("valid room id"),
            BotRunId::parse("run_live_norm_1").expect("valid run id"),
            BotId::parse("bot_general_assistant").expect("valid bot id"),
            BotVersion::new(1).expect("valid version"),
            ExecutionGeneration::new(1).expect("valid generation"),
            DisclosureAudience::Room(RoomId::parse("room_live_norm").expect("valid room id")),
        );
        let validated = validator
            .validate_value(BotOutputType::Contribution, &payload, &ctx, None)
            .expect("normalized compact payload must pass OutputValidator without MalformedOutput");
        assert_eq!(validated.summary, "Pinterest trades on the NYSE as PINS.");
        assert!(validated.observations.is_empty());
        assert_eq!(validated.interpretations.len(), 2);
    }
}
