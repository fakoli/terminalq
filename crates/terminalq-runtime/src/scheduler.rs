//! Durable `Turn` and `BotRun` scheduler with per-bot room serialization,
//! visible FIFO queueing, shared `input_cutoff_seq` without private context
//! sharing, pre-execution / pre-publication reauthorization, run timeouts
//! (60s default per D007), coordinator synthesis sequencing, and plan-based
//! completion settlement (`terminalq-02-rooms:T207`, R009, R010, R013, R014).

#![forbid(unsafe_code)]

use crate::context::{RoomArtifactInput, RoomMessageInput};
use crate::execution::RunExecutionResult;
use crate::harness::{HarnessCancelHandle, HarnessCancelToken, cancel_pair};
use crate::revocation_bus::{
    DisclosureAudienceScope, ReauthorizationDenied, RevocationBus, RevocationReason,
    WorkAuthorization,
};
use crate::tools::WorkerCancellationToken;
use chrono::{DateTime, SecondsFormat, Utc};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use terminalq_domain::addressing::ContributionId;
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::ObjectVisibility;
use terminalq_domain::room::RoomId;
use terminalq_store::bot_runs::CompletionOutcome;
use terminalq_store::membership::BoundedBotContextRecord;
use terminalq_store::messages::{
    BotContributionKind, BotRunRecord, ContributionRecord, ContributionStance,
    MissingContributionRecord, RoomTurnRecord,
};
use terminalq_store::room_lifecycle::RoomConflictCode;
use terminalq_store::turns::{
    CompleteRunAndPublishCommand, DEFAULT_ROOM_RUN_TIMEOUT_SECONDS, DisclosureCheckRequirement,
    EnqueueCoordinatorSynthesisCommand, MarkRunAwaitingApprovalCommand, MissingContributionReason,
    ResumeRunCommand, RoomBotRunStatus, RoomTurnStatus, SchedulerTurnSnapshot, SettleTurnCommand,
    StartRunCommand, TerminateRunCommand, TurnStore, TurnStoreError, elapsed_millis_between,
    is_run_timed_out,
};
use tokio::sync::Notify;
use tokio::task::JoinSet;

/// Default run execution timeout in seconds (D007).
pub const DEFAULT_SCHEDULER_TIMEOUT_SECONDS: u64 = DEFAULT_ROOM_RUN_TIMEOUT_SECONDS;

/// Boxed future returned by [`ScheduledBotExecutor::execute`].
pub type BoxedExecutionFuture = Pin<Box<dyn Future<Output = BotExecutionOutcome> + Send>>;

// ============================================================================
// Clock abstraction
// ============================================================================

/// Wall or deterministic test clock used by [`TurnScheduler`] for timestamps
/// and logical run-timeout evaluation.
pub trait SchedulerClock: Send + Sync {
    fn now_utc(&self) -> DateTime<Utc>;

    fn now_rfc3339(&self) -> String {
        self.now_utc().to_rfc3339_opts(SecondsFormat::Secs, true)
    }
}

/// Real UTC system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemSchedulerClock;

impl SchedulerClock for SystemSchedulerClock {
    fn now_utc(&self) -> DateTime<Utc> {
        DateTime::<Utc>::from(SystemTime::now())
    }
}

/// Deterministic manually-advanced UTC clock for reproducible scheduler tests.
#[derive(Debug, Clone)]
pub struct ManualSchedulerClock {
    current: Arc<Mutex<DateTime<Utc>>>,
}

impl ManualSchedulerClock {
    pub fn from_rfc3339(raw: &str) -> Result<Self, SchedulerError> {
        let parsed = DateTime::parse_from_rfc3339(raw)
            .map_err(|_| SchedulerError::InvalidClockTimestamp(raw.to_owned()))?
            .with_timezone(&Utc);
        Ok(Self {
            current: Arc::new(Mutex::new(parsed)),
        })
    }

    pub fn new(start: DateTime<Utc>) -> Self {
        Self {
            current: Arc::new(Mutex::new(start)),
        }
    }

    pub fn set(&self, next: DateTime<Utc>) {
        if let Ok(mut guard) = self.current.lock() {
            *guard = next;
        }
    }

    pub fn advance(&self, delta: Duration) {
        if let Ok(mut guard) = self.current.lock() {
            let chrono_delta = chrono::Duration::from_std(delta)
                .unwrap_or_else(|_| chrono::Duration::seconds(i64::MAX / 2));
            *guard += chrono_delta;
        }
    }
}

impl SchedulerClock for ManualSchedulerClock {
    fn now_utc(&self) -> DateTime<Utc> {
        self.current
            .lock()
            .map(|guard| *guard)
            .unwrap_or_else(|poison| *poison.into_inner())
    }
}

// ============================================================================
// Configuration, policy & errors
// ============================================================================

/// Controls when the room's configured coordinator executes synthesis after
/// planned contributors settle (R014).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoordinatorSynthesisPolicy {
    /// When the room has a configured `coordinator_principal_id`, synthesize
    /// after all planned contributor runs settle (whether the coordinator was
    /// explicitly included in `planned_bot_principal_ids` or automatically
    /// enqueued after contributors settle), provided at least one usable
    /// contribution remains.
    #[default]
    AutoWhenCoordinatorConfigured,
    /// Only run coordinator synthesis when the room's coordinator is explicitly
    /// part of `planned_bot_principal_ids` alongside other contributors.
    OnlyWhenCoordinatorPlanned,
}

/// Runtime configuration for [`TurnScheduler`].
#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    /// Optional wall-clock override for `tokio::time::timeout` (used by fast
    /// unit tests). When `None`, the scheduler enforces the turn's exact
    /// `run_timeout_seconds` (60s default per D007).
    pub wall_timeout_override: Option<Duration>,
    /// Policy governing coordinator synthesis execution after contributor
    /// settlement.
    pub coordinator_synthesis_policy: CoordinatorSynthesisPolicy,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            wall_timeout_override: None,
            coordinator_synthesis_policy: CoordinatorSynthesisPolicy::AutoWhenCoordinatorConfigured,
        }
    }
}

/// Controlled failures returned by [`TurnScheduler`].
#[derive(Debug)]
pub enum SchedulerError {
    Store(TurnStoreError),
    InvalidClockTimestamp(String),
    TaskJoin(String),
}

impl fmt::Display for SchedulerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(err) => err.fmt(f),
            Self::InvalidClockTimestamp(raw) => {
                write!(f, "invalid scheduler RFC 3339 timestamp: {raw}")
            }
            Self::TaskJoin(detail) => write!(f, "scheduler worker task failed: {detail}"),
        }
    }
}

impl std::error::Error for SchedulerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(err) => Some(err),
            _ => None,
        }
    }
}

impl From<TurnStoreError> for SchedulerError {
    fn from(value: TurnStoreError) -> Self {
        Self::Store(value)
    }
}

// ============================================================================
// Isolated per-run context & executor contracts
// ============================================================================

/// Strictly isolated execution context assembled independently for one
/// `BotRun` at the turn's frozen `input_cutoff_seq` (R009).
///
/// Parallel `BotRun`s share `input_cutoff_seq`, `policy_revision`, and
/// `roster_revision`, while NEVER sharing private context or unmerged sibling
/// state. `settled_contributor_replies` and `missing_contributors` are populated
/// only for coordinator synthesis runs after all planned contributors settle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedRunContext {
    pub turn_id: String,
    pub run_id: String,
    pub room_id: RoomId,
    pub bot_principal_id: PrincipalId,
    pub bot_display_name: String,
    pub initiator_principal_id: PrincipalId,
    pub trigger_contribution_id: String,
    pub root_contribution_id: String,
    pub input_cutoff_seq: u64,
    pub policy_revision: u64,
    pub roster_revision: u64,
    pub mandate_version_id: Option<String>,
    pub execution_generation: u64,
    pub run_timeout_seconds: u64,
    pub started_at: String,
    pub is_coordinator_synthesis: bool,
    pub bounded_room_context: BoundedBotContextRecord,
    pub settled_contributor_replies: Vec<ContributionRecord>,
    pub missing_contributors: Vec<MissingContributionRecord>,
    /// Optional bot-scoped private context supplied strictly for this
    /// `(room_id, bot_principal_id)` and never visible to parallel sibling runs.
    pub isolated_bot_private_note: Option<String>,
}

