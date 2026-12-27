//! Live runtime pipeline and lifecycle maintenance wiring for `tq start`
//! (`TQ-104`, `TQ-113`, `TQ-129`).
//!
//! Connects:
//! - Startup restart recovery (`RunRecoveryStore::recover_on_restart` plus
//!   reconciliation of any crashed in-flight `room_bot_runs`),
//! - `TurnScheduler` executing turns through `RunExecutor`, `ContextAssembler`,
//!   `ToolBroker`, `ReadOnlyToolSuite`/`ReadOnlySuiteWorker`,
//!   `SyntheticHarnessAdapter` / opt-in `LocalAnvilAdapter`, and live
//!   `RuntimeCancellationRegistry` harness/worker handle registration,
//! - Bounded background lifecycle maintenance sweeps (temporary-room expiry
//!   purges, resumable `PurgeWorker`, and `idempotency_records` TTL pruning)
//!   with cooperative yielding and graceful `watch`-channel shutdown.

#![forbid(unsafe_code)]

use crate::auth::{LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID};
use crate::config::Mode;
use crate::runtime_routes::{ActiveHarnessEntry, ActiveWorkerEntry, RuntimeCancellationRegistry};
use crate::server::ServerError;
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::json;
use sqlx::SqlitePool;
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};
use terminalq_domain::approval::DisclosureAudience;
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionSpec, BotId, BotOutputType, BotVersion,
    DEFAULT_LOCAL_ENDPOINT_ID, HarnessId, ModelSelection, ProcessingDestination, ProcessingPolicy,
    RoomBotGrants, ToolId, ToolVersion,
};
use terminalq_domain::bot_run::{
    BotRunId, CancellationScope, ExecutionGeneration, MAX_RUN_TIME_BUDGET_MS, TurnBudget, TurnId,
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
    StoreApprovalVerifier,
};
use terminalq_runtime::harness::{
    DEFAULT_LOCAL_ANVIL_HARNESS_ID, DEFAULT_SYNTHETIC_ENDPOINT_ID, DEFAULT_SYNTHETIC_HARNESS_ID,
    ExecutionRestrictions, HarnessAdapter, LocalAnvilAdapter, LocalAnvilConfig, SyntheticClock,
    SyntheticHarnessAdapter, SyntheticHarnessConfig, SyntheticIdGenerator,
    SyntheticScriptedResponse, default_synthetic_model,
};
use terminalq_runtime::revocation_bus::RevocationBus;
use terminalq_runtime::scheduler::{
    BotExecutionOutcome, BoxedExecutionFuture, IsolatedRunContext, RunLifecycleHandle,
    ScheduledBotExecutor, SchedulerConfig, SystemSchedulerClock, TurnScheduler,
    build_context_assembly_inputs, outcome_from_run_execution_result,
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
    BotRunStore, BotRunStoreError, CancelScopeCommand, CreateRootRunCommand, EventCauseKind,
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
    RegisterBotCommand, RuntimeBotStore, RuntimeBotStoreError, UpsertBotRoomGrantCommand,
};
use terminalq_store::tool_calls::ToolCallStore;
use terminalq_store::turns::{
    MissingContributionReason, RoomBotRunStatus, SettleTurnCommand, TerminateRunCommand, TurnStore,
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

/// Default retention window for `idempotency_records` before background pruning.
pub const DEFAULT_IDEMPOTENCY_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Default maximum `idempotency_records` rows deleted per maintenance tick.
pub const DEFAULT_MAX_IDEMPOTENCY_PRUNES_PER_TICK: usize = 256;

/// Bounded wait allowed for background tasks to exit gracefully on shutdown
/// before falling back to abort.
const SHUTDOWN_JOIN_GRACE: Duration = Duration::from_secs(2);

/// Deterministic evidence identifier used for bounded room-context grounding.
const ROOM_CONTEXT_EVIDENCE_ID: &str = "ev_room_context";

/// Fixed UTC baseline used for deterministic synthetic adapter/tool timestamps.
const SYNTHETIC_EPOCH_MS: u64 = 1_768_035_600_000;
const SYNTHETIC_EPOCH_RFC3339: &str = "2026-01-10T09:00:00Z";

/// Configuration for the supervised lifecycle maintenance background worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleMaintenanceConfig {
    pub sweep_interval: Duration,
    pub max_expired_rooms_per_tick: usize,
    pub max_purge_surfaces_per_tick: usize,
    pub idempotency_ttl: Duration,
    pub max_idempotency_prunes_per_tick: usize,
}

