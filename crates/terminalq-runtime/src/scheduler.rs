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

// ============================================================================
// Catalyst Calendar -> Heartbeat Scheduler (PRD-15 R008 / D005 / T1508)
// ============================================================================

pub mod catalyst_heartbeat {
    //! Pure safe-Rust RFC 8536 TZif + POSIX TZ quiet-hours evaluation, room
    //! default policy (D005 / R008), `$0` paid-spend enforcement, upstream
    //! daily budget deferral, and restart-safe deduplication for Catalyst
    //! Heartbeat scheduling.

    use chrono::{DateTime, Datelike, Duration, NaiveDate, SecondsFormat, Timelike, Utc};
    use serde::{Deserialize, Serialize};
    use std::collections::{BTreeMap, BTreeSet};
    use std::fmt;
    use std::fs;
    use std::io::Read;
    use std::path::Path;

    /// Default persisted IANA timezone when unset (`R008` / `D005`).
    pub const DEFAULT_CATALYST_TIMEZONE: &str = "UTC";
    /// Default local quiet-hours start (`22:00`, inclusive).
    pub const DEFAULT_QUIET_HOURS_START: &str = "22:00";
    /// Default local quiet-hours end (`07:00`, exclusive).
    pub const DEFAULT_QUIET_HOURS_END: &str = "07:00";
    /// Default pre-catalyst lead time in hours.
    pub const DEFAULT_CATALYST_LEAD_TIME_HOURS: u16 = 48;
    /// Minimum allowed lead time in hours (`contracts/openapi.yaml`).
    pub const MIN_CATALYST_LEAD_TIME_HOURS: u16 = 1;
    /// Maximum allowed lead time in hours (`contracts/openapi.yaml`).
    pub const MAX_CATALYST_LEAD_TIME_HOURS: u16 = 168;
    /// Default system zoneinfo directory on Linux/Unix.
    pub const DEFAULT_ZONEINFO_DIR: &str = "/usr/share/zoneinfo";
    /// Maximum TZif file size accepted from `/usr/share/zoneinfo` (64 KiB).
    const MAX_TZIF_BYTES: usize = 64 * 1024;

    /// Allowed `$0` local inference & open-government upstream provider aliases.
    const ZERO_SPEND_PROVIDER_ALLOWLIST: &[&str] = &[
        "synthetic",
        "local",
        "anvil",
        "local_anvil",
        "ollama",
        "vllm",
        "llama.cpp",
        "lmstudio",
        "open_government",
        "sec_edgar",
        "bls",
        "fred",
        "byo_calendar",
        "yahoo_finance_public",
    ];