/// Converts an [`IsolatedRunContext`]'s history-bounded room messages and
/// artifacts directly into [`ContextAssembler`] inputs so callers reuse
/// `ContextAssembler` without duplicating fencing or truncation helpers.
pub fn build_context_assembly_inputs(
    ctx: &IsolatedRunContext,
) -> (Vec<RoomMessageInput>, Vec<RoomArtifactInput>) {
    let messages = ctx
        .bounded_room_context
        .messages
        .iter()
        .filter_map(|m| {
            let author_pid = PrincipalId::parse(&m.author.principal_id).ok()?;
            Some(RoomMessageInput {
                message_id: m.contribution_id.clone(),
                room_id: ctx.room_id.clone(),
                room_seq: m.room_seq,
                author_principal_id: author_pid,
                author_display_name: m.author.display_name.clone(),
                body: m.body.clone(),
                visibility: ObjectVisibility::Room {
                    room_id: ctx.room_id.clone(),
                    owner: ctx.initiator_principal_id.clone(),
                },
                is_triggering_message: m.contribution_id == ctx.trigger_contribution_id,
                mandatory_marker: None,
                revoked: false,
            })
        })
        .collect();

    let artifacts = ctx
        .bounded_room_context
        .artifacts
        .iter()
        .map(|a| RoomArtifactInput {
            artifact_id: a.entity_id.clone(),
            room_id: ctx.room_id.clone(),
            room_seq: a.room_seq,
            artifact_kind: a.kind.clone(),
            title: a.title.clone(),
            content: a.body.clone(),
            visibility: ObjectVisibility::Room {
                room_id: ctx.room_id.clone(),
                owner: ctx.initiator_principal_id.clone(),
            },
            mandatory_marker: None,
            revoked: false,
        })
        .collect();

    (messages, artifacts)
}

/// Converts settled specialist replies and missing-voice summaries on a
/// coordinator synthesis turn into fenced [`SupplementalEvidenceInput`] blocks
/// so the Desk Chief synthesizes the real specialist outputs rather than
/// guessing from the trigger message alone.
pub fn build_synthesis_supplemental_evidence(
    ctx: &IsolatedRunContext,
) -> Vec<crate::context::SupplementalEvidenceInput> {
    if !ctx.is_coordinator_synthesis {
        return Vec::new();
    }
    let mut items = Vec::new();
    for reply in &ctx.settled_contributor_replies {
        let stance_label = reply
            .stance
            .as_deref()
            .map(|s| format!(" [stance={s}]"))
            .unwrap_or_default();
        let content = format!(
            "Specialist: {} ({}){}\nTitle: {}\nSummary: {}\n\n{}",
            reply.author.display_name,
            reply.author.principal_id,
            stance_label,
            reply.title,
            reply.summary,
            reply.body
        );
        items.push(crate::context::SupplementalEvidenceInput {
            ref_id: format!("synth_reply_{}", reply.contribution_id),
            kind: crate::context::UntrustedEvidenceKind::Document,
            source_locator: format!("room:{}:turn:{}", ctx.room_id, ctx.turn_id),
            content,
            visibility: ObjectVisibility::Room {
                room_id: ctx.room_id.clone(),
                owner: ctx.initiator_principal_id.clone(),
            },
            mandatory_marker: None,
            revoked: false,
            recency_seq: ctx.input_cutoff_seq,
        });
    }
    if !ctx.missing_contributors.is_empty() {
        let lines: Vec<String> = ctx
            .missing_contributors
            .iter()
            .map(|m| format!("- {} ({}): {}", m.display_name, m.reason, m.detail))
            .collect();
        items.push(crate::context::SupplementalEvidenceInput {
            ref_id: format!("synth_missing_{}", ctx.turn_id),
            kind: crate::context::UntrustedEvidenceKind::Document,
            source_locator: format!("room:{}:turn:{}:missing", ctx.room_id, ctx.turn_id),
            content: format!("Missing specialist voices:\n{}", lines.join("\n")),
            visibility: ObjectVisibility::Room {
                room_id: ctx.room_id.clone(),
                owner: ctx.initiator_principal_id.clone(),
            },
            mandatory_marker: None,
            revoked: false,
            recency_seq: ctx.input_cutoff_seq,
        });
    }
    items
}

/// Reply draft emitted by a [`ScheduledBotExecutor`] for pre-publication
/// reauthorization and atomic persistence under the turn's trigger message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotReplyDraft {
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
    /// When `true`, publication requires an explicitly approved, unexpired
    /// disclosure proposal matching `required_disclosure_id` and body digest.
    pub requires_private_disclosure: bool,
    pub required_disclosure_id: Option<String>,
    pub required_disclosure_audience: Option<DisclosureAudienceScope>,
}

impl BotReplyDraft {
    pub fn dispatch(title: impl Into<String>, body: impl Into<String>) -> Self {
        let title_str = title.into();
        let body_str = body.into();
        Self {
            kind: BotContributionKind::Dispatch,
            summary: title_str.clone(),
            title: title_str,
            body: body_str,
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: None,
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 0,
            requires_private_disclosure: false,
            required_disclosure_id: None,
            required_disclosure_audience: None,
        }
    }

    pub fn synthesis(title: impl Into<String>, body: impl Into<String>) -> Self {
        let title_str = title.into();
        let body_str = body.into();
        Self {
            kind: BotContributionKind::Synthesis,
            summary: title_str.clone(),
            title: title_str,
            body: body_str,
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: None,
            latency_display: None,
            query: None,
            tool_calls_used: 0,
            tokens_used: 0,
            requires_private_disclosure: false,
            required_disclosure_id: None,
            required_disclosure_audience: None,
        }
    }
}

/// Terminal outcome returned by [`ScheduledBotExecutor::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotExecutionOutcome {
    Publish(BotReplyDraft),
    Failed {
        reason: MissingContributionReason,
        detail: String,
        tool_calls_used: u32,
        tokens_used: u64,
    },
    TimedOut {
        detail: String,
    },
    Cancelled {
        detail: String,
    },
}