impl Default for LifecycleMaintenanceConfig {
    fn default() -> Self {
        Self {
            sweep_interval: DEFAULT_MAINTENANCE_SWEEP_INTERVAL,
            max_expired_rooms_per_tick: DEFAULT_MAX_EXPIRED_ROOMS_PER_TICK,
            max_purge_surfaces_per_tick: DEFAULT_MAX_PURGE_SURFACES_PER_TICK,
            idempotency_ttl: DEFAULT_IDEMPOTENCY_TTL,
            max_idempotency_prunes_per_tick: DEFAULT_MAX_IDEMPOTENCY_PRUNES_PER_TICK,
        }
    }
}

/// Summary of work performed during a single bounded lifecycle maintenance tick.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaintenanceTickReport {
    pub expired_rooms_purged: usize,
    pub purge_jobs_completed: usize,
    pub purge_surfaces_executed: usize,
    pub idempotency_records_pruned: usize,
}

/// Runs startup restart recovery once after acquiring store ownership and before
/// serving HTTP requests (`TQ-113`):
/// 1. Executes `RunRecoveryStore::recover_on_restart` so pre-existing `bot_runs`,
///    `tool_calls`, and stale `bot_run_leases` transition atomically to
///    `interrupted`/`uncertain` with incremented `execution_generation`.
/// 2. Reconciles any pre-existing `running` or `awaiting_approval` rows in
///    `room_bot_runs` so crashed runs never block per-bot room FIFO slots.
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
        let Ok(room_id) = RoomId::parse(&raw_room_id) else {
            continue;
        };
        let expected_generation = u64::try_from(generation).ok();
        let _ = turn_store
            .terminate_run(TerminateRunCommand {
                room_id: room_id.clone(),
                run_id,
                expected_execution_generation: expected_generation,
                terminal_status: RoomBotRunStatus::Failed,
                reason: MissingContributionReason::Failed,
                detail: "Run was interrupted by a server restart before completion.".to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
                elapsed_ms: 0,
                now: recovered_at.to_owned(),
            })
            .await;
        touched_turns.insert((raw_room_id, turn_id));
    }

    for (raw_room_id, turn_id) in touched_turns {
        let Ok(room_id) = RoomId::parse(&raw_room_id) else {
            continue;
        };
        let _ = turn_store
            .settle_turn(SettleTurnCommand {
                room_id,
                turn_id,
                now: recovered_at.to_owned(),
            })
            .await;
    }

    Ok(())
}

/// Executes one bounded lifecycle maintenance sweep across:
/// - Expired temporary rooms (capped at `config.max_expired_rooms_per_tick`),
/// - Pending deletion jobs via `PurgeWorker` (capped at `config.max_purge_surfaces_per_tick`),
/// - Expired `idempotency_records` (capped at `config.max_idempotency_prunes_per_tick`).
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
    report.expired_rooms_purged = sweep_expired_temporary_rooms_bounded(
        pool,
        cancellation_registry,
        dispatcher,
        config.max_expired_rooms_per_tick,
        now_dt,
        &now_rfc3339,
        shutdown_rx,
    )
    .await;

    if *shutdown_rx.borrow() {
        return report;
    }
    tokio::task::yield_now().await;

    // 2. Bounded resumable PurgeWorker sweep across all 7 purge surfaces.
    if let Some(journal) = privacy_journal {
        let max_surfaces = config.max_purge_surfaces_per_tick.max(1);
        let worker = PurgeWorker::new(pool.clone(), journal.clone(), policy_mode)
            .with_max_surfaces_per_run(max_surfaces);
        if let Ok(purge_report) = worker.run_once(&now_rfc3339).await {
            let surfaces_executed: usize = purge_report
                .jobs
                .iter()
                .map(|job| job.surfaces_processed_this_run.len())
                .sum();
            let completed = usize::try_from(purge_report.completed_jobs).unwrap_or(usize::MAX);
            report.purge_jobs_completed = completed;
            report.purge_surfaces_executed = surfaces_executed;
            if completed > 0 || surfaces_executed > 0 {
                dispatcher.wake();
            }
        }
    }

    if *shutdown_rx.borrow() {
        return report;
    }
    tokio::task::yield_now().await;

    // 3. Bounded idempotency_records TTL pruning.
    report.idempotency_records_pruned = prune_expired_idempotency_records(
        pool,
        now_dt,
        config.idempotency_ttl,
        config.max_idempotency_prunes_per_tick,
    )
    .await;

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
) -> usize {
    if max_rooms_per_tick == 0 {
        return 0;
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
        Err(_) => return 0,
    };

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let mut purged_count = 0usize;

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
            continue;
        };
        if deadline_dt.with_timezone(&Utc) > now_dt {
            continue;
        }
        let Ok(room_id) = RoomId::parse(&raw_room_id) else {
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
            Err(RoomLifecycleError::Conflict { .. } | RoomLifecycleError::NotFound) => {}
            Err(_) => {}
        }

        // Cooperatively yield between rooms so concurrent API requests keep
        // low tail latency even during large expiry waves.
        tokio::task::yield_now().await;
    }

    purged_count
}