    /// Room Catalyst Heartbeat default enablement policy (`CatalystHeartbeatDefaultPolicy`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CatalystHeartbeatDefaultPolicy {
        AutoEnabledOwnerPrivate,
        OptInShared,
        OptInMigrated,
    }

    impl CatalystHeartbeatDefaultPolicy {
        pub const fn as_str(self) -> &'static str {
            match self {
                Self::AutoEnabledOwnerPrivate => "auto_enabled_owner_private",
                Self::OptInShared => "opt_in_shared",
                Self::OptInMigrated => "opt_in_migrated",
            }
        }

        pub fn parse(raw: &str) -> Option<Self> {
            match raw {
                "auto_enabled_owner_private" => Some(Self::AutoEnabledOwnerPrivate),
                "opt_in_shared" => Some(Self::OptInShared),
                "opt_in_migrated" => Some(Self::OptInMigrated),
                _ => None,
            }
        }
    }

    /// Persisted run status matching `CatalystHeartbeatRunStatus` in `contracts/openapi.yaml`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CatalystHeartbeatRunStatus {
        Idle,
        Completed,
        DeferredQuietHours,
        DeferredBudget,
        Deduplicated,
        SkippedDisabled,
    }

    impl CatalystHeartbeatRunStatus {
        pub const fn as_str(self) -> &'static str {
            match self {
                Self::Idle => "idle",
                Self::Completed => "completed",
                Self::DeferredQuietHours => "deferred_quiet_hours",
                Self::DeferredBudget => "deferred_budget",
                Self::Deduplicated => "deduplicated",
                Self::SkippedDisabled => "skipped_disabled",
            }
        }

        pub fn parse(raw: &str) -> Option<Self> {
            match raw {
                "idle" => Some(Self::Idle),
                "completed" => Some(Self::Completed),
                "deferred_quiet_hours" => Some(Self::DeferredQuietHours),
                "deferred_budget" => Some(Self::DeferredBudget),
                "deduplicated" => Some(Self::Deduplicated),
                "skipped_disabled" => Some(Self::SkippedDisabled),
                _ => None,
            }
        }
    }

    /// Resolves room Catalyst Heartbeat default enablement and policy per `D005` / `R008`:
    /// - Newly created owner-private room -> `(true, AutoEnabledOwnerPrivate)`
    /// - Newly created shared room -> `(false, OptInShared)`
    /// - Pre-existing room on upgrade migration -> `(false, OptInMigrated)`
    pub const fn default_catalyst_heartbeat_policy(
        is_new_room: bool,
        is_shared_room: bool,
    ) -> (bool, CatalystHeartbeatDefaultPolicy) {
        if !is_new_room {
            (false, CatalystHeartbeatDefaultPolicy::OptInMigrated)
        } else if is_shared_room {
            (false, CatalystHeartbeatDefaultPolicy::OptInShared)
        } else {
            (
                true,
                CatalystHeartbeatDefaultPolicy::AutoEnabledOwnerPrivate,
            )
        }
    }

    /// Fail-closed errors returned by Catalyst Heartbeat validation and scheduling.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum CatalystHeartbeatError {
        InvalidTimezone(String),
        InvalidQuietHours(String),
        InvalidTimestamp(String),
        PaidSpendForbidden(String),
        LedgerFailure(String),
    }

    impl fmt::Display for CatalystHeartbeatError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::InvalidTimezone(msg) => write!(f, "invalid IANA timezone: {msg}"),
                Self::InvalidQuietHours(msg) => write!(f, "invalid quiet hours window: {msg}"),
                Self::InvalidTimestamp(msg) => write!(f, "invalid RFC3339 UTC timestamp: {msg}"),
                Self::PaidSpendForbidden(msg) => {
                    write!(f, "$0 paid-spend policy violation: {msg}")
                }
                Self::LedgerFailure(msg) => {
                    write!(f, "catalyst heartbeat deduplication ledger error: {msg}")
                }
            }
        }
    }

    impl std::error::Error for CatalystHeartbeatError {}

    /// Enforces TerminalQ's strict `$0` paid-spend invariant before any Catalyst
    /// Heartbeat execution or outbound request.
    pub fn enforce_zero_paid_spend(
        paid_spend_allowed: bool,
        provider_alias: &str,
        estimated_cost_micros: u64,
    ) -> Result<(), CatalystHeartbeatError> {
        if paid_spend_allowed {
            return Err(CatalystHeartbeatError::PaidSpendForbidden(
                "paid_spend_allowed must remain false".to_owned(),
            ));
        }
        if estimated_cost_micros > 0 {
            return Err(CatalystHeartbeatError::PaidSpendForbidden(format!(
                "non-zero estimated cost ({estimated_cost_micros} micros) is forbidden"
            )));
        }
        let normalized = provider_alias.trim().to_ascii_lowercase();
        if normalized.is_empty() || !ZERO_SPEND_PROVIDER_ALLOWLIST.contains(&normalized.as_str()) {
            return Err(CatalystHeartbeatError::PaidSpendForbidden(format!(
                "provider '{provider_alias}' is not on the $0 local/open-data allowlist"
            )));
        }
        Ok(())
    }

    // ------------------------------------------------------------------------
    // Quiet hours window (`HH:MM`..`HH:MM`)
    // ------------------------------------------------------------------------

    /// Local wall-clock quiet-hours window (`[start, end)` in minutes since
    /// local midnight). Handles overnight windows like `22:00–07:00` cleanly.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct QuietHoursWindow {
        start_minutes: u16,
        end_minutes: u16,
    }

    impl Default for QuietHoursWindow {
        fn default() -> Self {
            Self {
                start_minutes: 22 * 60,
                end_minutes: 7 * 60,
            }
        }
    }

    impl QuietHoursWindow {
        /// Parses `start` and `end` strictly matching `^([01][0-9]|2[0-3]):[0-5][0-9]$`.
        pub fn parse(start: &str, end: &str) -> Result<Self, CatalystHeartbeatError> {
            let start_minutes = parse_hhmm(start)?;
            let end_minutes = parse_hhmm(end)?;
            Ok(Self {
                start_minutes,
                end_minutes,
            })
        }

        pub const fn start_minutes(self) -> u16 {
            self.start_minutes
        }

        pub const fn end_minutes(self) -> u16 {
            self.end_minutes
        }

        /// Formats `start_minutes` back to `HH:MM`.
        pub fn start_display(self) -> String {
            format!(
                "{:02}:{:02}",
                self.start_minutes / 60,
                self.start_minutes % 60
            )
        }

        /// Formats `end_minutes` back to `HH:MM`.
        pub fn end_display(self) -> String {
            format!("{:02}:{:02}", self.end_minutes / 60, self.end_minutes % 60)
        }

        /// Returns `true` when `local_minute_of_day` (`0..1440`) falls inside
        /// this quiet window (`start` inclusive, `end` exclusive).
        pub const fn contains_local_minute(self, local_minute_of_day: u16) -> bool {
            if self.start_minutes == self.end_minutes {
                false
            } else if self.start_minutes > self.end_minutes {
                // Overnight window (e.g. 22:00 -> 07:00)
                local_minute_of_day >= self.start_minutes || local_minute_of_day < self.end_minutes
            } else {
                // Same-day window (e.g. 01:00 -> 05:00)
                local_minute_of_day >= self.start_minutes && local_minute_of_day < self.end_minutes
            }
        }

        /// Evaluates whether `utc` falls within local quiet hours in `tz`.
        pub fn contains_utc(self, utc: DateTime<Utc>, tz: &IanaTimeZone) -> bool {
            let local = tz.local_wall_clock(utc);
            self.contains_local_minute(local.minute_of_day())
        }
    }

    /// Validates an `HH:MM` 24-hour quiet-hours timestamp string.
    pub fn parse_hhmm(raw: &str) -> Result<u16, CatalystHeartbeatError> {
        let bytes = raw.as_bytes();
        if bytes.len() != 5 || bytes[2] != b':' {
            return Err(CatalystHeartbeatError::InvalidQuietHours(format!(
                "'{raw}' must match HH:MM (00:00..23:59)"
            )));
        }
        if !bytes[0].is_ascii_digit()
            || !bytes[1].is_ascii_digit()
            || !bytes[3].is_ascii_digit()
            || !bytes[4].is_ascii_digit()
        {
            return Err(CatalystHeartbeatError::InvalidQuietHours(format!(
                "'{raw}' must match HH:MM (00:00..23:59)"
            )));
        }
        let hour = u16::from((bytes[0] - b'0') * 10 + (bytes[1] - b'0'));
        let minute = u16::from((bytes[3] - b'0') * 10 + (bytes[4] - b'0'));
        if hour > 23 || minute > 59 {
            return Err(CatalystHeartbeatError::InvalidQuietHours(format!(
                "'{raw}' out of range (00:00..23:59)"
            )));
        }
        Ok(hour * 60 + minute)
    }

    // ------------------------------------------------------------------------
    // Pure safe-Rust RFC 8536 TZif + POSIX TZ parser
    // ------------------------------------------------------------------------

    /// Resolved local wall-clock timestamp converted deterministically from UTC.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct LocalWallClock {
        pub year: i32,
        pub month: u32,
        pub day: u32,
        pub hour: u32,
        pub minute: u32,
        pub second: u32,
        pub offset_seconds: i32,
        pub is_dst: bool,
    }

    impl LocalWallClock {
        pub const fn minute_of_day(self) -> u16 {
            (self.hour * 60 + self.minute) as u16
        }

        pub fn format_hhmm(self) -> String {
            format!("{:02}:{:02}", self.hour, self.minute)
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct TzLocalType {
        utoff_seconds: i32,
        is_dst: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PosixRuleDate {
        MonthWeekDay { month: u32, week: u32, weekday: u32 },
        JulianNoLeap(u32),    // J1..=J365
        JulianZeroBased(u32), // 0..=365
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct PosixTransitionRule {
        date: PosixRuleDate,
        time_seconds: i64,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct PosixTzSpec {
        std_utoff_seconds: i32,
        dst: Option<PosixDstSpec>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct PosixDstSpec {
        dst_utoff_seconds: i32,
        rules: Option<(PosixTransitionRule, PosixTransitionRule)>,
    }

    /// Validated IANA timezone backed by RFC 8536 TZif transitions + POSIX TZ
    /// footer rules (with built-in fast path for `UTC` / `Etc/UTC`).
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct IanaTimeZone {
        name: String,
        transitions: Vec<i64>,
        transition_types: Vec<usize>,
        local_types: Vec<TzLocalType>,
        posix_footer: Option<PosixTzSpec>,
    }

    impl IanaTimeZone {
        /// Built-in UTC timezone (zero offset, no DST, no filesystem access).
        pub fn utc() -> Self {
            Self {
                name: DEFAULT_CATALYST_TIMEZONE.to_owned(),
                transitions: Vec::new(),
                transition_types: Vec::new(),
                local_types: vec![TzLocalType {
                    utoff_seconds: 0,
                    is_dst: false,
                }],
                posix_footer: Some(PosixTzSpec {
                    std_utoff_seconds: 0,
                    dst: None,
                }),
            }
        }

        /// Resolves an optional IANA timezone, defaulting unset (`None` or blank)
        /// to `UTC` while failing closed on any invalid explicit value.
        pub fn resolve_or_utc(raw: Option<&str>) -> Result<Self, CatalystHeartbeatError> {
            match raw {
                None => Ok(Self::utc()),
                Some(s) if s.trim().is_empty() => Ok(Self::utc()),
                Some(s) => Self::parse_and_load(s),
            }
        }

        /// Validates `iana_name` strictly against `contracts/openapi.yaml`
        /// (`IanaTimezone`) and loads its RFC 8536 TZif data from
        /// `/usr/share/zoneinfo`.
        pub fn parse_and_load(iana_name: &str) -> Result<Self, CatalystHeartbeatError> {
            Self::parse_and_load_from_dir(iana_name, Path::new(DEFAULT_ZONEINFO_DIR))
        }

        /// Same as [`Self::parse_and_load`], parameterized by `zoneinfo_dir` so
        /// symlink-escape and traversal containment tests run hermetically.
        pub fn parse_and_load_from_dir(
            iana_name: &str,
            zoneinfo_dir: &Path,
        ) -> Result<Self, CatalystHeartbeatError> {
            validate_iana_name_syntax(iana_name)?;
            if iana_name == "UTC" || iana_name == "Etc/UTC" {
                let mut utc = Self::utc();
                utc.name = iana_name.to_owned();
                return Ok(utc);
            }

            let canonical_root = fs::canonicalize(zoneinfo_dir).map_err(|_| {
                CatalystHeartbeatError::InvalidTimezone(
                    "system zoneinfo directory is unavailable".to_owned(),
                )
            })?;
            let candidate = canonical_root.join(iana_name);
            let canonical_target = fs::canonicalize(&candidate).map_err(|_| {
                CatalystHeartbeatError::InvalidTimezone(format!(
                    "unknown IANA timezone '{iana_name}'"
                ))
            })?;

            // Strictly reject any symlink escaping the zoneinfo directory.
            if !canonical_target.starts_with(&canonical_root) {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "timezone '{iana_name}' resolves outside zoneinfo root"
                )));
            }
            let meta = fs::metadata(&canonical_target).map_err(|_| {
                CatalystHeartbeatError::InvalidTimezone(format!(
                    "unable to inspect timezone '{iana_name}'"
                ))
            })?;
            if !meta.is_file() {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "timezone '{iana_name}' is not a zoneinfo file"
                )));
            }
            if meta.len() > MAX_TZIF_BYTES as u64 {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "timezone '{iana_name}' exceeds bounded TZif size limit"
                )));
            }

            let file = fs::File::open(&canonical_target).map_err(|_| {
                CatalystHeartbeatError::InvalidTimezone(format!(
                    "unable to open timezone '{iana_name}'"
                ))
            })?;
            let mut bytes = Vec::new();
            file.take((MAX_TZIF_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .map_err(|_| {
                    CatalystHeartbeatError::InvalidTimezone(format!(
                        "unable to read timezone '{iana_name}'"
                    ))
                })?;
            if bytes.len() > MAX_TZIF_BYTES {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "timezone '{iana_name}' exceeds bounded TZif size limit"
                )));
            }

            Self::parse_tzif_bytes(iana_name, &bytes)
        }

        /// Parses raw RFC 8536 TZif v1/v2/v3/v4 bytes into an [`IanaTimeZone`].
        pub fn parse_tzif_bytes(
            iana_name: &str,
            bytes: &[u8],
        ) -> Result<Self, CatalystHeartbeatError> {
            validate_iana_name_syntax(iana_name)?;
            if bytes.len() < 44 || &bytes[0..4] != b"TZif" {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "'{iana_name}' is not a valid RFC 8536 TZif file"
                )));
            }
            let version = bytes[4];
            let v1_hdr = parse_tzif_header(&bytes[0..44])?;
            if matches!(version, b'2' | b'3' | b'4') {
                // Skip v1 data block (32-bit timestamps) to reach v2/v3/v4 64-bit block.
                let v1_data_len = tzif_block_byte_len(v1_hdr, false)?;
                let v2_offset = 44usize.checked_add(v1_data_len).ok_or_else(|| {
                    CatalystHeartbeatError::InvalidTimezone("TZif v1 offset overflow".to_owned())
                })?;
                if v2_offset + 44 > bytes.len() || &bytes[v2_offset..v2_offset + 4] != b"TZif" {
                    return Err(CatalystHeartbeatError::InvalidTimezone(
                        "missing RFC 8536 v2+ TZif header".to_owned(),
                    ));
                }
                let v2_hdr = parse_tzif_header(&bytes[v2_offset..v2_offset + 44])?;
                let v2_data_start = v2_offset + 44;
                let parsed = parse_tzif_block(bytes, v2_data_start, v2_hdr, true)?;

                let posix_footer = parse_tzif_footer(&bytes[parsed.end_offset..])?;
                return Ok(Self {
                    name: iana_name.to_owned(),
                    transitions: parsed.transitions,
                    transition_types: parsed.transition_types,
                    local_types: parsed.local_types,
                    posix_footer,
                });
            }

            if version != 0 {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "unsupported TZif version byte {version}"
                )));
            }

            let parsed = parse_tzif_block(bytes, 44, v1_hdr, false)?;
            Ok(Self {
                name: iana_name.to_owned(),
                transitions: parsed.transitions,
                transition_types: parsed.transition_types,
                local_types: parsed.local_types,
                posix_footer: None,
            })
        }

        pub fn name(&self) -> &str {
            &self.name
        }

        /// Returns `(utoff_seconds, is_dst)` at UTC instant `utc`.
        pub fn offset_and_dst(&self, utc: DateTime<Utc>) -> (i32, bool) {
            let ts = utc.timestamp();
            if self.transitions.is_empty() {
                if let Some(ref posix) = self.posix_footer {
                    return posix.offset_and_dst(utc);
                }
                let lt = self.local_types.first().copied().unwrap_or(TzLocalType {
                    utoff_seconds: 0,
                    is_dst: false,
                });
                return (lt.utoff_seconds, lt.is_dst);
            }

            let first_ts = self.transitions[0];
            if ts < first_ts {
                let first_std = self
                    .local_types
                    .iter()
                    .find(|t| !t.is_dst)
                    .or_else(|| self.local_types.first())
                    .copied()
                    .unwrap_or(TzLocalType {
                        utoff_seconds: 0,
                        is_dst: false,
                    });
                return (first_std.utoff_seconds, first_std.is_dst);
            }

            let last_idx = self.transitions.len() - 1;
            if ts >= self.transitions[last_idx] {
                if let Some(ref posix) = self.posix_footer {
                    return posix.offset_and_dst(utc);
                }
                let lt = self.local_types[self.transition_types[last_idx]];
                return (lt.utoff_seconds, lt.is_dst);
            }

            // Binary search for largest index i such that transitions[i] <= ts.
            let idx = match self.transitions.binary_search(&ts) {
                Ok(exact) => exact,
                Err(insert_pos) => insert_pos.saturating_sub(1),
            };
            let lt = self.local_types[self.transition_types[idx]];
            (lt.utoff_seconds, lt.is_dst)
        }

        /// Converts a UTC timestamp into deterministic local wall-clock components.
        pub fn local_wall_clock(&self, utc: DateTime<Utc>) -> LocalWallClock {
            let (offset_seconds, is_dst) = self.offset_and_dst(utc);
            let shifted = utc + Duration::seconds(i64::from(offset_seconds));
            LocalWallClock {
                year: shifted.year(),
                month: shifted.month(),
                day: shifted.day(),
                hour: shifted.hour(),
                minute: shifted.minute(),
                second: shifted.second(),
                offset_seconds,
                is_dst,
            }
        }
    }

    /// Strict IANA timezone syntax validation matching `IanaTimezone` in
    /// `contracts/openapi.yaml` AND rejecting any path traversal or unsafe path.
    pub fn validate_iana_name_syntax(raw: &str) -> Result<(), CatalystHeartbeatError> {
        if raw.len() < 2 || raw.len() > 64 {
            return Err(CatalystHeartbeatError::InvalidTimezone(
                "timezone must be 2..=64 ASCII characters".to_owned(),
            ));
        }
        if raw == "UTC" || raw == "Etc/UTC" {
            return Ok(());
        }
        if raw.contains('\0')
            || raw.contains('\\')
            || raw.starts_with('/')
            || raw.ends_with('/')
            || raw.contains("..")
        {
            return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                "unsafe timezone path '{raw}'"
            )));
        }
        let segments: Vec<&str> = raw.split('/').collect();
        if segments.len() < 2 || segments.len() > 3 {
            return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                "timezone '{raw}' must be UTC, Etc/UTC, or Area/Location"
            )));
        }
        for (idx, seg) in segments.iter().enumerate() {
            if seg.is_empty() || *seg == "." || *seg == ".." {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "invalid timezone segment in '{raw}'"
                )));
            }
            // Reject Linux zoneinfo meta-directories (`posix/...`, `right/...`).
            if idx == 0 && matches!(*seg, "posix" | "right") {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "non-canonical timezone prefix in '{raw}'"
                )));
            }
            let bytes = seg.as_bytes();
            if idx == 0 && !bytes[0].is_ascii_alphabetic() {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "timezone area must start with an ASCII letter in '{raw}'"
                )));
            }
            if !bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'+' | b'.' | b'-'))
            {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "unsupported character in timezone '{raw}'"
                )));
            }
        }
        Ok(())
    }

    #[derive(Clone, Copy)]
    struct TzifHeader {
        isutcnt: usize,
        isstdcnt: usize,
        leapcnt: usize,
        timecnt: usize,
        typecnt: usize,
        charcnt: usize,
    }

    fn read_be_u32(slice: &[u8]) -> Result<u32, CatalystHeartbeatError> {
        let arr: [u8; 4] = slice.try_into().map_err(|_| {
            CatalystHeartbeatError::InvalidTimezone("truncated TZif u32".to_owned())
        })?;
        Ok(u32::from_be_bytes(arr))
    }

    fn read_be_i32(slice: &[u8]) -> Result<i32, CatalystHeartbeatError> {
        let arr: [u8; 4] = slice.try_into().map_err(|_| {
            CatalystHeartbeatError::InvalidTimezone("truncated TZif i32".to_owned())
        })?;
        Ok(i32::from_be_bytes(arr))
    }

    fn read_be_i64(slice: &[u8]) -> Result<i64, CatalystHeartbeatError> {
        let arr: [u8; 8] = slice.try_into().map_err(|_| {
            CatalystHeartbeatError::InvalidTimezone("truncated TZif i64".to_owned())
        })?;
        Ok(i64::from_be_bytes(arr))
    }

    fn parse_tzif_header(hdr: &[u8]) -> Result<TzifHeader, CatalystHeartbeatError> {
        if hdr.len() < 44 {
            return Err(CatalystHeartbeatError::InvalidTimezone(
                "truncated TZif header".to_owned(),
            ));
        }
        let isutcnt = read_be_u32(&hdr[20..24])? as usize;
        let isstdcnt = read_be_u32(&hdr[24..28])? as usize;
        let leapcnt = read_be_u32(&hdr[28..32])? as usize;
        let timecnt = read_be_u32(&hdr[32..36])? as usize;
        let typecnt = read_be_u32(&hdr[36..40])? as usize;
        let charcnt = read_be_u32(&hdr[40..44])? as usize;
        if typecnt == 0 {
            return Err(CatalystHeartbeatError::InvalidTimezone(
                "TZif typecnt must be >= 1".to_owned(),
            ));
        }
        Ok(TzifHeader {
            isutcnt,
            isstdcnt,
            leapcnt,
            timecnt,
            typecnt,
            charcnt,
        })
    }

    fn tzif_block_byte_len(
        hdr: TzifHeader,
        is_64bit: bool,
    ) -> Result<usize, CatalystHeartbeatError> {
        let time_width: usize = if is_64bit { 8 } else { 4 };
        let leap_width: usize = if is_64bit { 12 } else { 8 };
        let parts = [
            hdr.timecnt.checked_mul(time_width),
            Some(hdr.timecnt),
            hdr.typecnt.checked_mul(6),
            Some(hdr.charcnt),
            hdr.leapcnt.checked_mul(leap_width),
            Some(hdr.isstdcnt),
            Some(hdr.isutcnt),
        ];
        let mut total = 0usize;
        for part in parts {
            let val = part.ok_or_else(|| {
                CatalystHeartbeatError::InvalidTimezone("TZif block size overflow".to_owned())
            })?;
            total = total.checked_add(val).ok_or_else(|| {
                CatalystHeartbeatError::InvalidTimezone("TZif block size overflow".to_owned())
            })?;
        }
        Ok(total)
    }

    struct ParsedTzifBlock {
        transitions: Vec<i64>,
        transition_types: Vec<usize>,
        local_types: Vec<TzLocalType>,
        end_offset: usize,
    }

    fn parse_tzif_block(
        bytes: &[u8],
        start: usize,
        hdr: TzifHeader,
        is_64bit: bool,
    ) -> Result<ParsedTzifBlock, CatalystHeartbeatError> {
        let block_len = tzif_block_byte_len(hdr, is_64bit)?;
        let end = start.checked_add(block_len).ok_or_else(|| {
            CatalystHeartbeatError::InvalidTimezone("TZif block end overflow".to_owned())
        })?;
        if end > bytes.len() {
            return Err(CatalystHeartbeatError::InvalidTimezone(
                "truncated TZif data block".to_owned(),
            ));
        }

        let mut cursor = start;
        let mut transitions = Vec::with_capacity(hdr.timecnt);
        if is_64bit {
            for _ in 0..hdr.timecnt {
                transitions.push(read_be_i64(&bytes[cursor..cursor + 8])?);
                cursor += 8;
            }
        } else {
            for _ in 0..hdr.timecnt {
                transitions.push(i64::from(read_be_i32(&bytes[cursor..cursor + 4])?));
                cursor += 4;
            }
        }

        let mut transition_types = Vec::with_capacity(hdr.timecnt);
        for _ in 0..hdr.timecnt {
            let idx = bytes[cursor] as usize;
            if idx >= hdr.typecnt {
                return Err(CatalystHeartbeatError::InvalidTimezone(
                    "TZif transition type index out of range".to_owned(),
                ));
            }
            transition_types.push(idx);
            cursor += 1;
        }

        let mut local_types = Vec::with_capacity(hdr.typecnt);
        for _ in 0..hdr.typecnt {
            let utoff_seconds = read_be_i32(&bytes[cursor..cursor + 4])?;
            let is_dst = bytes[cursor + 4] != 0;
            // bytes[cursor + 5] is designation index
            local_types.push(TzLocalType {
                utoff_seconds,
                is_dst,
            });
            cursor += 6;
        }

        Ok(ParsedTzifBlock {
            transitions,
            transition_types,
            local_types,
            end_offset: end,
        })
    }

    fn parse_tzif_footer(
        footer_bytes: &[u8],
    ) -> Result<Option<PosixTzSpec>, CatalystHeartbeatError> {
        if footer_bytes.len() < 2 || footer_bytes[0] != b'\n' {
            return Ok(None);
        }
        let rest = &footer_bytes[1..];
        let nl_pos = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
        let raw_tz = std::str::from_utf8(&rest[..nl_pos]).map_err(|_| {
            CatalystHeartbeatError::InvalidTimezone("non-UTF-8 TZif POSIX footer".to_owned())
        })?;
        let trimmed = raw_tz.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let spec = parse_posix_tz_string(trimmed)?;
        Ok(Some(spec))
    }

    fn parse_posix_tz_string(input: &str) -> Result<PosixTzSpec, CatalystHeartbeatError> {
        let bytes = input.as_bytes();
        let mut pos = 0usize;

        // Parse standard timezone designation.
        parse_posix_tz_name(bytes, &mut pos)?;
        let std_posix_offset = parse_posix_offset_seconds(bytes, &mut pos, false)?;
        // POSIX offset sign is inverted relative to seconds east of UTC.
        let std_utoff_seconds = -std_posix_offset;

        if pos >= bytes.len() {
            return Ok(PosixTzSpec {
                std_utoff_seconds,
                dst: None,
            });
        }

        // Parse optional DST designation & offset.
        parse_posix_tz_name(bytes, &mut pos)?;
        let dst_utoff_seconds = if pos < bytes.len() && bytes[pos] != b',' {
            -parse_posix_offset_seconds(bytes, &mut pos, false)?
        } else {
            std_utoff_seconds + 3600
        };

        let rules = if pos < bytes.len() {
            if bytes[pos] != b',' {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "expected ',' before POSIX DST rules in '{input}'"
                )));
            }
            pos += 1;
            let start_rule = parse_posix_rule(bytes, &mut pos)?;
            if pos >= bytes.len() || bytes[pos] != b',' {
                return Err(CatalystHeartbeatError::InvalidTimezone(format!(
                    "expected ',' between POSIX DST start and end rules in '{input}'"
                )));
            }
            pos += 1;
            let end_rule = parse_posix_rule(bytes, &mut pos)?;
            Some((start_rule, end_rule))
        } else {
            None
        };

        Ok(PosixTzSpec {
            std_utoff_seconds,
            dst: Some(PosixDstSpec {
                dst_utoff_seconds,
                rules,
            }),
        })
    }

    fn parse_posix_tz_name(bytes: &[u8], pos: &mut usize) -> Result<(), CatalystHeartbeatError> {
        if *pos >= bytes.len() {
            return Err(CatalystHeartbeatError::InvalidTimezone(
                "missing POSIX TZ designation".to_owned(),
            ));
        }
        if bytes[*pos] == b'<' {
            *pos += 1;
            let start = *pos;
            while *pos < bytes.len() && bytes[*pos] != b'>' {
                *pos += 1;
            }
            if *pos >= bytes.len() || *pos == start {
                return Err(CatalystHeartbeatError::InvalidTimezone(
                    "unterminated quoted POSIX TZ designation".to_owned(),
                ));
            }
            *pos += 1; // skip '>'
            Ok(())
        } else {
            let start = *pos;
            while *pos < bytes.len() && bytes[*pos].is_ascii_alphabetic() {
                *pos += 1;
            }
            if *pos == start {
                return Err(CatalystHeartbeatError::InvalidTimezone(
                    "empty POSIX TZ designation".to_owned(),
                ));
            }
            Ok(())
        }
    }

    fn parse_posix_uint(bytes: &[u8], pos: &mut usize) -> Result<u32, CatalystHeartbeatError> {
        let start = *pos;
        let mut val: u32 = 0;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            let digit = u32::from(bytes[*pos] - b'0');
            val = val
                .checked_mul(10)
                .and_then(|v| v.checked_add(digit))
                .ok_or_else(|| {
                    CatalystHeartbeatError::InvalidTimezone("POSIX TZ integer overflow".to_owned())
                })?;
            *pos += 1;
        }
        if *pos == start {
            return Err(CatalystHeartbeatError::InvalidTimezone(
                "expected integer in POSIX TZ string".to_owned(),
            ));
        }
        Ok(val)
    }

    fn parse_posix_offset_seconds(
        bytes: &[u8],
        pos: &mut usize,
        allow_extended_hours: bool,
    ) -> Result<i32, CatalystHeartbeatError> {
        let sign: i32 = if *pos < bytes.len() && bytes[*pos] == b'-' {
            *pos += 1;
            -1
        } else if *pos < bytes.len() && bytes[*pos] == b'+' {
            *pos += 1;
            1
        } else {
            1
        };
        let hours = parse_posix_uint(bytes, pos)?;
        let max_hours = if allow_extended_hours { 167 } else { 24 };
        if hours > max_hours {
            return Err(CatalystHeartbeatError::InvalidTimezone(
                "POSIX TZ offset hours out of range".to_owned(),
            ));
        }
        let mut minutes = 0u32;
        let mut seconds = 0u32;
        if *pos < bytes.len() && bytes[*pos] == b':' {
            *pos += 1;
            minutes = parse_posix_uint(bytes, pos)?;
            if minutes > 59 {
                return Err(CatalystHeartbeatError::InvalidTimezone(
                    "POSIX TZ offset minutes out of range".to_owned(),
                ));
            }
            if *pos < bytes.len() && bytes[*pos] == b':' {
                *pos += 1;
                seconds = parse_posix_uint(bytes, pos)?;
                if seconds > 59 {
                    return Err(CatalystHeartbeatError::InvalidTimezone(
                        "POSIX TZ offset seconds out of range".to_owned(),
                    ));
                }
            }
        }
        let total = i32::try_from(hours * 3600 + minutes * 60 + seconds).map_err(|_| {
            CatalystHeartbeatError::InvalidTimezone("POSIX TZ offset overflow".to_owned())
        })?;
        Ok(sign * total)
    }

    fn parse_posix_rule(
        bytes: &[u8],
        pos: &mut usize,
    ) -> Result<PosixTransitionRule, CatalystHeartbeatError> {
        if *pos >= bytes.len() {
            return Err(CatalystHeartbeatError::InvalidTimezone(
                "truncated POSIX TZ rule".to_owned(),
            ));
        }
        let date = if bytes[*pos] == b'M' {
            *pos += 1;
            let month = parse_posix_uint(bytes, pos)?;
            if *pos >= bytes.len() || bytes[*pos] != b'.' {
                return Err(CatalystHeartbeatError::InvalidTimezone(
                    "invalid POSIX Mm.w.d rule".to_owned(),
                ));
            }
            *pos += 1;
            let week = parse_posix_uint(bytes, pos)?;
            if *pos >= bytes.len() || bytes[*pos] != b'.' {
                return Err(CatalystHeartbeatError::InvalidTimezone(
                    "invalid POSIX Mm.w.d rule".to_owned(),
                ));
            }
            *pos += 1;
            let weekday = parse_posix_uint(bytes, pos)?;
            if !(1..=12).contains(&month) || !(1..=5).contains(&week) || weekday > 6 {
                return Err(CatalystHeartbeatError::InvalidTimezone(
                    "POSIX Mm.w.d component out of range".to_owned(),
                ));
            }
            PosixRuleDate::MonthWeekDay {
                month,
                week,
                weekday,
            }
        } else if bytes[*pos] == b'J' {
            *pos += 1;
            let day = parse_posix_uint(bytes, pos)?;
            if !(1..=365).contains(&day) {
                return Err(CatalystHeartbeatError::InvalidTimezone(
                    "POSIX Jn day out of range".to_owned(),
                ));
            }
            PosixRuleDate::JulianNoLeap(day)
        } else {
            let day = parse_posix_uint(bytes, pos)?;
            if day > 365 {
                return Err(CatalystHeartbeatError::InvalidTimezone(
                    "POSIX n day out of range".to_owned(),
                ));
            }
            PosixRuleDate::JulianZeroBased(day)
        };

        let time_seconds = if *pos < bytes.len() && bytes[*pos] == b'/' {
            *pos += 1;
            i64::from(parse_posix_offset_seconds(bytes, pos, true)?)
        } else {
            2 * 3600
        };

        Ok(PosixTransitionRule { date, time_seconds })
    }

    fn is_leap_year(year: i32) -> bool {
        (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
    }

    fn days_in_month(year: i32, month: u32) -> u32 {
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => {
                if is_leap_year(year) {
                    29
                } else {
                    28
                }
            }
            _ => 30,
        }
    }

    impl PosixTransitionRule {
        fn utc_timestamp_for_year(self, year: i32, prior_utoff_seconds: i32) -> i64 {
            let date = match self.date {
                PosixRuleDate::MonthWeekDay {
                    month,
                    week,
                    weekday,
                } => {
                    let first =
                        NaiveDate::from_ymd_opt(year, month, 1).expect("valid first of month");
                    let first_dow = first.weekday().num_days_from_sunday();
                    let delta = (weekday + 7 - first_dow) % 7;
                    let mut day = 1 + delta + (week - 1) * 7;
                    let dim = days_in_month(year, month);
                    if day > dim {
                        day -= 7;
                    }
                    NaiveDate::from_ymd_opt(year, month, day).expect("valid rule date")
                }
                PosixRuleDate::JulianNoLeap(n) => {
                    let ordinal = if is_leap_year(year) && n >= 60 {
                        n + 1
                    } else {
                        n
                    };
                    NaiveDate::from_yo_opt(year, ordinal).expect("valid Julian date")
                }
                PosixRuleDate::JulianZeroBased(n) => {
                    let max_ord = if is_leap_year(year) { 366 } else { 365 };
                    let ordinal = (n + 1).min(max_ord);
                    NaiveDate::from_yo_opt(year, ordinal).expect("valid zero-based Julian date")
                }
            };
            let midnight_utc = date
                .and_hms_opt(0, 0, 0)
                .expect("valid midnight")
                .and_utc()
                .timestamp();
            midnight_utc + self.time_seconds - i64::from(prior_utoff_seconds)
        }
    }

    impl PosixTzSpec {
        fn offset_and_dst(&self, utc: DateTime<Utc>) -> (i32, bool) {
            let Some(dst) = self.dst else {
                return (self.std_utoff_seconds, false);
            };
            let Some((start_rule, end_rule)) = dst.rules else {
                return (dst.dst_utoff_seconds, true);
            };
            let year = utc.year();
            let ts = utc.timestamp();
            let start_utc = start_rule.utc_timestamp_for_year(year, self.std_utoff_seconds);
            let end_utc = end_rule.utc_timestamp_for_year(year, dst.dst_utoff_seconds);

            let in_dst = if start_utc < end_utc {
                // Northern Hemisphere
                ts >= start_utc && ts < end_utc
            } else {
                // Southern Hemisphere (DST spans year boundary)
                ts >= start_utc || ts < end_utc
            };

            if in_dst {
                (dst.dst_utoff_seconds, true)
            } else {
                (self.std_utoff_seconds, false)
            }
        }
    }

    // ------------------------------------------------------------------------
    // Catalyst Heartbeat Scheduling Policy, Politeness & Deduplication Engine
    // ------------------------------------------------------------------------

    /// Room-level Catalyst Heartbeat scheduling policy evaluated before any run.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CatalystHeartbeatPolicyConfig {
        pub room_id: String,
        pub enabled: bool,
        pub default_policy: CatalystHeartbeatDefaultPolicy,
        pub timezone: String,
        pub quiet_hours_start: String,
        pub quiet_hours_end: String,
        pub watched_tickers: Vec<String>,
        pub include_portfolio_tickers: bool,
        pub portfolio_grant_active: bool,
        pub lead_time_hours: u16,
        pub daily_budget_guard_enabled: bool,
        pub paid_spend_allowed: bool,
    }

    impl CatalystHeartbeatPolicyConfig {
        /// Builds a policy config using `D005` / `R008` defaults.
        pub fn with_defaults(
            room_id: impl Into<String>,
            is_new_room: bool,
            is_shared_room: bool,
        ) -> Self {
            let (enabled, default_policy) =
                default_catalyst_heartbeat_policy(is_new_room, is_shared_room);
            Self {
                room_id: room_id.into(),
                enabled,
                default_policy,
                timezone: DEFAULT_CATALYST_TIMEZONE.to_owned(),
                quiet_hours_start: DEFAULT_QUIET_HOURS_START.to_owned(),
                quiet_hours_end: DEFAULT_QUIET_HOURS_END.to_owned(),
                watched_tickers: Vec::new(),
                include_portfolio_tickers: false,
                portfolio_grant_active: false,
                lead_time_hours: DEFAULT_CATALYST_LEAD_TIME_HOURS,
                daily_budget_guard_enabled: true,
                paid_spend_allowed: false,
            }
        }

        /// Returns `true` ONLY when the room opted in to portfolio tickers AND
        /// PRD-13's `portfolio:positions:read` / `portfolio:read` grant is active.
        pub const fn effective_portfolio_tickers_allowed(&self) -> bool {
            self.include_portfolio_tickers && self.portfolio_grant_active
        }
    }

    /// One candidate upcoming catalyst evaluated for a `(room_id, bot_id)` pair.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CatalystCandidate {
        pub catalyst_id: String,
        pub dedupe_key: String,
        pub title: String,
        pub ticker: Option<String>,
        pub is_portfolio_granted: bool,
        pub scheduled_at_utc: DateTime<Utc>,
        pub window_end_at_utc: Option<DateTime<Utc>>,
        pub required_upstream_providers: Vec<String>,
    }

    /// Upstream daily budget check result for one catalyst evaluation.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum UpstreamBudgetCheck {
        Available,
        Exhausted { provider_id: String, reason: String },
    }

    /// Remaining daily quota snapshot per upstream provider ID.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct UpstreamBudgetSnapshot {
        remaining_by_provider: BTreeMap<String, u64>,
    }

    impl UpstreamBudgetSnapshot {
        pub fn with_remaining(mut self, provider_id: impl Into<String>, remaining: u64) -> Self {
            self.remaining_by_provider
                .insert(provider_id.into().to_ascii_lowercase(), remaining);
            self
        }

        pub fn check_providers(&self, required_providers: &[String]) -> UpstreamBudgetCheck {
            for provider in required_providers {
                let key = provider.trim().to_ascii_lowercase();
                if let Some(&remaining) = self.remaining_by_provider.get(&key) {
                    if remaining == 0 {
                        return UpstreamBudgetCheck::Exhausted {
                            provider_id: key.clone(),
                            reason: format!(
                                "Deferred: upstream daily quota exhausted for '{key}'."
                            ),
                        };
                    }
                }
            }
            UpstreamBudgetCheck::Available
        }
    }

    /// Deterministic outcome of evaluating a catalyst against room policy,
    /// deduplication state, quiet hours, and upstream daily budgets.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum CatalystHeartbeatDecision {
        Execute {
            catalyst_id: String,
            dedupe_key: String,
            local_wall_clock: LocalWallClock,
        },
        DeferredQuietHours {
            catalyst_id: String,
            reason: String,
            local_wall_clock: LocalWallClock,
        },
        DeferredBudget {
            catalyst_id: String,
            provider_id: String,
            reason: String,
        },
        Deduplicated {
            catalyst_id: String,
        },
        SkippedDisabled,
        SkippedPortfolioGrantRequired {
            catalyst_id: String,
        },
        NotDueYet {
            catalyst_id: String,
        },
    }

    /// Outcome returned after executing or deferring a catalyst heartbeat tick.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum CatalystHeartbeatExecutionOutcome {
        Completed {
            catalyst_id: String,
            contribution_id: String,
        },
        DeferredQuietHours {
            catalyst_id: String,
            reason: String,
        },
        DeferredBudget {
            catalyst_id: String,
            provider_id: String,
            reason: String,
        },
        Deduplicated {
            catalyst_id: String,
        },
        SkippedDisabled,
        SkippedPortfolioGrantRequired {
            catalyst_id: String,
        },
        NotDueYet {
            catalyst_id: String,
        },
    }

    /// Pure deterministic evaluation of a single catalyst run candidate.
    ///
    /// Enforces in order:
    /// 1. `$0` paid-spend invariant (`paid_spend_allowed == false`, allowlisted provider, 0 cost).
    /// 2. Room enablement (`enabled == true`).
    /// 3. Portfolio grant gate (portfolio-held tickers require explicit grant).
    /// 4. Deduplication (`already_completed` -> `Deduplicated`).
    /// 5. Lead-time window (`now >= scheduled_at - lead_time_hours` and not past end).
    /// 6. Quiet hours (`22:00–07:00` local in persisted IANA timezone with DST).
    /// 7. Upstream daily budget guard (`daily_budget_guard_enabled`).
    pub fn evaluate_catalyst_heartbeat_decision(
        config: &CatalystHeartbeatPolicyConfig,
        candidate: &CatalystCandidate,
        now_utc: DateTime<Utc>,
        model_provider_alias: &str,
        estimated_cost_micros: u64,
        already_completed: bool,
        budget_snapshot: &UpstreamBudgetSnapshot,
    ) -> Result<CatalystHeartbeatDecision, CatalystHeartbeatError> {
        enforce_zero_paid_spend(
            config.paid_spend_allowed,
            model_provider_alias,
            estimated_cost_micros,
        )?;
        for upstream in &candidate.required_upstream_providers {
            enforce_zero_paid_spend(false, upstream, 0)?;
        }

        if !config.enabled {
            return Ok(CatalystHeartbeatDecision::SkippedDisabled);
        }

        if candidate.is_portfolio_granted && !config.effective_portfolio_tickers_allowed() {
            return Ok(CatalystHeartbeatDecision::SkippedPortfolioGrantRequired {
                catalyst_id: candidate.catalyst_id.clone(),
            });
        }

        if already_completed {
            return Ok(CatalystHeartbeatDecision::Deduplicated {
                catalyst_id: candidate.catalyst_id.clone(),
            });
        }

        let lead_hours = i64::from(
            config
                .lead_time_hours
                .clamp(MIN_CATALYST_LEAD_TIME_HOURS, MAX_CATALYST_LEAD_TIME_HOURS),
        );
        let trigger_from = candidate.scheduled_at_utc - Duration::hours(lead_hours);
        let trigger_until = candidate
            .window_end_at_utc
            .unwrap_or(candidate.scheduled_at_utc);
        if now_utc < trigger_from || now_utc > trigger_until {
            return Ok(CatalystHeartbeatDecision::NotDueYet {
                catalyst_id: candidate.catalyst_id.clone(),
            });
        }

        let tz = IanaTimeZone::resolve_or_utc(Some(&config.timezone))?;
        let quiet_window =
            QuietHoursWindow::parse(&config.quiet_hours_start, &config.quiet_hours_end)?;
        let local_clock = tz.local_wall_clock(now_utc);
        if quiet_window.contains_local_minute(local_clock.minute_of_day()) {
            let reason = format!(
                "Deferred during quiet hours ({}–{} {}, local time {}).",
                quiet_window.start_display(),
                quiet_window.end_display(),
                tz.name(),
                local_clock.format_hhmm()
            );
            return Ok(CatalystHeartbeatDecision::DeferredQuietHours {
                catalyst_id: candidate.catalyst_id.clone(),
                reason,
                local_wall_clock: local_clock,
            });
        }

        if config.daily_budget_guard_enabled {
            if let UpstreamBudgetCheck::Exhausted {
                provider_id,
                reason,
            } = budget_snapshot.check_providers(&candidate.required_upstream_providers)
            {
                return Ok(CatalystHeartbeatDecision::DeferredBudget {
                    catalyst_id: candidate.catalyst_id.clone(),
                    provider_id,
                    reason,
                });
            }
        }

        Ok(CatalystHeartbeatDecision::Execute {
            catalyst_id: candidate.catalyst_id.clone(),
            dedupe_key: candidate.dedupe_key.clone(),
            local_wall_clock: local_clock,
        })
    }

    /// Ledger key uniquely identifying one catalyst heartbeat run per
    /// `(room_id, bot_id, catalyst_id)`.
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    pub struct CatalystRunKey {
        pub room_id: String,
        pub bot_id: String,
        pub catalyst_id: String,
    }

    /// Persisted deduplication & deferral entry mirrored in `catalyst_heartbeat_runs`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CatalystRunLedgerEntry {
        pub key: CatalystRunKey,
        pub dedupe_key: String,
        pub status: CatalystHeartbeatRunStatus,
        pub defer_reason: Option<String>,
        pub published_contribution_id: Option<String>,
        pub attempt_count: u64,
        pub first_seen_at: String,
        pub last_evaluated_at: String,
        pub completed_at: Option<String>,
    }

    /// In-memory deduplication ledger for deterministic runtime unit tests
    /// (production persistence uses SQLite `catalyst_heartbeat_runs`).
    #[derive(Debug, Default, Clone)]
    pub struct InMemoryCatalystDedupeLedger {
        entries: BTreeMap<CatalystRunKey, CatalystRunLedgerEntry>,
        completed_dedupe_keys: BTreeSet<(String, String, String)>,
    }

    impl InMemoryCatalystDedupeLedger {
        pub fn is_completed(
            &self,
            room_id: &str,
            bot_id: &str,
            catalyst_id: &str,
            dedupe_key: &str,
        ) -> bool {
            let key = CatalystRunKey {
                room_id: room_id.to_owned(),
                bot_id: bot_id.to_owned(),
                catalyst_id: catalyst_id.to_owned(),
            };
            if let Some(existing) = self.entries.get(&key) {
                if existing.status == CatalystHeartbeatRunStatus::Completed {
                    return true;
                }
            }
            self.completed_dedupe_keys.contains(&(
                room_id.to_owned(),
                bot_id.to_owned(),
                dedupe_key.to_owned(),
            ))
        }

        #[allow(clippy::too_many_arguments)]
        pub fn record_deferred(
            &mut self,
            room_id: &str,
            bot_id: &str,
            catalyst_id: &str,
            dedupe_key: &str,
            status: CatalystHeartbeatRunStatus,
            reason: &str,
            now_utc: DateTime<Utc>,
        ) -> Result<(), CatalystHeartbeatError> {
            let key = CatalystRunKey {
                room_id: room_id.to_owned(),
                bot_id: bot_id.to_owned(),
                catalyst_id: catalyst_id.to_owned(),
            };
            let now_str = now_utc.to_rfc3339_opts(SecondsFormat::Secs, true);
            if let Some(existing) = self.entries.get_mut(&key) {
                if existing.status == CatalystHeartbeatRunStatus::Completed {
                    return Err(CatalystHeartbeatError::LedgerFailure(
                        "completed catalyst heartbeat run cannot be downgraded".to_owned(),
                    ));
                }
                existing.status = status;
                existing.defer_reason = Some(reason.to_owned());
                existing.attempt_count = existing.attempt_count.saturating_add(1);
                existing.last_evaluated_at = now_str;
            } else {
                self.entries.insert(
                    key.clone(),
                    CatalystRunLedgerEntry {
                        key,
                        dedupe_key: dedupe_key.to_owned(),
                        status,
                        defer_reason: Some(reason.to_owned()),
                        published_contribution_id: None,
                        attempt_count: 1,
                        first_seen_at: now_str.clone(),
                        last_evaluated_at: now_str,
                        completed_at: None,
                    },
                );
            }
            Ok(())
        }

        pub fn record_completed(
            &mut self,
            room_id: &str,
            bot_id: &str,
            catalyst_id: &str,
            dedupe_key: &str,
            contribution_id: &str,
            now_utc: DateTime<Utc>,
        ) -> Result<(), CatalystHeartbeatError> {
            let key = CatalystRunKey {
                room_id: room_id.to_owned(),
                bot_id: bot_id.to_owned(),
                catalyst_id: catalyst_id.to_owned(),
            };
            let now_str = now_utc.to_rfc3339_opts(SecondsFormat::Secs, true);
            if let Some(existing) = self.entries.get_mut(&key) {
                if existing.status == CatalystHeartbeatRunStatus::Completed {
                    return Ok(());
                }
                existing.status = CatalystHeartbeatRunStatus::Completed;
                existing.defer_reason = None;
                existing.published_contribution_id = Some(contribution_id.to_owned());
                existing.attempt_count = existing.attempt_count.saturating_add(1);
                existing.last_evaluated_at = now_str.clone();
                existing.completed_at = Some(now_str);
            } else {
                self.entries.insert(
                    key.clone(),
                    CatalystRunLedgerEntry {
                        key,
                        dedupe_key: dedupe_key.to_owned(),
                        status: CatalystHeartbeatRunStatus::Completed,
                        defer_reason: None,
                        published_contribution_id: Some(contribution_id.to_owned()),
                        attempt_count: 1,
                        first_seen_at: now_str.clone(),
                        last_evaluated_at: now_str.clone(),
                        completed_at: Some(now_str),
                    },
                );
            }
            self.completed_dedupe_keys.insert((
                room_id.to_owned(),
                bot_id.to_owned(),
                dedupe_key.to_owned(),
            ));
            Ok(())
        }

        pub fn get(
            &self,
            room_id: &str,
            bot_id: &str,
            catalyst_id: &str,
        ) -> Option<&CatalystRunLedgerEntry> {
            self.entries.get(&CatalystRunKey {
                room_id: room_id.to_owned(),
                bot_id: bot_id.to_owned(),
                catalyst_id: catalyst_id.to_owned(),
            })
        }
    }

    /// Evaluates and executes a single catalyst heartbeat tick against
    /// `InMemoryCatalystDedupeLedger`, invoking `publish_brief` ONLY when all
    /// politeness, quiet-hours, budget, `$0` spend, and deduplication gates pass.
    #[allow(clippy::too_many_arguments)]
    pub fn run_catalyst_heartbeat_with_in_memory_ledger<F>(
        config: &CatalystHeartbeatPolicyConfig,
        bot_id: &str,
        candidate: &CatalystCandidate,
        now_utc: DateTime<Utc>,
        model_provider_alias: &str,
        estimated_cost_micros: u64,
        budget_snapshot: &UpstreamBudgetSnapshot,
        ledger: &mut InMemoryCatalystDedupeLedger,
        publish_brief: F,
    ) -> Result<CatalystHeartbeatExecutionOutcome, CatalystHeartbeatError>
    where
        F: FnOnce(&CatalystCandidate, LocalWallClock) -> Result<String, CatalystHeartbeatError>,
    {
        let already_completed = ledger.is_completed(
            &config.room_id,
            bot_id,
            &candidate.catalyst_id,
            &candidate.dedupe_key,
        );
        let decision = evaluate_catalyst_heartbeat_decision(
            config,
            candidate,
            now_utc,
            model_provider_alias,
            estimated_cost_micros,
            already_completed,
            budget_snapshot,
        )?;
        match decision {
            CatalystHeartbeatDecision::SkippedDisabled => {
                Ok(CatalystHeartbeatExecutionOutcome::SkippedDisabled)
            }
            CatalystHeartbeatDecision::SkippedPortfolioGrantRequired { catalyst_id } => Ok(
                CatalystHeartbeatExecutionOutcome::SkippedPortfolioGrantRequired { catalyst_id },
            ),
            CatalystHeartbeatDecision::NotDueYet { catalyst_id } => {
                Ok(CatalystHeartbeatExecutionOutcome::NotDueYet { catalyst_id })
            }
            CatalystHeartbeatDecision::Deduplicated { catalyst_id } => {
                Ok(CatalystHeartbeatExecutionOutcome::Deduplicated { catalyst_id })
            }
            CatalystHeartbeatDecision::DeferredQuietHours {
                catalyst_id,
                reason,
                ..
            } => {
                ledger.record_deferred(
                    &config.room_id,
                    bot_id,
                    &catalyst_id,
                    &candidate.dedupe_key,
                    CatalystHeartbeatRunStatus::DeferredQuietHours,
                    &reason,
                    now_utc,
                )?;
                Ok(CatalystHeartbeatExecutionOutcome::DeferredQuietHours {
                    catalyst_id,
                    reason,
                })
            }
            CatalystHeartbeatDecision::DeferredBudget {
                catalyst_id,
                provider_id,
                reason,
            } => {
                ledger.record_deferred(
                    &config.room_id,
                    bot_id,
                    &catalyst_id,
                    &candidate.dedupe_key,
                    CatalystHeartbeatRunStatus::DeferredBudget,
                    &reason,
                    now_utc,
                )?;
                Ok(CatalystHeartbeatExecutionOutcome::DeferredBudget {
                    catalyst_id,
                    provider_id,
                    reason,
                })
            }
            CatalystHeartbeatDecision::Execute {
                catalyst_id,
                dedupe_key,
                local_wall_clock,
            } => {
                let contribution_id = publish_brief(candidate, local_wall_clock)?;
                ledger.record_completed(
                    &config.room_id,
                    bot_id,
                    &catalyst_id,
                    &dedupe_key,
                    &contribution_id,
                    now_utc,
                )?;
                Ok(CatalystHeartbeatExecutionOutcome::Completed {
                    catalyst_id,
                    contribution_id,
                })
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};

        fn parse_utc(raw: &str) -> DateTime<Utc> {
            DateTime::parse_from_rfc3339(raw)
                .expect("valid test timestamp")
                .with_timezone(&Utc)
        }

        fn sample_fomc_candidate(scheduled_at: &str) -> CatalystCandidate {
            CatalystCandidate {
                catalyst_id: "cat_fomc_20260318".to_owned(),
                dedupe_key: "fomc:rate_decision:2026-03-18".to_owned(),
                title: "FOMC Rate Decision".to_owned(),
                ticker: None,
                is_portfolio_granted: false,
                scheduled_at_utc: parse_utc(scheduled_at),
                window_end_at_utc: None,
                required_upstream_providers: vec!["fred".to_owned(), "bls".to_owned()],
            }
        }

        #[test]
        fn room_defaults_match_d005_and_r008() {
            let owner_private =
                CatalystHeartbeatPolicyConfig::with_defaults("room_priv_1", true, false);
            assert!(owner_private.enabled);
            assert_eq!(
                owner_private.default_policy,
                CatalystHeartbeatDefaultPolicy::AutoEnabledOwnerPrivate
            );
            assert_eq!(owner_private.timezone, "UTC");
            assert_eq!(owner_private.quiet_hours_start, "22:00");
            assert_eq!(owner_private.quiet_hours_end, "07:00");
            assert!(!owner_private.include_portfolio_tickers);
            assert!(!owner_private.effective_portfolio_tickers_allowed());
            assert!(!owner_private.paid_spend_allowed);

            let shared_new =
                CatalystHeartbeatPolicyConfig::with_defaults("room_shared_1", true, true);
            assert!(!shared_new.enabled);
            assert_eq!(
                shared_new.default_policy,
                CatalystHeartbeatDefaultPolicy::OptInShared
            );

            let migrated =
                CatalystHeartbeatPolicyConfig::with_defaults("room_existing_1", false, false);
            assert!(!migrated.enabled);
            assert_eq!(
                migrated.default_policy,
                CatalystHeartbeatDefaultPolicy::OptInMigrated
            );
        }

        #[test]
        fn timezone_validation_defaults_unset_to_utc_and_rejects_traversal_and_escape_symlinks() {
            let unset = IanaTimeZone::resolve_or_utc(None).expect("unset defaults to UTC");
            assert_eq!(unset.name(), "UTC");
            let blank = IanaTimeZone::resolve_or_utc(Some("   ")).expect("blank defaults to UTC");
            assert_eq!(blank.name(), "UTC");

            for bad in [
                "../etc/passwd",
                "/etc/passwd",
                "America/../UTC",
                "America/./New_York",
                "posix/UTC",
                "right/America/New_York",
                "NotAReal/Timezone_999",
                "America/New_York\0",
                "A",
            ] {
                assert!(
                    IanaTimeZone::parse_and_load(bad).is_err(),
                    "expected invalid timezone '{bad}' to be rejected"
                );
            }

            // Symlink escaping zoneinfo root must be rejected fail-closed.
            #[cfg(unix)]
            {
                let base = std::env::temp_dir()
                    .join(format!("tq-tzif-escape-test-{}", std::process::id()));
                let _ = fs::remove_dir_all(&base);
                let zone_root = base.join("zoneinfo");
                let area = zone_root.join("Custom");
                fs::create_dir_all(&area).expect("create zoneinfo dir");
                let outside_file = base.join("outside_tz");
                fs::write(&outside_file, b"TZif2").expect("write outside file");
                std::os::unix::fs::symlink(&outside_file, area.join("Escape"))
                    .expect("create escape symlink");

                let res = IanaTimeZone::parse_and_load_from_dir("Custom/Escape", &zone_root);
                let _ = fs::remove_dir_all(&base);
                assert!(res.is_err(), "escaping symlink must fail closed");
            }
        }

        #[test]
        fn quiet_hours_utc_boundaries_22_00_to_07_00() {
            let tz = IanaTimeZone::utc();
            let window = QuietHoursWindow::default();

            assert!(!window.contains_utc(parse_utc("2026-03-10T21:59:59Z"), &tz));
            assert!(window.contains_utc(parse_utc("2026-03-10T22:00:00Z"), &tz));
            assert!(window.contains_utc(parse_utc("2026-03-11T00:00:00Z"), &tz));
            assert!(window.contains_utc(parse_utc("2026-03-11T06:59:59Z"), &tz));
            assert!(!window.contains_utc(parse_utc("2026-03-11T07:00:00Z"), &tz));
            assert!(!window.contains_utc(parse_utc("2026-03-11T14:30:00Z"), &tz));
        }

        #[test]
        fn dst_spring_forward_and_fall_back_america_new_york() {
            let ny = IanaTimeZone::parse_and_load("America/New_York")
                .expect("load America/New_York TZif");
            let window = QuietHoursWindow::default(); // 22:00–07:00 local

            // Day before spring-forward (2026-03-07, EST = UTC-5):
            // 11:30Z = 06:30 EST -> quiet; 12:00Z = 07:00 EST -> active.
            let pre_spring_quiet = ny.local_wall_clock(parse_utc("2026-03-07T11:30:00Z"));
            assert_eq!((pre_spring_quiet.hour, pre_spring_quiet.minute), (6, 30));
            assert!(!pre_spring_quiet.is_dst);
            assert!(window.contains_utc(parse_utc("2026-03-07T11:30:00Z"), &ny));
            assert!(!window.contains_utc(parse_utc("2026-03-07T12:00:00Z"), &ny));

            // Spring-forward day (2026-03-08, EDT = UTC-4 after 07:00Z):
            // 10:59Z = 06:59 EDT -> quiet; 11:00Z = 07:00 EDT -> active!
            let spring_before_end = ny.local_wall_clock(parse_utc("2026-03-08T10:59:00Z"));
            assert_eq!((spring_before_end.hour, spring_before_end.minute), (6, 59));
            assert!(spring_before_end.is_dst);
            assert!(window.contains_utc(parse_utc("2026-03-08T10:59:00Z"), &ny));

            let spring_at_end = ny.local_wall_clock(parse_utc("2026-03-08T11:00:00Z"));
            assert_eq!((spring_at_end.hour, spring_at_end.minute), (7, 0));
            assert!(spring_at_end.is_dst);
            assert!(!window.contains_utc(parse_utc("2026-03-08T11:00:00Z"), &ny));

            // Evening after spring-forward: 02:00Z on 2026-03-09 = 22:00 EDT -> quiet.
            assert!(window.contains_utc(parse_utc("2026-03-09T02:00:00Z"), &ny));
            assert!(!window.contains_utc(parse_utc("2026-03-09T01:59:00Z"), &ny));

            // Fall-back day (2026-11-01, EST = UTC-5 after 06:00Z):
            // 11:30Z = 06:30 EST -> STILL quiet (would be 07:30 in EDT!).
            let fall_still_quiet = ny.local_wall_clock(parse_utc("2026-11-01T11:30:00Z"));
            assert_eq!((fall_still_quiet.hour, fall_still_quiet.minute), (6, 30));
            assert!(!fall_still_quiet.is_dst);
            assert!(window.contains_utc(parse_utc("2026-11-01T11:30:00Z"), &ny));

            // 12:00Z = 07:00 EST -> active.
            let fall_at_end = ny.local_wall_clock(parse_utc("2026-11-01T12:00:00Z"));
            assert_eq!((fall_at_end.hour, fall_at_end.minute), (7, 0));
            assert!(!fall_at_end.is_dst);
            assert!(!window.contains_utc(parse_utc("2026-11-01T12:00:00Z"), &ny));

            // Evening after fall-back: 02:30Z on 2026-11-02 = 21:30 EST -> active;
            // 03:00Z on 2026-11-02 = 22:00 EST -> quiet.
            assert!(!window.contains_utc(parse_utc("2026-11-02T02:30:00Z"), &ny));
            assert!(window.contains_utc(parse_utc("2026-11-02T03:00:00Z"), &ny));

            // Far-future year 2045 (tests POSIX TZ footer rule beyond explicit TZif transitions):
            // 2045-03-12 is 2nd Sunday of March (spring forward to EDT);
            // 11:00Z = 07:00 EDT -> active.
            let future_edt = ny.local_wall_clock(parse_utc("2045-03-12T11:00:00Z"));
            assert_eq!((future_edt.hour, future_edt.minute), (7, 0));
            assert!(future_edt.is_dst);
            // 2045-11-05 is 1st Sunday of November (fall back to EST);
            // 11:30Z = 06:30 EST -> quiet.
            let future_est = ny.local_wall_clock(parse_utc("2045-11-05T11:30:00Z"));
            assert_eq!((future_est.hour, future_est.minute), (6, 30));
            assert!(!future_est.is_dst);
        }

        #[test]
        fn quiet_hours_and_budget_defer_with_zero_outbound_calls_then_deduplicate_after_completion()
        {
            let mut config =
                CatalystHeartbeatPolicyConfig::with_defaults("room_owner_priv", true, false);
            config.timezone = "America/New_York".to_owned();

            let candidate = sample_fomc_candidate("2026-03-18T18:00:00Z");
            let mut ledger = InMemoryCatalystDedupeLedger::default();
            let outbound_calls = AtomicUsize::new(0);

            // 1. Inside America/New_York quiet hours (2026-03-17T03:30:00Z = 23:30 EDT):
            //    Must record deferred_quiet_hours with ZERO outbound calls.
            let healthy_budget = UpstreamBudgetSnapshot::default()
                .with_remaining("fred", 100)
                .with_remaining("bls", 20);
            let res_quiet = run_catalyst_heartbeat_with_in_memory_ledger(
                &config,
                "bot_mara",
                &candidate,
                parse_utc("2026-03-17T03:30:00Z"),
                "local_anvil",
                0,
                &healthy_budget,
                &mut ledger,
                |_, _| {
                    outbound_calls.fetch_add(1, Ordering::SeqCst);
                    Ok("msg_should_not_publish".to_owned())
                },
            )
            .expect("quiet deferral");
            assert!(matches!(
                res_quiet,
                CatalystHeartbeatExecutionOutcome::DeferredQuietHours { .. }
            ));
            assert_eq!(outbound_calls.load(Ordering::SeqCst), 0);
            assert_eq!(
                ledger
                    .get("room_owner_priv", "bot_mara", "cat_fomc_20260318")
                    .expect("ledger row")
                    .status,
                CatalystHeartbeatRunStatus::DeferredQuietHours
            );

            // 2. After quiet hours end (2026-03-17T12:00:00Z = 08:00 EDT), but BLS quota exhausted:
            //    Must record deferred_budget with ZERO outbound calls.
            let exhausted_budget = UpstreamBudgetSnapshot::default()
                .with_remaining("fred", 100)
                .with_remaining("bls", 0);
            let res_budget = run_catalyst_heartbeat_with_in_memory_ledger(
                &config,
                "bot_mara",
                &candidate,
                parse_utc("2026-03-17T12:00:00Z"),
                "local_anvil",
                0,
                &exhausted_budget,
                &mut ledger,
                |_, _| {
                    outbound_calls.fetch_add(1, Ordering::SeqCst);
                    Ok("msg_should_not_publish".to_owned())
                },
            )
            .expect("budget deferral");
            assert!(matches!(
                res_budget,
                CatalystHeartbeatExecutionOutcome::DeferredBudget { ref provider_id, .. }
                if provider_id == "bls"
            ));
            assert_eq!(outbound_calls.load(Ordering::SeqCst), 0);
            let entry = ledger
                .get("room_owner_priv", "bot_mara", "cat_fomc_20260318")
                .expect("ledger row");
            assert_eq!(entry.status, CatalystHeartbeatRunStatus::DeferredBudget);
            assert_eq!(entry.attempt_count, 2);

            // 3. Budget replenished outside quiet hours: fires ONCE and persists completed.
            let res_ok = run_catalyst_heartbeat_with_in_memory_ledger(
                &config,
                "bot_mara",
                &candidate,
                parse_utc("2026-03-17T13:00:00Z"),
                "local_anvil",
                0,
                &healthy_budget,
                &mut ledger,
                |_, _| {
                    outbound_calls.fetch_add(1, Ordering::SeqCst);
                    Ok("msg_cat_brief_001".to_owned())
                },
            )
            .expect("completed run");
            assert_eq!(
                res_ok,
                CatalystHeartbeatExecutionOutcome::Completed {
                    catalyst_id: "cat_fomc_20260318".to_owned(),
                    contribution_id: "msg_cat_brief_001".to_owned(),
                }
            );
            assert_eq!(outbound_calls.load(Ordering::SeqCst), 1);

            // 4. Retry / restart with same (room_id, bot_id, catalyst_id):
            //    Must deduplicate and NEVER publish a duplicate brief!
            let res_dedupe = run_catalyst_heartbeat_with_in_memory_ledger(
                &config,
                "bot_mara",
                &candidate,
                parse_utc("2026-03-17T14:00:00Z"),
                "local_anvil",
                0,
                &healthy_budget,
                &mut ledger,
                |_, _| {
                    outbound_calls.fetch_add(1, Ordering::SeqCst);
                    Ok("msg_duplicate_must_not_happen".to_owned())
                },
            )
            .expect("deduplicated run");
            assert_eq!(
                res_dedupe,
                CatalystHeartbeatExecutionOutcome::Deduplicated {
                    catalyst_id: "cat_fomc_20260318".to_owned(),
                }
            );
            assert_eq!(outbound_calls.load(Ordering::SeqCst), 1);
        }

        #[test]
        fn paid_spend_and_ungranted_portfolio_tickers_fail_closed() {
            let mut config =
                CatalystHeartbeatPolicyConfig::with_defaults("room_owner_priv", true, false);
            let candidate = sample_fomc_candidate("2026-03-18T18:00:00Z");
            let healthy = UpstreamBudgetSnapshot::default().with_remaining("fred", 10);
            let mut ledger = InMemoryCatalystDedupeLedger::default();
            let calls = AtomicUsize::new(0);

            // Paid provider rejected
            let err = run_catalyst_heartbeat_with_in_memory_ledger(
                &config,
                "bot_mara",
                &candidate,
                parse_utc("2026-03-17T14:00:00Z"),
                "openrouter",
                0,
                &healthy,
                &mut ledger,
                |_, _| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok("msg_x".to_owned())
                },
            );
            assert!(matches!(
                err,
                Err(CatalystHeartbeatError::PaidSpendForbidden(_))
            ));
            assert_eq!(calls.load(Ordering::SeqCst), 0);

            // Non-zero cost rejected
            let err_cost = evaluate_catalyst_heartbeat_decision(
                &config,
                &candidate,
                parse_utc("2026-03-17T14:00:00Z"),
                "local_anvil",
                1,
                false,
                &healthy,
            );
            assert!(matches!(
                err_cost,
                Err(CatalystHeartbeatError::PaidSpendForbidden(_))
            ));

            // Portfolio-granted ticker skipped unless BOTH include_portfolio_tickers AND grant active
            let mut portfolio_candidate = sample_fomc_candidate("2026-03-18T18:00:00Z");
            portfolio_candidate.catalyst_id = "cat_sec_nvda_20260318".to_owned();
            portfolio_candidate.ticker = Some("NVDA".to_owned());
            portfolio_candidate.is_portfolio_granted = true;

            let skipped = evaluate_catalyst_heartbeat_decision(
                &config,
                &portfolio_candidate,
                parse_utc("2026-03-17T14:00:00Z"),
                "local_anvil",
                0,
                false,
                &healthy,
            )
            .expect("skip without grant");
            assert!(matches!(
                skipped,
                CatalystHeartbeatDecision::SkippedPortfolioGrantRequired { .. }
            ));

            // Even if include_portfolio_tickers is true, missing PRD-13 grant still skips!
            config.include_portfolio_tickers = true;
            config.portfolio_grant_active = false;
            let still_skipped = evaluate_catalyst_heartbeat_decision(
                &config,
                &portfolio_candidate,
                parse_utc("2026-03-17T14:00:00Z"),
                "local_anvil",
                0,
                false,
                &healthy,
            )
            .expect("still skip without active grant");
            assert!(matches!(
                still_skipped,
                CatalystHeartbeatDecision::SkippedPortfolioGrantRequired { .. }
            ));

            // With active PRD-13 grant, candidate executes.
            config.portfolio_grant_active = true;
            let allowed = evaluate_catalyst_heartbeat_decision(
                &config,
                &portfolio_candidate,
                parse_utc("2026-03-17T14:00:00Z"),
                "local_anvil",
                0,
                false,
                &healthy,
            )
            .expect("allowed with active grant");
            assert!(matches!(allowed, CatalystHeartbeatDecision::Execute { .. }));
        }
    }
}

pub use catalyst_heartbeat::{
    CatalystCandidate, CatalystHeartbeatDecision, CatalystHeartbeatDefaultPolicy,
    CatalystHeartbeatError, CatalystHeartbeatExecutionOutcome, CatalystHeartbeatPolicyConfig,
    CatalystHeartbeatRunStatus, CatalystRunKey, CatalystRunLedgerEntry,
    DEFAULT_CATALYST_LEAD_TIME_HOURS, DEFAULT_CATALYST_TIMEZONE, DEFAULT_QUIET_HOURS_END,
    DEFAULT_QUIET_HOURS_START, DEFAULT_ZONEINFO_DIR, IanaTimeZone, InMemoryCatalystDedupeLedger,
    LocalWallClock, MAX_CATALYST_LEAD_TIME_HOURS, MIN_CATALYST_LEAD_TIME_HOURS, QuietHoursWindow,
    UpstreamBudgetCheck, UpstreamBudgetSnapshot, default_catalyst_heartbeat_policy,
    enforce_zero_paid_spend, evaluate_catalyst_heartbeat_decision, parse_hhmm,
    run_catalyst_heartbeat_with_in_memory_ledger, validate_iana_name_syntax,
};