/// Maps a [`RunExecutionResult`] from [`crate::execution::RunExecutor`] into a
/// scheduler [`BotExecutionOutcome`] so `RunExecutor`-backed workers integrate
/// cleanly without duplicating completion or output-validation logic.
pub fn outcome_from_run_execution_result(
    result: &RunExecutionResult,
    is_coordinator_synthesis: bool,
) -> BotExecutionOutcome {
    if result.completion.publishable {
        if let Some(validated) = result.validated_contribution.as_ref() {
            let body = if !validated.summary.trim().is_empty() {
                validated.summary.clone()
            } else {
                validated
                    .observations
                    .iter()
                    .map(|o| o.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let title = if is_coordinator_synthesis {
                format!("{} Synthesis", validated.bot_id)
            } else {
                format!("{} Dispatch", validated.bot_id)
            };
            let mut draft = if is_coordinator_synthesis {
                BotReplyDraft::synthesis(title, body)
            } else {
                BotReplyDraft::dispatch(title, body)
            };
            draft.summary = validated.summary.clone();
            draft.dissent = !validated.dissent_links.is_empty();
            draft.evidence_ids = validated
                .cited_evidence_ids
                .iter()
                .map(|id| id.as_str().to_owned())
                .collect();
            draft.tool_calls_used = result.run.budget.tool_calls_used;
            draft.tokens_used = result.run.budget.tokens_used;
            return BotExecutionOutcome::Publish(draft);
        }
    }

    // Keep technical validation diagnostics in the run record. The room
    // receives an actionable explanation, never the rejected response.
    let detail = if result.completion.outcome == CompletionOutcome::FailedInvalidOutput {
        "This reply didn’t pass the workspace checks. Try asking a more specific question."
            .to_owned()
    } else {
        result
            .completion
            .failure_detail
            .clone()
            .unwrap_or_else(|| result.completion.provenance_disclosure.clone())
    };
    match result.completion.outcome {
        CompletionOutcome::TimedOut => BotExecutionOutcome::TimedOut { detail },
        CompletionOutcome::Cancelled => BotExecutionOutcome::Cancelled { detail },
        CompletionOutcome::FailedAuthorization => BotExecutionOutcome::Failed {
            reason: MissingContributionReason::ApprovalDenied,
            detail,
            tool_calls_used: result.run.budget.tool_calls_used,
            tokens_used: result.run.budget.tokens_used,
        },
        CompletionOutcome::FailedUnavailableSelection => BotExecutionOutcome::Failed {
            reason: MissingContributionReason::Unavailable,
            detail,
            tool_calls_used: result.run.budget.tool_calls_used,
            tokens_used: result.run.budget.tokens_used,
        },
        _ => BotExecutionOutcome::Failed {
            reason: MissingContributionReason::Failed,
            detail,
            tool_calls_used: result.run.budget.tool_calls_used,
            tokens_used: result.run.budget.tokens_used,
        },
    }
}

/// Optional per-bot private context and authorization resolver.
///
/// Resolved independently for each `(room_id, bot_principal_id)` so parallel
/// `BotRun`s never observe each other's private context or grants.
pub trait BotRunAuthorityResolver: Send + Sync {
    /// Returns an optional private note visible ONLY to `bot_principal_id`
    /// during its own run.
    fn isolated_private_note(
        &self,
        _room_id: &RoomId,
        _bot_principal_id: &PrincipalId,
        _run_id: &str,
    ) -> Option<String> {
        None
    }

    /// Builds the [`WorkAuthorization`] checked against [`RevocationBus`] at
    /// pre-execution, pre-delivery and pre-persistence checkpoints.
    fn work_authorization(
        &self,
        room_id: &RoomId,
        turn: &RoomTurnRecord,
        run: &BotRunRecord,
        enqueued_epoch: u64,
    ) -> WorkAuthorization {
        default_work_authorization(room_id, turn, run, enqueued_epoch)
    }

    /// Optional pre-execution disclosure check passed to [`TurnStore::start_run`].
    fn pre_execution_disclosure(
        &self,
        _room_id: &RoomId,
        _run: &BotRunRecord,
    ) -> Option<DisclosureCheckRequirement> {
        None
    }
}

/// Default [`BotRunAuthorityResolver`] enforcing room membership, initiator
/// principal, acting bot identity, and `RevocationBus` epoch checks.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultBotRunAuthorityResolver;

impl BotRunAuthorityResolver for DefaultBotRunAuthorityResolver {}

/// Lifecycle control handle passed to an executing [`ScheduledBotExecutor`],
/// enabling durable `running <-> awaiting_approval` transitions while keeping
/// the per-bot room active slot occupied (R010, R013) and exposing active
/// cancellation handles for timeout and external-cancellation propagation
/// (`TQ-129`).
#[derive(Clone)]
pub struct RunLifecycleHandle {
    store: TurnStore,
    clock: Arc<dyn SchedulerClock>,
    room_id: RoomId,
    run_id: String,
    execution_generation: u64,
    cancel_handle: HarnessCancelHandle,
    cancel_token: HarnessCancelToken,
    worker_cancel: WorkerCancellationToken,
}

impl RunLifecycleHandle {
    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub const fn execution_generation(&self) -> u64 {
        self.execution_generation
    }

    /// Returns the cancellation handle signalled by the scheduler on timeout,
    /// shutdown, or external cancellation.
    pub fn cancel_handle(&self) -> &HarnessCancelHandle {
        &self.cancel_handle
    }

    /// Returns a cloneable adapter-side cancellation token signalled when this
    /// run times out or is cancelled.
    pub fn cancel_token(&self) -> HarnessCancelToken {
        self.cancel_token.clone()
    }

    /// Returns the isolated worker cancellation token bound to this run.
    pub fn worker_cancel_token(&self) -> WorkerCancellationToken {
        self.worker_cancel.clone()
    }

    /// Returns `true` if timeout, shutdown, or external cancellation has fired.
    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.is_cancelled() || self.worker_cancel.is_cancelled()
    }

    /// Signals cancellation on both the harness handle and isolated worker token.
    pub fn cancel(&self, reason: impl Into<String>) -> bool {
        self.worker_cancel.cancel();
        self.cancel_handle.cancel(reason)
    }

    /// Resolves once cancellation or timeout has been signalled for this run.
    pub async fn cancelled(&self) -> String {
        let mut token = self.cancel_token.clone();
        token.cancelled().await
    }

    /// Transitions the active run `running -> awaiting_approval` while keeping
    /// the bot's single room slot occupied so overlapping turns queue visibly.
    pub async fn enter_awaiting_approval(&self) -> Result<BotRunRecord, TurnStoreError> {
        let receipt = self
            .store
            .mark_run_awaiting_approval(MarkRunAwaitingApprovalCommand {
                room_id: self.room_id.clone(),
                run_id: self.run_id.clone(),
                expected_execution_generation: self.execution_generation,
                now: self.clock.now_rfc3339(),
            })
            .await?;
        Ok(receipt.run)
    }

    /// Transitions the run `awaiting_approval -> running` after rechecking room
    /// state, membership and `execution_generation`.
    pub async fn resume_from_approval(&self) -> Result<BotRunRecord, TurnStoreError> {
        let receipt = self
            .store
            .resume_run_after_approval(ResumeRunCommand {
                room_id: self.room_id.clone(),
                run_id: self.run_id.clone(),
                expected_execution_generation: self.execution_generation,
                disclosure: None,
                now: self.clock.now_rfc3339(),
            })
            .await?;
        Ok(receipt.run)
    }
}

/// Pluggable async bot execution adapter invoked by [`TurnScheduler`] for each
/// authorized `BotRun`.
pub trait ScheduledBotExecutor: Send + Sync {
    fn execute(
        &self,
        ctx: IsolatedRunContext,
        lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture;
}

/// Summary returned by [`TurnScheduler::drive_all`] / [`TurnScheduler::drive_room`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchedulerDrainReport {
    pub executed_run_ids: Vec<String>,
    pub settled_turn_ids: Vec<String>,
}

// ============================================================================
// TurnScheduler
// ============================================================================

#[derive(Clone)]
struct ActiveRunCancelEntry {
    turn_id: String,
    cancel_handle: HarnessCancelHandle,
    worker_cancel: WorkerCancellationToken,
}

/// Multi-room, per-bot-serialized `Turn` and `BotRun` scheduler backed by
/// [`TurnStore`] and [`RevocationBus`].
#[derive(Clone)]
pub struct TurnScheduler {
    store: TurnStore,
    revocation_bus: Arc<RevocationBus>,
    executor: Arc<dyn ScheduledBotExecutor>,
    authority_resolver: Arc<dyn BotRunAuthorityResolver>,
    clock: Arc<dyn SchedulerClock>,
    config: SchedulerConfig,
    /// In-memory mirror of currently active `(room_id, bot_principal_id)` slots
    /// backing SQLite's `room_bot_runs_one_active_per_bot_room_idx` so duplicate
    /// spawns for the same bot in one room are never launched concurrently.
    active_slots: Arc<Mutex<BTreeSet<(String, String)>>>,
    /// Active per-run cancellation handles so timeouts, API cancellations, and
    /// server shutdown actively stop in-flight harness/worker tasks.
    active_cancels: Arc<Mutex<BTreeMap<String, ActiveRunCancelEntry>>>,
    /// Wakeup signal allowing callers to notify an active drain loop when new
    /// turns or approvals arrive.
    wakeup: Arc<Notify>,
}

impl TurnScheduler {
    pub fn new(
        store: TurnStore,
        revocation_bus: Arc<RevocationBus>,
        executor: Arc<dyn ScheduledBotExecutor>,
    ) -> Self {
        Self {
            store,
            revocation_bus,
            executor,
            authority_resolver: Arc::new(DefaultBotRunAuthorityResolver),
            clock: Arc::new(SystemSchedulerClock),
            config: SchedulerConfig::default(),
            active_slots: Arc::new(Mutex::new(BTreeSet::new())),
            active_cancels: Arc::new(Mutex::new(BTreeMap::new())),
            wakeup: Arc::new(Notify::new()),
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn SchedulerClock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_authority_resolver(mut self, resolver: Arc<dyn BotRunAuthorityResolver>) -> Self {
        self.authority_resolver = resolver;
        self
    }

    pub fn with_config(mut self, config: SchedulerConfig) -> Self {
        self.config = config;
        self
    }

    pub fn store(&self) -> &TurnStore {
        &self.store
    }

    pub fn revocation_bus(&self) -> &Arc<RevocationBus> {
        &self.revocation_bus
    }

    pub fn clock(&self) -> &Arc<dyn SchedulerClock> {
        &self.clock
    }

    /// Wakes any active `drive_all` / `drive_room` loop so newly committed
    /// messages or turns dispatch immediately for idle bots and other rooms.
    pub fn notify_work(&self) {
        self.wakeup.notify_one();
    }

    /// Returns a shared wakeup handle that wakes both idle scheduler loops and
    /// active `drive_all`/`drive_room` drains when new work is committed.
    pub fn wakeup_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.wakeup)
    }

    /// Actively signals cancellation for an in-flight `run_id`, returning
    /// `true` if a live run handle was registered and signalled.
    pub fn cancel_run(&self, run_id: &str, reason: impl Into<String>) -> bool {
        let entry = self
            .active_cancels
            .lock()
            .ok()
            .and_then(|guard| guard.get(run_id).cloned());
        if let Some(active) = entry {
            active.worker_cancel.cancel();
            active.cancel_handle.cancel(reason);
            true
        } else {
            false
        }
    }

    /// Actively signals cancellation for all in-flight runs belonging to
    /// `turn_id`, returning the signalled `run_id`s.
    pub fn cancel_turn(&self, turn_id: &str, reason: impl Into<String>) -> Vec<String> {
        let reason_str = reason.into();
        let matched: Vec<(String, ActiveRunCancelEntry)> = self
            .active_cancels
            .lock()
            .map(|guard| {
                guard
                    .iter()
                    .filter(|(_, entry)| entry.turn_id == turn_id)
                    .map(|(run_id, entry)| (run_id.clone(), entry.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut signalled = Vec::with_capacity(matched.len());
        for (run_id, entry) in matched {
            entry.worker_cancel.cancel();
            entry.cancel_handle.cancel(reason_str.clone());
            signalled.push(run_id);
        }
        signalled
    }

    /// Actively signals cancellation for every currently active run in this
    /// scheduler (used on server shutdown), returning the signalled `run_id`s.
    pub fn cancel_all_active(&self, reason: impl Into<String>) -> Vec<String> {
        let reason_str = reason.into();
        let entries: Vec<(String, ActiveRunCancelEntry)> = self
            .active_cancels
            .lock()
            .map(|guard| {
                guard
                    .iter()
                    .map(|(run_id, entry)| (run_id.clone(), entry.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut signalled = Vec::with_capacity(entries.len());
        for (run_id, entry) in entries {
            entry.worker_cancel.cancel();
            entry.cancel_handle.cancel(reason_str.clone());
            signalled.push(run_id);
        }
        signalled
    }

    /// Drives all queued and active turns across all rooms concurrently until
    /// every dispatchable run completes and all ready turns settle.
    ///
    /// Guarantees:
    /// - At most one active run (`running` or `awaiting_approval`) per
    ///   `(room_id, bot_principal_id)` at any time.
    /// - Other bots in the same room and the same bot in other rooms run
    ///   concurrently.
    /// - Overlapping requests for the same bot in one room drain in strict FIFO
    ///   filing order.
    /// - Coordinator synthesis runs only after planned contributors settle and
    ///   never fabricates a verdict when zero usable contributions remain.
    pub async fn drive_all(&self) -> Result<SchedulerDrainReport, SchedulerError> {
        self.drive_filtered(None).await
    }

    /// Drives all queued and active turns in a single room until idle.
    pub async fn drive_room(
        &self,
        room_id: &RoomId,
    ) -> Result<SchedulerDrainReport, SchedulerError> {
        self.drive_filtered(Some(room_id)).await
    }

    /// Drives one specific turn to settlement (also advancing any earlier FIFO
    /// turns queued ahead of its bots in the same room so per-bot FIFO order is
    /// strictly preserved).
    pub async fn drive_turn(
        &self,
        room_id: &RoomId,
        turn_id: &str,
    ) -> Result<RoomTurnRecord, SchedulerError> {
        self.drive_room(room_id).await?;
        let now = self.clock.now_rfc3339();
        let snap = self
            .store
            .get_scheduler_turn(room_id, turn_id, &now)
            .await?;
        Ok(snap.turn)
    }

    async fn drive_filtered(
        &self,
        room_filter: Option<&RoomId>,
    ) -> Result<SchedulerDrainReport, SchedulerError> {
        let mut join_set: JoinSet<Result<RunTaskSummary, SchedulerError>> = JoinSet::new();
        let mut in_flight_tasks: BTreeMap<tokio::task::Id, (RoomId, String, String)> =
            BTreeMap::new();
        let mut executed_run_ids = Vec::new();
        let mut settled_turn_ids = BTreeSet::new();
        let mut first_error: Option<SchedulerError> = None;

        loop {
            if first_error.is_none() {
                // 1. Check active turns that may already have all planned runs terminal
                //    (e.g. enqueue coordinator synthesis or settle immediately).
                if let Err(err) = self
                    .advance_ready_turns(room_filter, &mut settled_turn_ids)
                    .await
                {
                    first_error = Some(err);
                }
            }

            let spawned_now = if first_error.is_none() {
                // 2. Dispatch FIFO-head runs for every idle `(room_id, bot_principal_id)`
                //    whose run is eligible to execute now.
                match self
                    .dispatch_eligible_heads(
                        room_filter,
                        &mut join_set,
                        &mut in_flight_tasks,
                        &mut settled_turn_ids,
                    )
                    .await
                {
                    Ok(count) => count,
                    Err(err) => {
                        first_error = Some(err);
                        0
                    }
                }
            } else {
                0
            };

            if join_set.is_empty() {
                if let Some(err) = first_error {
                    return Err(err);
                }
                if spawned_now == 0 {
                    // One final check in case terminating an unauthorized head run
                    // unblocked a coordinator or another FIFO entry.
                    let had_progress = self
                        .advance_ready_turns(room_filter, &mut settled_turn_ids)
                        .await?;
                    if had_progress {
                        continue;
                    }
                    break;
                }
                continue;
            }

            // Always drain all remaining in-flight tasks before returning any error so
            // sibling bot runs finish cleanly instead of being aborted mid-flight with
            // wedged SQLite `running`/`awaiting_approval` rows.
            let join_outcome = if first_error.is_none() {
                tokio::select! {
                    maybe_result = join_set.join_next_with_id() => maybe_result,
                    _ = self.wakeup.notified() => None,
                }
            } else {
                join_set.join_next_with_id().await
            };

            if let Some(outcome) = join_outcome {
                match outcome {
                    Ok((task_id, Ok(summary))) => {
                        in_flight_tasks.remove(&task_id);
                        if summary.executed {
                            executed_run_ids.push(summary.run_id);
                        }
                        if let Err(err) = self
                            .advance_turn_after_run(
                                &summary.room_id,
                                &summary.turn_id,
                                &mut settled_turn_ids,
                            )
                            .await
                        {
                            first_error.get_or_insert(err);
                        }
                    }
                    Ok((task_id, Err(err))) => {
                        if let Some((room_id, turn_id, run_id)) = in_flight_tasks.remove(&task_id) {
                            let _ = self
                                .terminate_queued_run_on_denial(
                                    &room_id,
                                    &run_id,
                                    RoomBotRunStatus::Failed,
                                    MissingContributionReason::Failed,
                                    format!("bot run terminated after scheduler error: {err}"),
                                )
                                .await;
                            let _ = self
                                .advance_turn_after_run(&room_id, &turn_id, &mut settled_turn_ids)
                                .await;
                        }
                        first_error.get_or_insert(err);
                    }
                    Err(join_err) => {
                        let task_id = join_err.id();
                        if let Some((room_id, turn_id, run_id)) = in_flight_tasks.remove(&task_id) {
                            let _ = self
                                .terminate_queued_run_on_denial(
                                    &room_id,
                                    &run_id,
                                    RoomBotRunStatus::Failed,
                                    MissingContributionReason::Failed,
                                    format!("bot worker panicked: {join_err}"),
                                )
                                .await;
                            let _ = self
                                .advance_turn_after_run(&room_id, &turn_id, &mut settled_turn_ids)
                                .await;
                        }
                        first_error.get_or_insert(SchedulerError::TaskJoin(join_err.to_string()));
                    }
                }
            }
        }

        Ok(SchedulerDrainReport {
            executed_run_ids,
            settled_turn_ids: settled_turn_ids.into_iter().collect(),
        })
    }

    async fn dispatch_eligible_heads(
        &self,
        room_filter: Option<&RoomId>,
        join_set: &mut JoinSet<Result<RunTaskSummary, SchedulerError>>,
        in_flight_tasks: &mut BTreeMap<tokio::task::Id, (RoomId, String, String)>,
        settled_turn_ids: &mut BTreeSet<String>,
    ) -> Result<usize, SchedulerError> {
        let heads = self.store.list_fifo_head_queued_runs(room_filter).await?;
        let mut spawned = 0usize;

        for head in heads {
            let slot_key = (head.room_id.clone(), head.bot_principal_id.clone());
            if self.is_slot_occupied(&slot_key) {
                continue;
            }

            let room_id = RoomId::parse(&head.room_id)
                .map_err(|_| TurnStoreError::CorruptData("invalid queued run room_id"))?;
            let now = self.clock.now_rfc3339();
            let snap = match self
                .store
                .get_scheduler_turn(&room_id, &head.turn_id, &now)
                .await
            {
                Ok(s) => s,
                Err(TurnStoreError::RoomExpired) => {
                    self.terminate_queued_run_on_denial(
                        &room_id,
                        &head.run_id,
                        RoomBotRunStatus::Cancelled,
                        MissingContributionReason::Cancelled,
                        "temporary room has expired".to_owned(),
                    )
                    .await?;
                    self.advance_turn_after_run(&room_id, &head.turn_id, settled_turn_ids)
                        .await?;
                    continue;
                }
                Err(err) => return Err(err.into()),
            };

            let is_coord_synth = is_deferred_coordinator_run(&snap, &head.bot_principal_id);
            if is_coord_synth {
                let non_coord_runs: Vec<&BotRunRecord> = snap
                    .turn
                    .runs
                    .iter()
                    .filter(|r| r.bot_principal_id != head.bot_principal_id)
                    .collect();
                let all_non_coord_terminal = non_coord_runs.iter().all(|r| {
                    RoomBotRunStatus::parse(&r.status).is_some_and(RoomBotRunStatus::is_terminal)
                });
                if !all_non_coord_terminal {
                    // R014: Coordinator synthesis MUST wait until all planned
                    // contributors settle.
                    continue;
                }
                let usable_contributors = non_coord_runs
                    .iter()
                    .filter(|r| {
                        r.status == RoomBotRunStatus::Completed.as_str()
                            && r.contribution_id.is_some()
                    })
                    .count();
                if usable_contributors == 0 {
                    // AC3: Zero usable contributions -> do NOT fabricate a verdict!
                    self.terminate_queued_run_on_denial(
                        &room_id,
                        &head.run_id,
                        RoomBotRunStatus::Failed,
                        MissingContributionReason::Failed,
                        "zero usable contributor responses remained; coordinator synthesis withheld"
                            .to_owned(),
                    )
                    .await?;
                    self.advance_turn_after_run(&room_id, &head.turn_id, settled_turn_ids)
                        .await?;
                    continue;
                }
            }

            if !self.try_acquire_slot(slot_key.clone()) {
                continue;
            }

            let scheduler = self.clone();
            let run_id = head.run_id.clone();
            let turn_id = head.turn_id.clone();
            let exec_gen = head.execution_generation;
            let meta_room_id = room_id.clone();
            let meta_turn_id = turn_id.clone();
            let meta_run_id = run_id.clone();

            let abort_handle = join_set.spawn(async move {
                let _slot_guard = SlotGuard {
                    slots: Arc::clone(&scheduler.active_slots),
                    key: slot_key,
                };
                scheduler
                    .execute_single_run(room_id, turn_id, run_id, exec_gen, is_coord_synth)
                    .await
            });
            in_flight_tasks.insert(abort_handle.id(), (meta_room_id, meta_turn_id, meta_run_id));
            spawned += 1;
        }

        Ok(spawned)
    }

    async fn execute_single_run(
        &self,
        room_id: RoomId,
        turn_id: String,
        run_id: String,
        expected_generation: u64,
        is_coordinator_synthesis: bool,
    ) -> Result<RunTaskSummary, SchedulerError> {
        let start_now_dt = self.clock.now_utc();
        let start_now = start_now_dt.to_rfc3339_opts(SecondsFormat::Secs, true);
        let enqueued_epoch = self.revocation_bus.epoch();

        let pre_snap = self
            .store
            .get_scheduler_turn(&room_id, &turn_id, &start_now)
            .await?;
        let Some(queued_run) = pre_snap
            .turn
            .runs
            .iter()
            .find(|r| r.run_id == run_id)
            .cloned()
        else {
            return Ok(RunTaskSummary {
                room_id,
                turn_id,
                run_id,
                executed: false,
            });
        };

        let pre_disclosure = self
            .authority_resolver
            .pre_execution_disclosure(&room_id, &queued_run);

        // 1. Pre-execution authorization check via RevocationBus BEFORE claiming
        //    execution so revoked principals/bindings/members never start.
        let base_work_auth = self.authority_resolver.work_authorization(
            &room_id,
            &pre_snap.turn,
            &queued_run,
            enqueued_epoch,
        );
        if let Err(denial) = self
            .revocation_bus
            .reauthorize_pre_execution(&base_work_auth, start_now_dt)
        {
            let (term_status, reason, detail) = classify_reauthorization_denial(&denial);
            self.terminate_queued_run_on_denial(&room_id, &run_id, term_status, reason, detail)
                .await?;
            return Ok(RunTaskSummary {
                room_id,
                turn_id,
                run_id,
                executed: false,
            });
        }

        // 2. Durable start_run transition (`queued -> running`) enforcing room
        //    status, active membership, disclosure, per-bot room serialization
        //    and FIFO ordering.
        let started = match self
            .store
            .start_run(StartRunCommand {
                room_id: room_id.clone(),
                run_id: run_id.clone(),
                expected_execution_generation: Some(expected_generation),
                disclosure: pre_disclosure,
                now: start_now.clone(),
            })
            .await
        {
            Ok(receipt) => receipt,
            Err(TurnStoreError::AuthorizationDenied { reason, detail }) => {
                let status = if reason == MissingContributionReason::Cancelled {
                    RoomBotRunStatus::Cancelled
                } else {
                    RoomBotRunStatus::Failed
                };
                self.terminate_queued_run_on_denial(&room_id, &run_id, status, reason, detail)
                    .await?;
                return Ok(RunTaskSummary {
                    room_id,
                    turn_id,
                    run_id,
                    executed: false,
                });
            }
            Err(TurnStoreError::BotBusyInRoom { .. })
            | Err(TurnStoreError::OutOfFifoOrder { .. })
            | Err(TurnStoreError::StaleExecutionGeneration { .. })
            | Err(TurnStoreError::IllegalStateTransition { .. }) => {
                return Ok(RunTaskSummary {
                    room_id,
                    turn_id,
                    run_id,
                    executed: false,
                });
            }
            Err(err) => return Err(err.into()),
        };

        let bot_pid = PrincipalId::parse(&started.run.bot_principal_id)
            .map_err(|_| TurnStoreError::CorruptData("invalid bot_principal_id"))?;
        let initiator_pid = PrincipalId::parse(&started.turn.initiator_principal_id)
            .map_err(|_| TurnStoreError::CorruptData("invalid initiator_principal_id"))?;

        // 3. Assemble strictly isolated context for THIS bot at the turn's exact
        //    frozen `input_cutoff_seq` (no private context shared across siblings).
        let bounded_room_context = match self
            .store
            .load_bot_context_at_cutoff(
                &bot_pid,
                &room_id,
                started.run.input_cutoff_seq,
                &start_now,
            )
            .await
        {
            Ok(ctx) => ctx,
            Err(TurnStoreError::AuthorizationDenied { reason, detail }) => {
                self.terminate_active_run_safely(
                    &room_id,
                    &run_id,
                    started.run.execution_generation,
                    RoomBotRunStatus::Failed,
                    reason,
                    detail,
                    0,
                    0,
                    0,
                )
                .await?;
                return Ok(RunTaskSummary {
                    room_id,
                    turn_id,
                    run_id,
                    executed: false,
                });
            }
            Err(TurnStoreError::RoomExpired) => {
                self.terminate_active_run_safely(
                    &room_id,
                    &run_id,
                    started.run.execution_generation,
                    RoomBotRunStatus::Cancelled,
                    MissingContributionReason::Cancelled,
                    "temporary room expired before context assembly".to_owned(),
                    0,
                    0,
                    0,
                )
                .await?;
                return Ok(RunTaskSummary {
                    room_id,
                    turn_id,
                    run_id,
                    executed: false,
                });
            }
            Err(err) => return Err(err.into()),
        };

        // Only coordinator synthesis receives settled contributor replies and
        // missing-voice summaries; parallel contributor runs never see each other.
        let (settled_contributor_replies, missing_contributors) = if is_coordinator_synthesis {
            let replies = self
                .store
                .list_turn_contributions(&room_id, &turn_id)
                .await?;
            let missing = collect_missing_contributors_for_synthesis(
                &started.turn,
                &started.run.bot_principal_id,
            );
            (replies, missing)
        } else {
            (Vec::new(), Vec::new())
        };

        let isolated_bot_private_note = self
            .authority_resolver
            .isolated_private_note(&room_id, &bot_pid, &run_id);

        let run_timeout_seconds = started.turn.budget_usage.run_timeout_seconds;
        let run_ctx = IsolatedRunContext {
            turn_id: turn_id.clone(),
            run_id: run_id.clone(),
            room_id: room_id.clone(),
            bot_principal_id: bot_pid,
            bot_display_name: started.run.bot_display_name.clone(),
            initiator_principal_id: initiator_pid,
            trigger_contribution_id: started.turn.trigger_contribution_id.clone(),
            root_contribution_id: started.turn.root_contribution_id.clone(),
            input_cutoff_seq: started.run.input_cutoff_seq,
            policy_revision: started.turn.policy_revision,
            roster_revision: started.turn.roster_revision,
            mandate_version_id: started.turn.mandate_version_id.clone(),
            execution_generation: started.run.execution_generation,
            run_timeout_seconds,
            started_at: start_now.clone(),
            is_coordinator_synthesis,
            bounded_room_context,
            settled_contributor_replies,
            missing_contributors,
            isolated_bot_private_note,
        };

        let (cancel_handle, cancel_token) = cancel_pair();
        let worker_cancel = WorkerCancellationToken::new();
        if let Ok(mut guard) = self.active_cancels.lock() {
            guard.insert(
                run_id.clone(),
                ActiveRunCancelEntry {
                    turn_id: turn_id.clone(),
                    cancel_handle: cancel_handle.clone(),
                    worker_cancel: worker_cancel.clone(),
                },
            );
        }
        let mut cancel_guard = ActiveCancelGuard {
            cancels: Arc::clone(&self.active_cancels),
            run_id: run_id.clone(),
            cancel_handle: cancel_handle.clone(),
            worker_cancel: worker_cancel.clone(),
            completed: false,
        };

        let lifecycle = RunLifecycleHandle {
            store: self.store.clone(),
            clock: Arc::clone(&self.clock),
            room_id: room_id.clone(),
            run_id: run_id.clone(),
            execution_generation: started.run.execution_generation,
            cancel_handle: cancel_handle.clone(),
            cancel_token: cancel_token.clone(),
            worker_cancel: worker_cancel.clone(),
        };

        // 4. Execute under bounded wall-clock timeout (turn's `run_timeout_seconds`,
        //    60s default per D007, or explicit test override), actively cancelling
        //    the in-flight harness/worker tokens on timeout or external cancellation.
        let effective_timeout = self
            .config
            .wall_timeout_override
            .unwrap_or_else(|| Duration::from_secs(run_timeout_seconds));
        let wall_start = Instant::now();
        let mut wall_timeout_fired = false;
        let outcome = {
            let mut exec_fut = self.executor.execute(run_ctx, lifecycle);
            let mut external_cancel = cancel_token.clone();
            tokio::select! {
                biased;
                outcome = &mut exec_fut => outcome,
                _ = tokio::time::sleep(effective_timeout) => {
                    wall_timeout_fired = true;
                    let detail = match self.config.wall_timeout_override {
                        Some(override_dur) => format!(
                            "bot run exceeded {}ms execution timeout",
                            override_dur.as_millis()
                        ),
                        None => format!(
                            "bot run exceeded {}s execution timeout",
                            run_timeout_seconds
                        ),
                    };
                    // Synchronously cancel any linked harness handles and isolated
                    // workers BEFORE dropping `exec_fut`, then allow a brief bounded
                    // drain window so cooperative executors release leases cleanly.
                    cancel_handle.cancel(detail.clone());
                    worker_cancel.cancel();
                    let _ = tokio::time::timeout(Duration::from_millis(150), &mut exec_fut).await;
                    BotExecutionOutcome::TimedOut { detail }
                }
                reason = external_cancel.cancelled() => {
                    worker_cancel.cancel();
                    // Allow cooperative executors a brief bounded window to release
                    // resources cleanly before dropping the future.
                    match tokio::time::timeout(Duration::from_millis(250), &mut exec_fut).await {
                        Ok(BotExecutionOutcome::Cancelled { detail }) => {
                            BotExecutionOutcome::Cancelled { detail }
                        }
                        Ok(_) | Err(_) => BotExecutionOutcome::Cancelled { detail: reason },
                    }
                }
            }
        };
        cancel_guard.completed = true;
        drop(cancel_guard);

        let wall_elapsed_ms = u64::try_from(wall_start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let finish_now_dt = self.clock.now_utc();
        let finish_now = finish_now_dt.to_rfc3339_opts(SecondsFormat::Secs, true);
        let logical_elapsed_ms = elapsed_millis_between(&start_now, &finish_now).unwrap_or(0);

        match outcome {
            BotExecutionOutcome::Publish(mut draft) => {
                // 5a-0. Never publish a contribution if cancellation fired
                //       concurrently before commit.
                if cancel_handle.is_cancelled() || worker_cancel.is_cancelled() {
                    let detail = cancel_handle
                        .reason()
                        .unwrap_or_else(|| "run cancelled before publication".to_owned());
                    self.terminate_active_run_safely(
                        &room_id,
                        &run_id,
                        started.run.execution_generation,
                        RoomBotRunStatus::Cancelled,
                        MissingContributionReason::Cancelled,
                        detail,
                        draft.tool_calls_used,
                        draft.tokens_used,
                        logical_elapsed_ms,
                    )
                    .await?;
                    return Ok(RunTaskSummary {
                        room_id,
                        turn_id,
                        run_id,
                        executed: true,
                    });
                }

                // 5a. Enforce logical timeout against recorded `run_timeout_seconds`
                //     so manual/deterministic clocks enforce the exact D007 60s bound.
                if is_run_timed_out(&start_now, &finish_now, run_timeout_seconds)? {
                    let detail = format!(
                        "bot run exceeded {}s execution timeout",
                        run_timeout_seconds
                    );
                    cancel_handle.cancel(detail.clone());
                    worker_cancel.cancel();
                    self.terminate_active_run_safely(
                        &room_id,
                        &run_id,
                        started.run.execution_generation,
                        RoomBotRunStatus::TimedOut,
                        MissingContributionReason::TimedOut,
                        detail,
                        draft.tool_calls_used,
                        draft.tokens_used,
                        logical_elapsed_ms.max(run_timeout_seconds.saturating_mul(1_000)),
                    )
                    .await?;
                    return Ok(RunTaskSummary {
                        room_id,
                        turn_id,
                        run_id,
                        executed: true,
                    });
                }

                // 5b. Pre-publication reauthorization via RevocationBus (PreDelivery +
                //     PrePersistence) incorporating any disclosure binding on the draft.
                let mut pub_work_auth = base_work_auth;
                if let Some(disclosure_id) = draft.required_disclosure_id.as_ref() {
                    pub_work_auth.disclosure_id = Some(disclosure_id.clone());
                    pub_work_auth.expected_content_sha256 = Some(compute_sha256_hex(&draft.body));
                    pub_work_auth.expected_audience_scope = draft.required_disclosure_audience;
                }
                if let Err(denial) = self
                    .revocation_bus
                    .reauthorize_pre_delivery(&pub_work_auth, finish_now_dt)
                    .and_then(|_| {
                        self.revocation_bus
                            .reauthorize_pre_persistence(&pub_work_auth, finish_now_dt)
                    })
                {
                    let (term_status, reason, detail) = classify_reauthorization_denial(&denial);
                    self.terminate_active_run_safely(
                        &room_id,
                        &run_id,
                        started.run.execution_generation,
                        term_status,
                        reason,
                        detail,
                        draft.tool_calls_used,
                        draft.tokens_used,
                        logical_elapsed_ms,
                    )
                    .await?;
                    return Ok(RunTaskSummary {
                        room_id,
                        turn_id,
                        run_id,
                        executed: true,
                    });
                }

                // Ensure coordinator synthesis contributions are tagged `synthesis`.
                if is_coordinator_synthesis {
                    draft.kind = BotContributionKind::Synthesis;
                }

                let disclosure_check =
                    draft
                        .required_disclosure_id
                        .as_ref()
                        .map(|did| DisclosureCheckRequirement {
                            disclosure_id: did.clone(),
                            expected_content_sha256: Some(compute_sha256_hex(&draft.body)),
                            expected_audience_scope: draft
                                .required_disclosure_audience
                                .map(|a| a.as_str().to_owned()),
                        });

                // 5c. Atomic SQLite pre-publication recheck + message commit + run completion.
                match self
                    .store
                    .complete_run_and_publish(CompleteRunAndPublishCommand {
                        room_id: room_id.clone(),
                        run_id: run_id.clone(),
                        expected_execution_generation: started.run.execution_generation,
                        kind: draft.kind,
                        title: draft.title,
                        summary: draft.summary,
                        body: draft.body,
                        stance: draft.stance,
                        dissent: draft.dissent,
                        evidence_ids: draft.evidence_ids,
                        linked_contribution_ids: draft.linked_contribution_ids,
                        latency_ms: draft.latency_ms.or(Some(logical_elapsed_ms)),
                        latency_display: draft.latency_display,
                        query: draft.query,
                        tool_calls_used: draft.tool_calls_used,
                        tokens_used: draft.tokens_used,
                        elapsed_ms: logical_elapsed_ms,
                        requires_private_disclosure: draft.requires_private_disclosure,
                        disclosure: disclosure_check,
                        now: finish_now,
                    })
                    .await
                {
                    Ok(_) => {}
                    Err(TurnStoreError::StaleExecutionGeneration { .. })
                    | Err(TurnStoreError::IllegalStateTransition { .. }) => {
                        // Run was cancelled/invalidated concurrently; late result
                        // was safely rejected without mutating the transcript.
                    }
                    Err(TurnStoreError::AuthorizationDenied { reason, detail }) => {
                        let status = if reason == MissingContributionReason::Cancelled {
                            RoomBotRunStatus::Cancelled
                        } else {
                            RoomBotRunStatus::Failed
                        };
                        self.terminate_active_run_safely(
                            &room_id,
                            &run_id,
                            started.run.execution_generation,
                            status,
                            reason,
                            detail,
                            draft.tool_calls_used,
                            draft.tokens_used,
                            logical_elapsed_ms,
                        )
                        .await?;
                    }
                    Err(TurnStoreError::Conflict {
                        code: RoomConflictCode::BudgetExceeded,
                        detail,
                    }) => {
                        self.terminate_active_run_safely(
                            &room_id,
                            &run_id,
                            started.run.execution_generation,
                            RoomBotRunStatus::Failed,
                            MissingContributionReason::BudgetExceeded,
                            detail,
                            draft.tool_calls_used,
                            draft.tokens_used,
                            logical_elapsed_ms,
                        )
                        .await?;
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            BotExecutionOutcome::Failed {
                reason,
                detail,
                tool_calls_used,
                tokens_used,
            } => {
                self.terminate_active_run_safely(
                    &room_id,
                    &run_id,
                    started.run.execution_generation,
                    RoomBotRunStatus::Failed,
                    reason,
                    detail,
                    tool_calls_used,
                    tokens_used,
                    logical_elapsed_ms,
                )
                .await?;
            }
            BotExecutionOutcome::TimedOut { detail } => {
                let recorded_elapsed_ms = if wall_timeout_fired {
                    if let Some(override_dur) = self.config.wall_timeout_override {
                        let override_ms =
                            u64::try_from(override_dur.as_millis()).unwrap_or(u64::MAX);
                        logical_elapsed_ms.max(wall_elapsed_ms).max(override_ms)
                    } else {
                        logical_elapsed_ms
                            .max(wall_elapsed_ms)
                            .max(run_timeout_seconds.saturating_mul(1_000))
                    }
                } else {
                    logical_elapsed_ms.max(wall_elapsed_ms)
                };
                self.terminate_active_run_safely(
                    &room_id,
                    &run_id,
                    started.run.execution_generation,
                    RoomBotRunStatus::TimedOut,
                    MissingContributionReason::TimedOut,
                    detail,
                    0,
                    0,
                    recorded_elapsed_ms,
                )
                .await?;
            }
            BotExecutionOutcome::Cancelled { detail } => {
                self.terminate_active_run_safely(
                    &room_id,
                    &run_id,
                    started.run.execution_generation,
                    RoomBotRunStatus::Cancelled,
                    MissingContributionReason::Cancelled,
                    detail,
                    0,
                    0,
                    logical_elapsed_ms,
                )
                .await?;
            }
        }

        Ok(RunTaskSummary {
            room_id,
            turn_id,
            run_id,
            executed: true,
        })
    }

    async fn advance_ready_turns(
        &self,
        room_filter: Option<&RoomId>,
        settled_turn_ids: &mut BTreeSet<String>,
    ) -> Result<bool, SchedulerError> {
        let active_turns = self.store.list_active_turn_ids(room_filter).await?;
        let mut progressed = false;
        for (room_id, turn_id) in active_turns {
            if self
                .advance_turn_after_run(&room_id, &turn_id, settled_turn_ids)
                .await?
            {
                progressed = true;
            }
        }
        Ok(progressed)
    }

    /// Evaluates whether `turn_id` should now enqueue an automatic coordinator
    /// synthesis run or settle to its terminal state (`complete`, `partial`,
    /// `failed`, or `cancelled`). Returns `true` if state progressed.
    async fn advance_turn_after_run(
        &self,
        room_id: &RoomId,
        turn_id: &str,
        settled_turn_ids: &mut BTreeSet<String>,
    ) -> Result<bool, SchedulerError> {
        let now = self.clock.now_rfc3339();
        let snap = match self.store.get_scheduler_turn(room_id, turn_id, &now).await {
            Ok(s) => s,
            Err(TurnStoreError::RoomExpired) | Err(TurnStoreError::NotFound) => return Ok(false),
            Err(err) => return Err(err.into()),
        };

        let turn_status = RoomTurnStatus::parse(&snap.turn.status)
            .ok_or(TurnStoreError::CorruptData("invalid turn status"))?;
        if turn_status.is_terminal() {
            return Ok(false);
        }

        let all_runs_terminal =
            snap.turn.runs.iter().all(|r| {
                RoomBotRunStatus::parse(&r.status).is_some_and(RoomBotRunStatus::is_terminal)
            });
        if !all_runs_terminal {
            return Ok(false);
        }

        // Check whether an automatic coordinator synthesis run should be enqueued
        // now that all planned contributors have settled.
        if self.config.coordinator_synthesis_policy
            == CoordinatorSynthesisPolicy::AutoWhenCoordinatorConfigured
        {
            if let Some(coord_id) = snap.coordinator_principal_id.as_ref() {
                if snap.turn.coordinator_synthesis_contribution_id.is_none()
                    && !snap
                        .turn
                        .runs
                        .iter()
                        .any(|r| r.bot_principal_id == coord_id.as_str())
                {
                    let usable_contributions = snap
                        .turn
                        .runs
                        .iter()
                        .filter(|r| {
                            r.status == RoomBotRunStatus::Completed.as_str()
                                && r.contribution_id.is_some()
                        })
                        .count();
                    // Only synthesize when >= 1 usable contribution remains; when zero
                    // usable contributions remain, proceed directly to `failed`/`cancelled`
                    // settlement without fabricating a verdict (AC3).
                    if usable_contributions > 0
                        && snap.turn.budget_usage.runs_used < snap.turn.budget_usage.max_runs
                    {
                        match self
                            .store
                            .enqueue_coordinator_synthesis_run(EnqueueCoordinatorSynthesisCommand {
                                room_id: room_id.clone(),
                                turn_id: turn_id.to_owned(),
                                coordinator_principal_id: coord_id.clone(),
                                now: now.clone(),
                            })
                            .await
                        {
                            Ok(_)
                            | Err(TurnStoreError::Conflict {
                                code: RoomConflictCode::StaleRevision,
                                ..
                            }) => return Ok(true),
                            Err(TurnStoreError::IllegalStateTransition { .. }) => {
                                // Turn already settled to a terminal state on a concurrent drain.
                                return Ok(false);
                            }
                            Err(TurnStoreError::AuthorizationDenied { .. })
                            | Err(TurnStoreError::Conflict {
                                code: RoomConflictCode::BudgetExceeded,
                                ..
                            }) => {
                                // Coordinator is unavailable/removed or budget capped;
                                // proceed to settle the turn with contributor results.
                            }
                            Err(err) => return Err(err.into()),
                        }
                    }
                }
            }
        }

        // All runs (including any coordinator synthesis run) are terminal -> settle!
        match self
            .store
            .settle_turn(SettleTurnCommand {
                room_id: room_id.clone(),
                turn_id: turn_id.to_owned(),
                now,
            })
            .await
        {
            Ok(settled) => {
                settled_turn_ids.insert(settled.turn_id);
                Ok(true)
            }
            Err(TurnStoreError::Conflict {
                code: RoomConflictCode::StaleRevision,
                ..
            }) => {
                // Another concurrent drain enqueued a run right before settlement;
                // loop again so the newly enqueued work can be dispatched.
                Ok(true)
            }
            Err(err) => Err(err.into()),
        }
    }

    async fn terminate_queued_run_on_denial(
        &self,
        room_id: &RoomId,
        run_id: &str,
        status: RoomBotRunStatus,
        reason: MissingContributionReason,
        detail: String,
    ) -> Result<(), SchedulerError> {
        let now = self.clock.now_rfc3339();
        match self
            .store
            .terminate_run(TerminateRunCommand {
                room_id: room_id.clone(),
                run_id: run_id.to_owned(),
                expected_execution_generation: None,
                terminal_status: status,
                reason,
                detail,
                tool_calls_used: 0,
                tokens_used: 0,
                elapsed_ms: 0,
                now,
            })
            .await
        {
            Ok(_)
            | Err(TurnStoreError::IllegalStateTransition { .. })
            | Err(TurnStoreError::StaleExecutionGeneration { .. }) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn terminate_active_run_safely(
        &self,
        room_id: &RoomId,
        run_id: &str,
        expected_generation: u64,
        status: RoomBotRunStatus,
        reason: MissingContributionReason,
        detail: String,
        tool_calls_used: u32,
        tokens_used: u64,
        elapsed_ms: u64,
    ) -> Result<(), SchedulerError> {
        let now = self.clock.now_rfc3339();
        match self
            .store
            .terminate_run(TerminateRunCommand {
                room_id: room_id.clone(),
                run_id: run_id.to_owned(),
                expected_execution_generation: Some(expected_generation),
                terminal_status: status,
                reason,
                detail,
                tool_calls_used,
                tokens_used,
                elapsed_ms,
                now,
            })
            .await
        {
            Ok(_)
            | Err(TurnStoreError::StaleExecutionGeneration { .. })
            | Err(TurnStoreError::IllegalStateTransition { .. }) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    fn is_slot_occupied(&self, key: &(String, String)) -> bool {
        self.active_slots
            .lock()
            .map(|guard| guard.contains(key))
            .unwrap_or(false)
    }

    fn try_acquire_slot(&self, key: (String, String)) -> bool {
        self.active_slots
            .lock()
            .map(|mut guard| guard.insert(key))
            .unwrap_or(false)
    }
}

struct SlotGuard {
    slots: Arc<Mutex<BTreeSet<(String, String)>>>,
    key: (String, String),
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.slots.lock() {
            guard.remove(&self.key);
        }
    }
}

struct ActiveCancelGuard {
    cancels: Arc<Mutex<BTreeMap<String, ActiveRunCancelEntry>>>,
    run_id: String,
    cancel_handle: HarnessCancelHandle,
    worker_cancel: WorkerCancellationToken,
    completed: bool,
}

impl Drop for ActiveCancelGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.worker_cancel.cancel();
            self.cancel_handle.cancel("scheduler_task_dropped");
        }
        if let Ok(mut guard) = self.cancels.lock() {
            guard.remove(&self.run_id);
        }
    }
}

struct RunTaskSummary {
    room_id: RoomId,
    turn_id: String,
    run_id: String,
    executed: bool,
}

// ============================================================================
// Pure helper functions
// ============================================================================

/// True when `bot_principal_id` is the room's configured coordinator AND the
/// turn has other planned contributors that must settle before coordinator
/// synthesis executes (R014).
fn is_deferred_coordinator_run(snap: &SchedulerTurnSnapshot, bot_principal_id: &str) -> bool {
    let Some(coord_id) = snap.coordinator_principal_id.as_ref() else {
        return false;
    };
    if coord_id.as_str() != bot_principal_id {
        return false;
    }
    snap.turn
        .runs
        .iter()
        .any(|r| r.bot_principal_id != bot_principal_id)
}

fn collect_missing_contributors_for_synthesis(
    turn: &RoomTurnRecord,
    coordinator_principal_id: &str,
) -> Vec<MissingContributionRecord> {
    let mut missing = Vec::new();
    for run in &turn.runs {
        if run.bot_principal_id == coordinator_principal_id {
            continue;
        }
        if run.status == RoomBotRunStatus::Completed.as_str() && run.contribution_id.is_some() {
            continue;
        }
        let status = RoomBotRunStatus::parse(&run.status).unwrap_or(RoomBotRunStatus::Failed);
        let raw_detail = run.failure_reason.as_deref().unwrap_or("").trim();
        let parsed_prefixed = raw_detail.split_once(':').and_then(|(prefix, rest)| {
            MissingContributionReason::parse(prefix.trim()).map(|parsed| (parsed, rest))
        });
        let (reason, detail) = if let Some((parsed, rest)) = parsed_prefixed {
            let text = rest.trim();
            (
                parsed,
                if text.is_empty() {
                    format!("contributor {} did not complete", run.bot_display_name)
                } else {
                    text.to_owned()
                },
            )
        } else {
            let r = match status {
                RoomBotRunStatus::TimedOut => MissingContributionReason::TimedOut,
                RoomBotRunStatus::Cancelled => MissingContributionReason::Cancelled,
                _ => MissingContributionReason::Failed,
            };
            (
                r,
                if raw_detail.is_empty() {
                    format!("contributor {} did not complete", run.bot_display_name)
                } else {
                    raw_detail.to_owned()
                },
            )
        };
        missing.push(MissingContributionRecord {
            principal_id: run.bot_principal_id.clone(),
            display_name: run.bot_display_name.clone(),
            reason: reason.as_str().to_owned(),
            detail,
        });
    }
    missing
}

/// Builds a baseline [`WorkAuthorization`] for `RevocationBus` checks from the
/// turn's initiator, room, acting bot and recorded policy version.
pub fn default_work_authorization(
    room_id: &RoomId,
    turn: &RoomTurnRecord,
    run: &BotRunRecord,
    enqueued_epoch: u64,
) -> WorkAuthorization {
    let owner_principal_id = PrincipalId::parse(&turn.initiator_principal_id)
        .unwrap_or_else(|_| PrincipalId::parse("prn_unknown").expect("valid fallback principal"));
    let acting_bot_id = BotId::parse(&run.bot_principal_id).ok();
    WorkAuthorization {
        operation_id: format!("op_{}", run.run_id),
        owner_principal_id,
        acting_bot_id,
        room_id: Some(room_id.clone()),
        binding_id: None,
        account_ref: None,
        grant_id: None,
        required_scopes: BTreeSet::new(),
        disclosure_id: None,
        expected_content_sha256: None,
        expected_audience_scope: None,
        policy_version: turn.policy_revision.max(1),
        enqueued_epoch,
    }
}

fn classify_reauthorization_denial(
    denial: &ReauthorizationDenied,
) -> (RoomBotRunStatus, MissingContributionReason, String) {
    match &denial.reason {
        RevocationReason::RoomMemberRemoved { principal_id, .. } => (
            RoomBotRunStatus::Failed,
            MissingContributionReason::Removed,
            format!("membership revoked for {principal_id}"),
        ),
        RevocationReason::PrincipalRevoked { principal_id, .. } => (
            RoomBotRunStatus::Failed,
            MissingContributionReason::Removed,
            format!("principal {principal_id} revoked"),
        ),
        RevocationReason::DisclosureNotFound { .. }
        | RevocationReason::DisclosureNotApproved { .. }
        | RevocationReason::DisclosureInvalidated { .. }
        | RevocationReason::DisclosureExpired { .. }
        | RevocationReason::DisclosureContentChanged { .. }
        | RevocationReason::DisclosureAudienceChanged { .. }
        | RevocationReason::DisclosureOwnerMismatch { .. }
        | RevocationReason::ServiceBindingRevoked { .. }
        | RevocationReason::AccountDisconnected { .. }
        | RevocationReason::GrantExpired { .. }
        | RevocationReason::GrantRevoked { .. }
        | RevocationReason::GrantNotFound { .. }
        | RevocationReason::GrantContextMismatch { .. }
        | RevocationReason::ScopeNotGranted { .. }
        | RevocationReason::PolicyVersionSuperseded { .. }
        | RevocationReason::StaleAuthorizationEpoch { .. } => (
            RoomBotRunStatus::Failed,
            MissingContributionReason::ApprovalDenied,
            format!("reauthorization denied at {}", denial.stage.as_str()),
        ),
        _ => (
            RoomBotRunStatus::Failed,
            MissingContributionReason::ApprovalDenied,
            format!("reauthorization failed at {}", denial.stage.as_str()),
        ),
    }
}

/// Computes lowercase 64-char SHA-256 hex digest matching `disclosure_proposals.content_sha256`.
pub fn compute_sha256_hex(content: &str) -> String {
    let digest = Sha256::digest(content.as_bytes());
    let mut out = String::with_capacity(64);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Helper map for configuring deterministic scripted responses per bot or run
/// in tests and synthetic pipelines.
#[derive(Debug, Default)]
pub struct ScriptedBotCatalog {
    per_run: BTreeMap<String, BotExecutionOutcome>,
    per_bot: BTreeMap<String, BotExecutionOutcome>,
}

impl ScriptedBotCatalog {
    pub fn with_run_outcome(
        mut self,
        run_id: impl Into<String>,
        outcome: BotExecutionOutcome,
    ) -> Self {
        self.per_run.insert(run_id.into(), outcome);
        self
    }

    pub fn with_bot_outcome(
        mut self,
        bot_principal_id: impl Into<String>,
        outcome: BotExecutionOutcome,
    ) -> Self {
        self.per_bot.insert(bot_principal_id.into(), outcome);
        self
    }
}

impl ScheduledBotExecutor for ScriptedBotCatalog {
    fn execute(
        &self,
        ctx: IsolatedRunContext,
        _lifecycle: RunLifecycleHandle,
    ) -> BoxedExecutionFuture {
        let outcome = self
            .per_run
            .get(&ctx.run_id)
            .cloned()
            .or_else(|| self.per_bot.get(ctx.bot_principal_id.as_str()).cloned())
            .unwrap_or_else(|| {
                if ctx.is_coordinator_synthesis {
                    let count = ctx.settled_contributor_replies.len();
                    let missing = ctx.missing_contributors.len();
                    BotExecutionOutcome::Publish(BotReplyDraft::synthesis(
                        "Coordinator Synthesis",
                        format!(
                            "Synthesized {count} settled contribution(s) with {missing} missing voice(s)."
                        ),
                    ))
                } else {
                    BotExecutionOutcome::Publish(BotReplyDraft::dispatch(
                        format!("{} Dispatch", ctx.bot_display_name),
                        format!(
                            "{} reviewed room through seq {}.",
                            ctx.bot_display_name, ctx.input_cutoff_seq
                        ),
                    ))
                }
            });
        Box::pin(async move { outcome })
    }
}