async fn prune_expired_idempotency_records(
    pool: &SqlitePool,
    now_dt: DateTime<Utc>,
    ttl: Duration,
    max_prunes_per_tick: usize,
) -> usize {
    if max_prunes_per_tick == 0 {
        return 0;
    }

    let chrono_ttl =
        chrono::Duration::from_std(ttl).unwrap_or_else(|_| chrono::Duration::seconds(24 * 60 * 60));
    let cutoff = now_dt - chrono_ttl;
    let scan_limit = i64::try_from(max_prunes_per_tick.saturating_mul(2)).unwrap_or(512);

    let rows: Vec<(i64, String)> = match sqlx::query_as(
        "SELECT rowid, created_at FROM idempotency_records ORDER BY created_at ASC LIMIT ?",
    )
    .bind(scan_limit)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return 0,
    };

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
        return 0;
    }

    let Ok(mut tx) = pool.begin_with("BEGIN IMMEDIATE").await else {
        return 0;
    };
    let mut deleted = 0usize;
    for rowid in expired_rowids {
        if let Ok(res) = sqlx::query("DELETE FROM idempotency_records WHERE rowid = ?")
            .bind(rowid)
            .execute(&mut *tx)
            .await
        {
            deleted = deleted.saturating_add(usize::try_from(res.rows_affected()).unwrap_or(0));
        }
    }
    if tx.commit().await.is_ok() {
        deleted
    } else {
        0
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
/// `RuntimeCancellationRegistry` registration/unregistration.
pub struct ServerRuntimeExecutor {
    pool: SqlitePool,
    mode: Mode,
    revocation_bus: Arc<RevocationBus>,
    cancellation_registry: RuntimeCancellationRegistry,
    run_executor: Option<Arc<RunExecutor>>,
    harness_id: HarnessId,
    default_model: ModelSelection,
    local_endpoint_id: String,
    unavailable_reason: Option<String>,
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
                let harness: Arc<dyn HarnessAdapter> = Arc::new(
                    SyntheticHarnessAdapter::new(config).expect("valid synthetic harness adapter"),
                );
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
                    run_executor: Some(Arc::new(executor)),
                    harness_id: HarnessId::parse(DEFAULT_SYNTHETIC_HARNESS_ID)
                        .expect("valid synthetic harness id"),
                    default_model: default_synthetic_model(),
                    local_endpoint_id: DEFAULT_SYNTHETIC_ENDPOINT_ID.to_owned(),
                    unavailable_reason: None,
                }
            }
            Mode::Live => {
                let harness_id = HarnessId::parse(DEFAULT_LOCAL_ANVIL_HARNESS_ID)
                    .expect("valid local anvil harness id");
                let default_model =
                    ModelSelection::new(DEFAULT_LOCAL_ENDPOINT_ID, "local-configured")
                        .expect("valid default live model selection");
                if let Some(endpoint_url) = local_anvil_endpoint_url {
                    let config = LocalAnvilConfig::loopback(endpoint_url);
                    match LocalAnvilAdapter::new(config) {
                        Ok(adapter) => {
                            let harness: Arc<dyn HarnessAdapter> = Arc::new(adapter);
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
                                run_executor: Some(Arc::new(executor)),
                                harness_id,
                                default_model,
                                local_endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
                                unavailable_reason: None,
                            }
                        }
                        Err(err) => Self {
                            pool,
                            mode,
                            revocation_bus,
                            cancellation_registry,
                            run_executor: None,
                            harness_id,
                            default_model,
                            local_endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
                            unavailable_reason: Some(format!(
                                "local Anvil adapter configuration rejected: {err}"
                            )),
                        },
                    }
                } else {
                    Self {
                        pool,
                        mode,
                        revocation_bus,
                        cancellation_registry,
                        run_executor: None,
                        harness_id,
                        default_model,
                        local_endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
                        unavailable_reason: Some(
                            "live mode requires an explicitly configured local Anvil loopback endpoint"
                                .to_owned(),
                        ),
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
                detail: "invalid bot run identifier".to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
            };
        };
        let Ok(turn_id) = TurnId::parse(&ctx.turn_id) else {
            return BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: "invalid turn identifier".to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
            };
        };
        let Ok(execution_generation) = ExecutionGeneration::new(ctx.execution_generation) else {
            return BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: "invalid execution_generation".to_owned(),
                tool_calls_used: 0,
                tokens_used: 0,
            };
        };

        let resolved_bot_id = self
            .resolve_or_default_bot_id(&ctx.bot_principal_id)
            .await
            .unwrap_or_else(|| fallback_bot_id_for_principal(&ctx.bot_principal_id));
        let worker_id = format!("wrk_{}", ctx.run_id);

        // Register live harness and worker cancellation handles so external
        // `/runs/{run_id}/cancel` immediately signals this in-flight run.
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
                    .clone()
                    .unwrap_or_else(|| "runtime harness is unavailable".to_owned()),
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
                &lifecycle,
            )
            .await
        {
            Ok(req) => req,
            Err(outcome) => return *outcome,
        };

        // Bridge scheduler timeout / external cancellation into RunExecutor::cancel_scope
        // so active harness streams and isolated workers stop promptly.
        let cancel_bridge_executor = Arc::clone(run_executor);
        let cancel_bridge_run_id = run_id.clone();
        let cancel_bridge_actor = ctx.initiator_principal_id.clone();
        let mut cancel_token = lifecycle.cancel_token();
        let bridge_handle = tokio::spawn(async move {
            let reason = cancel_token.cancelled().await;
            let now =
                DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Secs, true);
            let _ = cancel_bridge_executor
                .cancel_scope(CancelScopeCommand {
                    scope: CancellationScope::Run(cancel_bridge_run_id),
                    actor_principal_id: Some(cancel_bridge_actor),
                    failure_code: Some("cancelled_by_runtime".to_owned()),
                    failure_detail: Some(reason),
                    occurred_at: now,
                })
                .await;
        });

        let exec_result = run_executor.execute_run(prepared).await;
        bridge_handle.abort();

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
            Err(RunExecutionError::StaleExecutionGeneration { detail, .. }) => {
                BotExecutionOutcome::Cancelled { detail }
            }
            Err(err) => BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: format!("runtime execution error: {err}"),
                tool_calls_used: 0,
                tokens_used: 0,
            },
        }
    }

    async fn resolve_or_default_bot_id(&self, bot_principal_id: &PrincipalId) -> Option<BotId> {
        let existing: Option<String> =
            sqlx::query_scalar("SELECT bot_id FROM bots WHERE principal_id = ?")
                .bind(bot_principal_id.as_str())
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten();
        existing.and_then(|raw| BotId::parse(raw).ok())
    }

    async fn prepare_run_execution_request(
        &self,
        ctx: &IsolatedRunContext,
        run_id: &BotRunId,
        turn_id: &TurnId,
        execution_generation: ExecutionGeneration,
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

        // Load room owner and initiator display name for domain Principal construction.
        let room_owner_id: String =
            sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
                .bind(ctx.room_id.as_str())
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| ctx.initiator_principal_id.as_str().to_owned());
        let owner_pid = PrincipalId::parse(&room_owner_id)
            .unwrap_or_else(|_| ctx.initiator_principal_id.clone());

        let initiator_name: String =
            sqlx::query_scalar("SELECT display_name FROM principals WHERE id = ?")
                .bind(ctx.initiator_principal_id.as_str())
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| "Room Member".to_owned());
        let owner_name: String =
            sqlx::query_scalar("SELECT display_name FROM principals WHERE id = ?")
                .bind(owner_pid.as_str())
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| LOCAL_OWNER_DISPLAY_NAME.to_owned());

        let initiating_user = Principal::new(
            ctx.initiator_principal_id.clone(),
            PrincipalKind::Human,
            &initiator_name,
        )
        .map_err(|err| {
            Box::new(BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: format!("invalid initiating principal: {err}"),
                tool_calls_used: 0,
                tokens_used: 0,
            })
        })?;
        let owner_principal = Principal::new(owner_pid.clone(), PrincipalKind::Human, &owner_name)
            .map_err(|err| {
                Box::new(BotExecutionOutcome::Failed {
                    reason: MissingContributionReason::Failed,
                    detail: format!("invalid room owner principal: {err}"),
                    tool_calls_used: 0,
                    tokens_used: 0,
                })
            })?;
        let acting_bot_principal = Principal::new(
            ctx.bot_principal_id.clone(),
            PrincipalKind::Bot,
            &ctx.bot_display_name,
        )
        .map_err(|err| {
            Box::new(BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: format!("invalid bot principal: {err}"),
                tool_calls_used: 0,
                tokens_used: 0,
            })
        })?;

        let (bot_definition, bot_version_for_store) = self
            .ensure_bot_registered_and_granted(
                ctx,
                &owner_principal,
                &acting_bot_principal,
                policy_revision,
                &now_str,
            )
            .await?;

        let budget_time_ms = ctx
            .run_timeout_seconds
            .saturating_mul(1_000)
            .clamp(1_000, MAX_RUN_TIME_BUDGET_MS);
        let budget = TurnBudget::new(budget_time_ms, 16_000, 8, 2).map_err(|err| {
            Box::new(BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: format!("invalid run budget: {err}"),
                tool_calls_used: 0,
                tokens_used: 0,
            })
        })?;

        let store_mode = match self.mode {
            Mode::Synthetic => StoreExecutionMode::Synthetic,
            Mode::Live => StoreExecutionMode::Live,
        };
        let destination_record = ProcessingDestinationRecord {
            kind: ProcessingDestinationKind::Local,
            endpoint_id: Some(self.local_endpoint_id.clone()),
            destination_id: None,
            provider_id: None,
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
            Err(err) => {
                return Err(Box::new(BotExecutionOutcome::Failed {
                    reason: MissingContributionReason::Failed,
                    detail: format!("cannot initialize durable bot_runs record: {err}"),
                    tool_calls_used: 0,
                    tokens_used: 0,
                }));
            }
        }

        let local_policy =
            ProcessingPolicy::local_only(&self.local_endpoint_id).map_err(|err| {
                Box::new(BotExecutionOutcome::Failed {
                    reason: MissingContributionReason::Failed,
                    detail: format!("invalid local processing policy: {err}"),
                    tool_calls_used: 0,
                    tokens_used: 0,
                })
            })?;

        let room_bot_grants = RoomBotGrants::new(
            ctx.room_id.clone(),
            policy_revision,
            default_readonly_capabilities(),
            default_readonly_tools(),
            BTreeSet::from([
                BotOutputType::Contribution,
                BotOutputType::EvidenceSummary,
                BotOutputType::CalculationReport,
            ]),
            local_policy,
        );

        let room = Room::new(
            ctx.room_id.clone(),
            &owner_principal,
            vec![
                owner_pid.clone(),
                ctx.initiator_principal_id.clone(),
                ctx.bot_principal_id.clone(),
            ],
        )
        .map_err(|err| {
            Box::new(BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: format!("invalid room domain model: {err}"),
                tool_calls_used: 0,
                tokens_used: 0,
            })
        })?;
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
        .map_err(|err| {
            Box::new(BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: format!("invalid initiating room member: {err}"),
                tool_calls_used: 0,
                tokens_used: 0,
            })
        })?;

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
        .map_err(|err| {
            Box::new(BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: format!("invalid bot room member: {err}"),
                tool_calls_used: 0,
                tokens_used: 0,
            })
        })?;

        let tool_exec_mode = match self.mode {
            Mode::Synthetic => ToolExecutionMode::Synthetic,
            Mode::Live => ToolExecutionMode::Live,
        };
        let (messages, artifacts) = build_context_assembly_inputs(ctx);
        let room_context_evidence =
            build_room_context_evidence(ctx, run_id, &now_str, tool_exec_mode);
        let contribution_id = ResourceId::parse(format!("cnt_{}", run_id.as_str()))
            .unwrap_or_else(|_| ResourceId::parse("cnt_run_output").expect("valid resource id"));

        let execution_plan = ExecutionPlan::new(
            format!("plan_{}", run_id.as_str()),
            RoomCompletionProfile::General,
            tool_exec_mode,
        );

        let requested_destination = ProcessingDestination::local(&self.local_endpoint_id).ok();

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
            supplemental_evidence: Vec::new(),
            planned_tools: Vec::new(),
            pre_observed_sources: Default::default(),
            pre_authorized_evidence: vec![room_context_evidence],
            known_contributions: Vec::new(),
            required_conflicts: Vec::new(),
            required_dissent_contribution_ids: BTreeSet::new(),
            execution_plan,
            synthesis_completed: ctx.is_coordinator_synthesis,
            contribution_id,
            worker_cancel_token: Some(lifecycle.worker_cancel_token()),
        })
    }

    async fn ensure_bot_registered_and_granted(
        &self,
        ctx: &IsolatedRunContext,
        owner: &Principal,
        bot_principal: &Principal,
        policy_revision: Revision,
        now_str: &str,
    ) -> Result<(BotDefinition, BotVersion), Box<BotExecutionOutcome>> {
        let bot_store = RuntimeBotStore::new(self.pool.clone());

        let existing_bot_id = self.resolve_or_default_bot_id(&ctx.bot_principal_id).await;
        let bot_id = existing_bot_id
            .clone()
            .unwrap_or_else(|| fallback_bot_id_for_principal(&ctx.bot_principal_id));

        let local_dest = ProcessingDestinationRecord {
            kind: ProcessingDestinationKind::Local,
            endpoint_id: Some(self.local_endpoint_id.clone()),
            destination_id: None,
            provider_id: None,
        };
        let mut proc_policy_rec = ProcessingPolicyRecord::local_default();
        proc_policy_rec.default_destination = local_dest;
        proc_policy_rec.allowed_local_endpoints = vec![
            DEFAULT_SYNTHETIC_ENDPOINT_ID.to_owned(),
            DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
        ];

        if existing_bot_id.is_none() {
            let register_result = bot_store
                .register_bot(RegisterBotCommand {
                    bot_id: bot_id.clone(),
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
                    processing_policy: proc_policy_rec.clone(),
                    occurred_at: now_str.to_owned(),
                })
                .await;
            match register_result {
                Ok(_) | Err(RuntimeBotStoreError::Conflict { .. }) => {}
                Err(err) => {
                    return Err(Box::new(BotExecutionOutcome::Failed {
                        reason: MissingContributionReason::Failed,
                        detail: format!("cannot register runtime bot definition: {err}"),
                        tool_calls_used: 0,
                        tokens_used: 0,
                    }));
                }
            }
        }

        // Ensure the bot has an active room grant for `ctx.room_id`.
        let grant_exists: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM bot_room_grants WHERE room_id = ? AND bot_id = ? LIMIT 1",
        )
        .bind(ctx.room_id.as_str())
        .bind(bot_id.as_str())
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        if grant_exists.is_none() {
            let _ = bot_store
                .upsert_room_grant(UpsertBotRoomGrantCommand {
                    room_id: ctx.room_id.clone(),
                    bot_id: bot_id.clone(),
                    granted_by_principal_id: owner.id().clone(),
                    policy_revision,
                    expected_policy_revision: None,
                    allowed_capabilities: default_readonly_capabilities(),
                    allowed_tool_ids: default_readonly_tools(),
                    room_processing_policy: proc_policy_rec,
                    personal_resource_access_granted: false,
                    private_publish_permission_granted: false,
                    updated_at: now_str.to_owned(),
                })
                .await;
        }

        let detail = bot_store
            .get_bot_detail(&bot_id, Some(&ctx.room_id))
            .await
            .map_err(|err| {
                Box::new(BotExecutionOutcome::Failed {
                    reason: MissingContributionReason::Failed,
                    detail: format!("cannot load registered bot definition: {err}"),
                    tool_calls_used: 0,
                    tokens_used: 0,
                })
            })?;
        let current_ver = detail
            .versions
            .iter()
            .find(|v| v.version == detail.bot.current_version)
            .or_else(|| detail.versions.last())
            .ok_or_else(|| {
                Box::new(BotExecutionOutcome::Failed {
                    reason: MissingContributionReason::Failed,
                    detail: "registered bot missing version metadata".to_owned(),
                    tool_calls_used: 0,
                    tokens_used: 0,
                })
            })?;
        let version =
            BotVersion::new(current_ver.version).unwrap_or_else(|_| BotVersion::initial());
        let harness = HarnessId::parse(current_ver.harness_id.as_str())
            .unwrap_or_else(|_| self.harness_id.clone());
        let model_selection = ModelSelection::new(
            &current_ver.model_selection.provider_alias,
            &current_ver.model_selection.model_id,
        )
        .unwrap_or_else(|_| self.default_model.clone());
        let instructions: String = sqlx::query_scalar(
            "SELECT instructions FROM bot_versions WHERE bot_id = ? AND version = ?",
        )
        .bind(bot_id.as_str())
        .bind(i64::from(current_ver.version))
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| current_ver.instructions_summary.clone());
        let local_policy =
            ProcessingPolicy::local_only(&self.local_endpoint_id).map_err(|err| {
                Box::new(BotExecutionOutcome::Failed {
                    reason: MissingContributionReason::Failed,
                    detail: format!("invalid bot processing policy: {err}"),
                    tool_calls_used: 0,
                    tokens_used: 0,
                })
            })?;

        let definition = BotDefinition::new(
            bot_id,
            version,
            owner,
            BotDefinitionSpec {
                role: current_ver.role.clone(),
                instructions,
                harness,
                model_selection,
                declared_capabilities: default_readonly_capabilities(),
                required_tools: default_readonly_tools(),
                supported_output_types: BTreeSet::from([
                    BotOutputType::Contribution,
                    BotOutputType::EvidenceSummary,
                    BotOutputType::CalculationReport,
                ]),
                processing_policy: local_policy,
            },
        )
        .map_err(|err| {
            Box::new(BotExecutionOutcome::Failed {
                reason: MissingContributionReason::Failed,
                detail: format!("invalid bot definition: {err}"),
                tool_calls_used: 0,
                tokens_used: 0,
            })
        })?;

        Ok((definition, version))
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
        let run_executor = self.run_executor.clone();
        let harness_id = self.harness_id.clone();
        let default_model = self.default_model.clone();
        let local_endpoint_id = self.local_endpoint_id.clone();
        let unavailable_reason = self.unavailable_reason.clone();

        Box::pin(async move {
            let runner = ServerRuntimeExecutor {
                pool,
                mode,
                revocation_bus,
                cancellation_registry,
                run_executor,
                harness_id,
                default_model,
                local_endpoint_id,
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

fn build_room_context_evidence(
    ctx: &IsolatedRunContext,
    run_id: &BotRunId,
    now_str: &str,
    execution_mode: ToolExecutionMode,
) -> AuthorizedEvidence {
    let evidence_id =
        EvidenceId::parse(ROOM_CONTEXT_EVIDENCE_ID).expect("valid room context evidence id");
    let call_id = ToolCallId::parse(format!("tc_{}", run_id.as_str()))
        .unwrap_or_else(|_| ToolCallId::parse("tc_room_context").expect("valid tool call id"));
    let locator = format!(
        "room://{}/cutoff/{}",
        ctx.room_id.as_str(),
        ctx.input_cutoff_seq
    );
    let source_ref = SourceReference::new(
        locator,
        "Room Context",
        EvidenceSourceKind::Document,
        Some(evidence_id.clone()),
    )
    .expect("valid room context source ref");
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
        execution_mode,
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
        let executor: Arc<dyn ScheduledBotExecutor> = custom_executor.unwrap_or_else(|| {
            Arc::new(ServerRuntimeExecutor::build(
                pool.clone(),
                mode,
                Arc::clone(&revocation_bus),
                cancellation_registry.clone(),
                local_anvil_endpoint_url,
            ))
        });

        let scheduler = TurnScheduler::new(TurnStore::new(pool.clone()), revocation_bus, executor)
            .with_clock(Arc::new(SystemSchedulerClock))
            .with_config(scheduler_config);

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let scheduler_wakeup = scheduler.wakeup_handle();
        let maintenance_wakeup = Arc::new(Notify::new());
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
        }

        let maint_wakeup = Arc::clone(&maintenance_wakeup);
        let maint_shutdown = shutdown_rx;
        tasks.push(tokio::spawn(run_maintenance_loop(
            pool,
            privacy_journal,
            policy_mode,
            cancellation_registry,
            dispatcher,
            maintenance_config,
            maint_wakeup,
            maint_shutdown,
        )));

        Self {
            shutdown_tx,
            scheduler,
            scheduler_wakeup,
            maintenance_wakeup,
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
    /// in-flight scheduled runs, and awaits task completion cleanly.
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
        let _ = run_maintenance_tick(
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
    }
}
