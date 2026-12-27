//! Bounded `APPROVE ONCE` auto-resumption coordinator (`terminalq-09-runtime-live-wiring:T907`).
//!
//! Implements `D-C3` and `D001`:
//! - After a human owner records an explicit `approve` / `approve_once` decision,
//!   automatically resumes the blocked `BotRun` or disclosure continuation.
//! - Waits up to a bounded [`DEFAULT_APPROVAL_RESUME_WAIT`] (`1500ms` by default;
//!   configurable in tests) inline:
//!   - Fast path (`<= inline_wait`): returns [`ApprovalResumeDispatch::CompletedInline`]
//!     with the atomically consumed approval (`status = "consumed"`, `uses_consumed = 1`),
//!     `resumed_turn_id`, `resumed_run_id`, and `published_contribution_id`.
//!   - Slow path (`> inline_wait`): returns [`ApprovalResumeDispatch::InProgress`]
//!     with `resumed_turn_id`, `resumed_run_id`, and `published_contribution_id = None`
//!     while the background task completes atomically and delivers `contribution.created`
//!     and `approval.resolved` over durable SSE.
//! - Never notifies live subscribers until the SQLite `BEGIN IMMEDIATE` transaction
//!   commits cleanly.

#![forbid(unsafe_code)]

use chrono::{DateTime, SecondsFormat, Utc};
use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use terminalq_domain::approval::ApprovalId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_store::approvals::{
    ApprovalRecord, ApprovalStore, ApprovalStoreError, ConsumeAndPublishApprovalFollowupCommand,
};
use terminalq_store::disclosures::{DisclosureStore, DisclosureStoreError, PrivacyDurableEvent};
use terminalq_store::events::{DurableEvent, EventStore, EventStoreError};
use tokio::sync::oneshot;

/// Default bounded inline wait for `APPROVE ONCE` auto-resumption (`D001`).
pub const DEFAULT_APPROVAL_RESUME_WAIT: Duration = Duration::from_millis(1_500);

/// Boxed async continuation future returned by [`ApprovalContinuationExecutor::execute`].
pub type BoxedApprovalContinuationFuture =
    Pin<Box<dyn Future<Output = Result<ApprovalFollowupContent, ApprovalResumeError>> + Send>>;

/// Boxed async continuation future returned by [`DisclosureContinuationHook::on_approved`].
pub type BoxedDisclosureContinuationFuture =
    Pin<Box<dyn Future<Output = Result<(), ApprovalResumeError>> + Send>>;

/// Follow-up contribution produced by a resumed bot run after single-use approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalFollowupContent {
    pub contribution_kind: String,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub stance: Option<String>,
}

/// Read-only context handed to an [`ApprovalContinuationExecutor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalResumeContext {
    pub approval: ApprovalRecord,
    pub owner_principal_id: PrincipalId,
}

/// Async continuation runner invoked when an `APPROVE ONCE` decision unlocks a
/// blocked `BotRun`.
pub trait ApprovalContinuationExecutor: Send + Sync {
    fn execute(&self, ctx: ApprovalResumeContext) -> BoxedApprovalContinuationFuture;
}

/// Optional async hook invoked when an owner approves a disclosure proposal
/// with `approve_once` to continue a blocked disclosure run.
pub trait DisclosureContinuationHook: Send + Sync {
    fn on_approved(
        &self,
        room_id: RoomId,
        source_run_id: String,
        published_contribution_id: Option<String>,
    ) -> BoxedDisclosureContinuationFuture;
}

/// Post-commit durable event publication sink bridged by the API layer into
/// live SSE subscribers.
pub trait ApprovalEventSink: Send + Sync {
    fn publish_committed(&self, events: Vec<DurableEvent>);

    /// Signals live subscribers on `room_id` to resynchronize from snapshot
    /// when a post-commit durable event range read fails (`F-008`).
    fn on_publish_error(&self, _room_id: &RoomId) {}
}

/// Post-commit privacy/disclosure durable event sink bridged by the API layer
/// so both fast-path and slow-path disclosure continuations deliver committed
/// `botrun.status` frames over live SSE (`F-010`).
pub trait DisclosureEventSink: Send + Sync {
    fn publish_privacy_event(&self, event: &PrivacyDurableEvent);
}

/// Deterministic local/synthetic follow-up executor used by default when no
/// custom live executor is injected.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultSyntheticApprovalExecutor;

impl ApprovalContinuationExecutor for DefaultSyntheticApprovalExecutor {
    fn execute(&self, ctx: ApprovalResumeContext) -> BoxedApprovalContinuationFuture {
        Box::pin(async move {
            let bot_name = ctx.approval.requester_display_name.trim();
            let title = format!("{bot_name} follow-up after single-use approval");
            let summary = format!(
                "Completed approved action ({}) using {}@{}.",
                ctx.approval.action_summary.trim(),
                ctx.approval.binding.tool_id,
                ctx.approval.binding.tool_version,
            );
            let body = format!(
                "{} resumed run {} after single-use approval {} and completed: {} ({}).",
                bot_name,
                ctx.approval.run_id,
                ctx.approval.approval_id,
                ctx.approval.purpose.trim(),
                ctx.approval.affected_resource_summary.trim(),
            );
            Ok(ApprovalFollowupContent {
                contribution_kind: "dispatch".to_owned(),
                title,
                summary,
                body,
                stance: Some("neutral".to_owned()),
            })
        })
    }
}

/// Completed atomic resumption result returned when the follow-up settles within
/// the configured inline wait bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalResumeCompleted {
    pub approval: ApprovalRecord,
    pub resumed_turn_id: String,
    pub resumed_run_id: String,
    pub published_contribution_id: String,
    pub parent_contribution_id: Option<String>,
    pub root_contribution_id: Option<String>,
    pub first_event_sequence: i64,
    pub last_event_sequence: i64,
}

/// Outcome of dispatching an `APPROVE ONCE` auto-resume request.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalResumeDispatch {
    /// No blocked `awaiting_approval` run was eligible for automatic resumption.
    NotApplicable,
    /// Continuation completed and committed atomically within `inline_wait`.
    CompletedInline(ApprovalResumeCompleted),
    /// Continuation exceeded `inline_wait` and continues in the background;
    /// follow-up contribution and `approval.resolved` will stream over durable SSE.
    InProgress {
        resumed_turn_id: String,
        resumed_run_id: String,
    },
}

/// Outcome of dispatching a disclosure `approve_once` auto-resume request.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum DisclosureResumeDispatch {
    /// Blocked run resumption settled within `inline_wait`.
    CompletedInline {
        resumed_run_id: String,
        run_resumed: bool,
        botrun_event: Option<PrivacyDurableEvent>,
    },
    /// Continuation exceeded `inline_wait` and continues in the background.
    InProgress { resumed_run_id: String },
}

/// Controlled errors returned by [`ApprovalAutoResumer`].
#[derive(Debug)]
pub enum ApprovalResumeError {
    ApprovalStore(ApprovalStoreError),
    DisclosureStore(DisclosureStoreError),
    EventStore(EventStoreError),
    Executor(String),
    InvalidIdentifier(&'static str),
    BackgroundTaskAborted,
}

impl fmt::Display for ApprovalResumeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApprovalStore(err) => err.fmt(f),
            Self::DisclosureStore(err) => err.fmt(f),
            Self::EventStore(err) => err.fmt(f),
            Self::Executor(detail) => write!(f, "approval continuation executor failed: {detail}"),
            Self::InvalidIdentifier(field) => write!(f, "invalid identifier in {field}"),
            Self::BackgroundTaskAborted => {
                f.write_str("approval auto-resume background task terminated unexpectedly")
            }
        }
    }
}

impl std::error::Error for ApprovalResumeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ApprovalStore(err) => Some(err),
            Self::DisclosureStore(err) => Some(err),
            Self::EventStore(err) => Some(err),
            Self::Executor(_) | Self::InvalidIdentifier(_) | Self::BackgroundTaskAborted => None,
        }
    }
}

impl From<ApprovalStoreError> for ApprovalResumeError {
    fn from(value: ApprovalStoreError) -> Self {
        Self::ApprovalStore(value)
    }
}

impl From<DisclosureStoreError> for ApprovalResumeError {
    fn from(value: DisclosureStoreError) -> Self {
        Self::DisclosureStore(value)
    }
}

impl From<EventStoreError> for ApprovalResumeError {
    fn from(value: EventStoreError) -> Self {
        Self::EventStore(value)
    }
}

/// RAII guard removing an `approval_id` from the in-flight deduplication set
/// when a continuation task finishes, fails, or aborts (`F-002`).
struct InFlightGuard {
    in_flight: Arc<Mutex<HashSet<String>>>,
    approval_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.in_flight.lock() {
            guard.remove(&self.approval_id);
        }
    }
}

/// Bounded-wait auto-resumer for `APPROVE ONCE` tool approvals and disclosure
/// proposals (`D-C3`, `D001`).
#[derive(Clone)]
pub struct ApprovalAutoResumer {
    approval_store: ApprovalStore,
    event_store: EventStore,
    inline_wait: Duration,
    executor: Arc<dyn ApprovalContinuationExecutor>,
    disclosure_hook: Option<Arc<dyn DisclosureContinuationHook>>,
    event_sink: Option<Arc<dyn ApprovalEventSink>>,
    disclosure_event_sink: Option<Arc<dyn DisclosureEventSink>>,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    in_flight: Arc<Mutex<HashSet<String>>>,
    disclosure_in_flight: Arc<Mutex<HashSet<String>>>,
}

impl ApprovalAutoResumer {
    /// Creates an auto-resumer with the production `1500ms` inline wait bound
    /// and deterministic synthetic fallback executor.
    pub fn new(approval_store: ApprovalStore, event_store: EventStore) -> Self {
        Self {
            approval_store,
            event_store,
            inline_wait: DEFAULT_APPROVAL_RESUME_WAIT,
            executor: Arc::new(DefaultSyntheticApprovalExecutor),
            disclosure_hook: None,
            event_sink: None,
            disclosure_event_sink: None,
            clock: Arc::new(|| DateTime::<Utc>::from(SystemTime::now())),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            disclosure_in_flight: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Overrides the bounded inline wait duration (defaults to `1500ms`).
    pub fn with_inline_wait(mut self, wait: Duration) -> Self {
        self.inline_wait = wait;
        self
    }

    /// Installs a custom continuation executor (e.g., live runtime adapter or
    /// deterministic fast/slow test executor).
    pub fn with_executor(mut self, executor: Arc<dyn ApprovalContinuationExecutor>) -> Self {
        self.executor = executor;
        self
    }

    /// Installs an optional disclosure continuation hook invoked on `approve_once`.
    pub fn with_disclosure_hook(mut self, hook: Arc<dyn DisclosureContinuationHook>) -> Self {
        self.disclosure_hook = Some(hook);
        self
    }

    /// Returns `true` if a custom [`DisclosureContinuationHook`] is configured.
    pub fn has_disclosure_hook(&self) -> bool {
        self.disclosure_hook.is_some()
    }

    /// Bridges post-commit durable events into live SSE subscribers.
    pub fn with_event_sink(mut self, sink: Arc<dyn ApprovalEventSink>) -> Self {
        self.event_sink = Some(sink);
        self
    }

    /// Bridges post-commit disclosure `botrun.status` events into live SSE
    /// subscribers on both fast and slow paths (`F-010`).
    pub fn with_disclosure_event_sink(mut self, sink: Arc<dyn DisclosureEventSink>) -> Self {
        self.disclosure_event_sink = Some(sink);
        self
    }

    /// Overrides the wall clock for deterministic timestamps.
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    pub const fn inline_wait(&self) -> Duration {
        self.inline_wait
    }

    /// Publishes committed durable events strictly after `after_sequence` for
    /// `room_id` to the configured [`ApprovalEventSink`], if any.
    pub async fn publish_committed_after(
        &self,
        room_id: &RoomId,
        after_sequence: i64,
    ) -> Result<usize, ApprovalResumeError> {
        let Some(ref sink) = self.event_sink else {
            return Ok(0);
        };
        let events = self
            .event_store
            .committed_after(room_id, after_sequence)
            .await?;
        let count = events.len();
        if !events.is_empty() {
            sink.publish_committed(events);
        }
        Ok(count)
    }

    /// Triggers automatic resumption for a freshly `approved` single-use tool
    /// approval and waits up to [`Self::inline_wait`] for atomic settlement.
    ///
    /// Always enforces `awaiting_approval` and preflight invariants before
    /// invoking any continuation executor (`F-003`), deduplicates concurrent
    /// retries per `approval_id` (`F-002`), and atomically settles background
    /// failures rather than discarding errors (`F-002`).
    pub async fn trigger_approval_resume(
        &self,
        approval: &ApprovalRecord,
        owner_principal_id: &PrincipalId,
    ) -> Result<ApprovalResumeDispatch, ApprovalResumeError> {
        let approval_id = ApprovalId::parse(&approval.approval_id)
            .map_err(|_| ApprovalResumeError::InvalidIdentifier("approval.approval_id"))?;
        let now = (self.clock)().to_rfc3339_opts(SecondsFormat::Secs, true);

        // Enforce preflight invariants BEFORE spawning or invoking any executor (F-003).
        let Some(_preflight) = self
            .approval_store
            .prepare_approval_resume_preflight(&approval_id, owner_principal_id, &now)
            .await?
        else {
            return Ok(ApprovalResumeDispatch::NotApplicable);
        };

        let resumed_turn_id = approval.turn_id.clone();
        let resumed_run_id = approval.run_id.clone();

        // Deduplicate concurrent retries for the same approval_id (F-002).
        {
            let mut guard = self
                .in_flight
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if !guard.insert(approval.approval_id.clone()) {
                return Ok(ApprovalResumeDispatch::InProgress {
                    resumed_turn_id,
                    resumed_run_id,
                });
            }
        }
        let in_flight_guard = InFlightGuard {
            in_flight: Arc::clone(&self.in_flight),
            approval_id: approval.approval_id.clone(),
        };

        let ctx = ApprovalResumeContext {
            approval: approval.clone(),
            owner_principal_id: owner_principal_id.clone(),
        };

        let approval_store = self.approval_store.clone();
        let event_store = self.event_store.clone();
        let executor = Arc::clone(&self.executor);
        let event_sink = self.event_sink.clone();
        let clock = Arc::clone(&self.clock);
        let owner_for_task = owner_principal_id.clone();
        let approval_id_for_task = approval_id.clone();

        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let outcome = run_approval_continuation(
                approval_store.clone(),
                event_store.clone(),
                executor,
                event_sink.clone(),
                Arc::clone(&clock),
                approval_id_for_task.clone(),
                owner_for_task.clone(),
                ctx,
            )
            .await;
            match outcome {
                Ok(completed) => {
                    drop(in_flight_guard);
                    let _ = tx.send(Ok(completed));
                }
                Err(err) => {
                    let is_executor_err = matches!(err, ApprovalResumeError::Executor(_));
                    let err_detail = err.to_string();
                    let occurred_at = (clock)().to_rfc3339_opts(SecondsFormat::Secs, true);
                    if !tx.is_closed() && is_executor_err {
                        let _ = approval_store
                            .record_inline_continuation_failure_audit(
                                &approval_id_for_task,
                                &owner_for_task,
                                "approval_resume_failed",
                                "Inline approval auto-resume continuation failed; approval remains retryable.",
                                &occurred_at,
                            )
                            .await;
                    }
                    if !tx.is_closed() {
                        drop(in_flight_guard);
                        if tx.send(Err(err)).is_ok() {
                            return;
                        }
                    } else {
                        drop(in_flight_guard);
                    }
                    // HTTP inline wait already elapsed; atomically settle background
                    // failure so no approval is stranded and errors never vanish silently (F-002).
                    if let Ok(Some(receipt)) = approval_store
                        .fail_approval_continuation_in_background(
                            &approval_id_for_task,
                            &owner_for_task,
                            "approval_resume_failed",
                            &err_detail,
                            &occurred_at,
                        )
                        .await
                    {
                        if let Some(ref sink) = event_sink {
                            match event_store
                                .committed_range(
                                    &receipt.room_id,
                                    receipt.first_event_sequence,
                                    receipt.last_event_sequence,
                                )
                                .await
                            {
                                Ok(events) if !events.is_empty() => {
                                    sink.publish_committed(events);
                                }
                                Ok(_) => {}
                                Err(_) => {
                                    sink.on_publish_error(&receipt.room_id);
                                }
                            }
                        }
                    }
                }
            }
        });

        match tokio::time::timeout(self.inline_wait, rx).await {
            Ok(Ok(Ok(completed))) => Ok(ApprovalResumeDispatch::CompletedInline(completed)),
            Ok(Ok(Err(err))) => Err(err),
            Ok(Err(_)) => Err(ApprovalResumeError::BackgroundTaskAborted),
            Err(_elapsed) => Ok(ApprovalResumeDispatch::InProgress {
                resumed_turn_id,
                resumed_run_id,
            }),
        }
    }

    /// Triggers automatic resumption for a blocked run associated with an
    /// approved disclosure proposal (`approve_once`), waiting up to
    /// [`Self::inline_wait`] inline before continuing in the background.
    ///
    /// Deduplicates concurrent retries per `disclosure_id`, publishes committed
    /// `botrun.status` frames over [`DisclosureEventSink`] on both fast and slow
    /// paths, and atomically fails the blocked run + emits `botrun.status(failed)`
    /// if a background continuation fails after timeout (`F-010`).
    pub async fn trigger_disclosure_resume(
        &self,
        disclosure_store: &DisclosureStore,
        disclosure_id: &str,
        room_id: &RoomId,
        source_run_id: &str,
        published_contribution_id: Option<&str>,
    ) -> Result<DisclosureResumeDispatch, ApprovalResumeError> {
        // Deduplicate concurrent retries for the same disclosure_id (F-010).
        {
            let mut guard = self
                .disclosure_in_flight
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if !guard.insert(disclosure_id.to_owned()) {
                return Ok(DisclosureResumeDispatch::InProgress {
                    resumed_run_id: source_run_id.to_owned(),
                });
            }
        }
        let in_flight_guard = InFlightGuard {
            in_flight: Arc::clone(&self.disclosure_in_flight),
            approval_id: disclosure_id.to_owned(),
        };

        let store = disclosure_store.clone();
        let room_id_owned = room_id.clone();
        let source_run_owned = source_run_id.to_owned();
        let published_owned = published_contribution_id.map(str::to_owned);
        let hook = self.disclosure_hook.clone();
        let disclosure_sink = self.disclosure_event_sink.clone();
        let clock = Arc::clone(&self.clock);

        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let outcome: Result<(bool, Option<PrivacyDurableEvent>), ApprovalResumeError> = async {
                if let Some(ref continuation) = hook {
                    continuation
                        .on_approved(
                            room_id_owned.clone(),
                            source_run_owned.clone(),
                            published_owned.clone(),
                        )
                        .await?;
                }
                let now = (clock)().to_rfc3339_opts(SecondsFormat::Secs, true);
                let result = store
                    .complete_blocked_run_after_disclosure(
                        &room_id_owned,
                        &source_run_owned,
                        published_owned.as_deref(),
                        &now,
                    )
                    .await?;
                Ok(result)
            }
            .await;

            match outcome {
                Ok((run_resumed, botrun_event)) => {
                    if let (Some(sink), Some(evt)) =
                        (disclosure_sink.as_ref(), botrun_event.as_ref())
                    {
                        sink.publish_privacy_event(evt);
                    }
                    drop(in_flight_guard);
                    let _ = tx.send(Ok((run_resumed, botrun_event)));
                }
                Err(err) => {
                    let err_detail = err.to_string();
                    let occurred_at = (clock)().to_rfc3339_opts(SecondsFormat::Secs, true);
                    let mut guard = Some(in_flight_guard);
                    if !tx.is_closed() {
                        drop(guard.take());
                        if tx.send(Err(err)).is_ok() {
                            return;
                        }
                    }
                    // HTTP inline wait already elapsed; atomically fail the blocked
                    // BotRun and publish `botrun.status(failed)` over SSE (`F-010`).
                    if let Ok(Some(ref failed_evt)) = store
                        .fail_blocked_run_after_disclosure(
                            &room_id_owned,
                            &source_run_owned,
                            "disclosure_resume_failed",
                            &err_detail,
                            &occurred_at,
                        )
                        .await
                    {
                        if let Some(ref sink) = disclosure_sink {
                            sink.publish_privacy_event(failed_evt);
                        }
                    }
                    drop(guard);
                }
            }
        });

        match tokio::time::timeout(self.inline_wait, rx).await {
            Ok(Ok(Ok((run_resumed, botrun_event)))) => {
                Ok(DisclosureResumeDispatch::CompletedInline {
                    resumed_run_id: source_run_id.to_owned(),
                    run_resumed,
                    botrun_event,
                })
            }
            Ok(Ok(Err(err))) => Err(err),
            Ok(Err(_)) => Err(ApprovalResumeError::BackgroundTaskAborted),
            Err(_elapsed) => Ok(DisclosureResumeDispatch::InProgress {
                resumed_run_id: source_run_id.to_owned(),
            }),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_approval_continuation(
    approval_store: ApprovalStore,
    event_store: EventStore,
    executor: Arc<dyn ApprovalContinuationExecutor>,
    event_sink: Option<Arc<dyn ApprovalEventSink>>,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    approval_id: ApprovalId,
    owner_principal_id: PrincipalId,
    ctx: ApprovalResumeContext,
) -> Result<ApprovalResumeCompleted, ApprovalResumeError> {
    // Re-validate approval, awaiting run state, execution_generation, and live
    // service_binding invariants immediately before invoking executor (F-003).
    let preflight_at = (clock)().to_rfc3339_opts(SecondsFormat::Secs, true);
    let Some(preflight) = approval_store
        .prepare_approval_resume_preflight(&approval_id, &owner_principal_id, &preflight_at)
        .await?
    else {
        return Err(ApprovalResumeError::Executor(
            "owning bot run is no longer awaiting approval".to_owned(),
        ));
    };

    let followup = executor.execute(ctx).await?;
    let occurred_at = (clock)().to_rfc3339_opts(SecondsFormat::Secs, true);

    let receipt = approval_store
        .consume_and_publish_followup(ConsumeAndPublishApprovalFollowupCommand {
            approval_id,
            expected_owner: owner_principal_id,
            expected_execution_generation: Some(preflight.execution_generation),
            expected_service_binding_id: preflight.service_binding_id,
            contribution_kind: followup.contribution_kind,
            title: followup.title,
            summary: followup.summary,
            body: followup.body,
            stance: followup.stance,
            occurred_at,
        })
        .await?;

    // Publish committed durable events strictly AFTER SQLite commit; if reading
    // committed_range fails, force subscriber resync instead of silently skipping (F-008).
    if let Some(ref sink) = event_sink {
        match event_store
            .committed_range(
                &receipt.room_id,
                receipt.first_event_sequence,
                receipt.last_event_sequence,
            )
            .await
        {
            Ok(events) if !events.is_empty() => {
                sink.publish_committed(events);
            }
            Ok(_) => {}
            Err(_) => {
                sink.on_publish_error(&receipt.room_id);
            }
        }
    }

    Ok(ApprovalResumeCompleted {
        approval: receipt.approval,
        resumed_turn_id: receipt.resumed_turn_id,
        resumed_run_id: receipt.resumed_run_id,
        published_contribution_id: receipt.published_contribution_id,
        parent_contribution_id: receipt.parent_contribution_id,
        root_contribution_id: receipt.root_contribution_id,
        first_event_sequence: receipt.first_event_sequence,
        last_event_sequence: receipt.last_event_sequence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::collections::BTreeSet;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use terminalq_domain::approval::{
        ApprovalDecisionKind, CanonicalArgsDigest, DisclosureAudience,
    };
    use terminalq_domain::bot::{
        BotCapability, BotId, BotOutputType, BotVersion, HarnessId, ModelSelection, ToolId,
        ToolVersion,
    };
    use terminalq_domain::bot_run::{
        BotRunId, BotRunState, BudgetUsage, ExecutionGeneration, TurnBudget, TurnId,
    };
    use terminalq_domain::ids::Revision;
    use terminalq_domain::room::ResourceId;
    use terminalq_store::approvals::{DecideApprovalCommand, RequestApprovalCommand};
    use terminalq_store::bot_runs::{
        BotRunStore, CreateRootRunCommand, EventCauseKind, ExecutionMode, TransitionBotRunCommand,
    };
    use terminalq_store::runtime_bots::{
        ProcessingDestinationRecord, ProcessingPolicyRecord, RegisterBotCommand, RuntimeBotStore,
    };
    use terminalq_store::startup;
    use terminalq_store::tool_calls::{
        CreateToolCallCommand, ToolCallCostSummaryRecord, ToolCallStatus, ToolCallStore,
        WorkerIsolationReceiptRecord,
    };

    const TEST_DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const TEST_DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const TEST_NOW: &str = "2026-06-01T12:00:00Z";
    const TEST_EXPIRES: &str = "2026-06-01T12:30:00Z";

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(1);

    fn fixed_clock() -> Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> {
        Arc::new(|| Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 5).unwrap())
    }

    struct RecordingSink {
        events: Arc<Mutex<Vec<DurableEvent>>>,
    }

    impl ApprovalEventSink for RecordingSink {
        fn publish_committed(&self, events: Vec<DurableEvent>) {
            if let Ok(mut guard) = self.events.lock() {
                guard.extend(events);
            }
        }
    }

    struct DelayedExecutor {
        delay: Duration,
    }

    impl ApprovalContinuationExecutor for DelayedExecutor {
        fn execute(&self, ctx: ApprovalResumeContext) -> BoxedApprovalContinuationFuture {
            let delay = self.delay;
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                Ok(ApprovalFollowupContent {
                    contribution_kind: "dispatch".to_owned(),
                    title: "Delayed follow-up".to_owned(),
                    summary: "Completed delayed continuation after approval.".to_owned(),
                    body: format!("Resumed {} after delay.", ctx.approval.run_id),
                    stance: Some("supports".to_owned()),
                })
            })
        }
    }

    async fn setup_approved_awaiting_fixture(
        label: &str,
    ) -> (
        std::path::PathBuf,
        sqlx::SqlitePool,
        ApprovalRecord,
        PrincipalId,
    ) {
        let seq = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tq-approval-resume-{label}-{}-{seq}",
            std::process::id(),
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let pool = startup::open_local(&dir.join("terminalq.sqlite3"), false)
            .await
            .expect("open store");

        let owner_id = PrincipalId::parse("prn_owner_human").unwrap();
        let room_id = RoomId::parse("room_resume_01").unwrap();
        sqlx::query(
            "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
             VALUES (?, 'human', 'Owner Human', ?)",
        )
        .bind(owner_id.as_str())
        .bind(TEST_NOW)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at)
             VALUES (?, ?, 'Resume Desk', ?)",
        )
        .bind(room_id.as_str())
        .bind(owner_id.as_str())
        .bind(TEST_NOW)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
             VALUES (?, ?, 'owner')",
        )
        .bind(room_id.as_str())
        .bind(owner_id.as_str())
        .execute(&pool)
        .await
        .unwrap();

        let runtime_bots = RuntimeBotStore::new(pool.clone());
        let bot_id = BotId::parse("bot_vigil").unwrap();
        let tool_id = ToolId::parse("portfolio_inspect").unwrap();
        runtime_bots
            .register_bot(RegisterBotCommand {
                bot_id: bot_id.clone(),
                principal_id: None,
                operator_principal_id: owner_id.clone(),
                display_name: "Vigil".to_owned(),
                role: "Risk & tax specialist".to_owned(),
                instructions: "Inspect authorized holdings only.".to_owned(),
                instructions_summary: "Inspects holdings read-only.".to_owned(),
                harness_id: HarnessId::parse("synthetic").unwrap(),
                model_selection: ModelSelection::new("local_anvil", "synthetic-v1").unwrap(),
                declared_capabilities: BTreeSet::from([
                    BotCapability::ReadRoomContext,
                    BotCapability::InspectPortfolio,
                    BotCapability::PublishContribution,
                ]),
                required_tools: BTreeSet::from([tool_id.clone()]),
                supported_output_types: BTreeSet::from([
                    BotOutputType::Contribution,
                    BotOutputType::EvidenceSummary,
                ]),
                processing_policy: ProcessingPolicyRecord::local_default(),
                occurred_at: TEST_NOW.to_owned(),
            })
            .await
            .expect("register bot");

        sqlx::query(
            "INSERT INTO tool_manifests (
                tool_id, version, revision, status, display_name, description, effect_class,
                required_scopes_json, service_dependencies_json, allowed_destinations_json,
                approval_required, input_schema_digest, output_schema_digest,
                input_schema_summary, output_schema_summary, resource_limits_json,
                container_isolation_required, approved_by_principal_id,
                created_at, updated_at, disabled_at
             ) VALUES (
                'portfolio_inspect', '1.0.0', 1, 'enabled', 'Portfolio Inspect', 'Read-only positions', 'read_only',
                '[\"portfolio:positions:read\"]', '[\"portfolio\"]', '[\"local_anvil\"]',
                1, ?, ?,
                'account_ref string', 'evidence envelope',
                '{\"max_cpu_millis\":500,\"max_memory_mib\":256,\"max_pids\":32,\"timeout_ms\":5000,\"max_output_bytes\":65536,\"network_egress\":\"none\",\"read_only_root_fs\":true}',
                1, ?,
                ?, ?, NULL
             )",
        )
        .bind(TEST_DIGEST)
        .bind(TEST_DIGEST_B)
        .bind(owner_id.as_str())
        .bind(TEST_NOW)
        .bind(TEST_NOW)
        .execute(&pool)
        .await
        .expect("seed tool manifest");

        let turn_id = TurnId::parse("trn_resume_01").unwrap();
        let run_id = BotRunId::parse("run_resume_01").unwrap();
        let run_store = BotRunStore::new(pool.clone());
        run_store
            .create_root_run(CreateRootRunCommand {
                run_id: run_id.clone(),
                turn_id: turn_id.clone(),
                room_id: room_id.clone(),
                bot_id: bot_id.clone(),
                bot_version: None,
                initiating_principal_id: owner_id.clone(),
                execution_mode: ExecutionMode::Synthetic,
                selected_harness_id: None,
                selected_model_id: None,
                destination: ProcessingDestinationRecord::local_default(),
                policy_revision: Revision::zero(),
                budget: TurnBudget::new(60_000, 10_000, 10, 4).unwrap(),
                cause_kind: EventCauseKind::Mutation,
                occurred_at: TEST_NOW.to_owned(),
            })
            .await
            .expect("create root run");
        run_store
            .transition_run(TransitionBotRunCommand {
                run_id: run_id.clone(),
                target_state: BotRunState::Running,
                expected_generation: ExecutionGeneration::initial(),
                expected_revision: Some(Revision::new(1).unwrap()),
                lease_owner: None,
                budget_usage: BudgetUsage::default(),
                actual_harness_id: None,
                actual_model_id: None,
                context_receipt_json: None,
                contribution_id: None,
                completion_outcome: None,
                failure_code: None,
                failure_detail: None,
                has_uncertain_external_effect: None,
                actor_principal_id: Some(owner_id.clone()),
                cause_kind: EventCauseKind::System,
                occurred_at: TEST_NOW.to_owned(),
            })
            .await
            .expect("queued -> running");
        run_store
            .transition_run(TransitionBotRunCommand {
                run_id: run_id.clone(),
                target_state: BotRunState::AwaitingApproval,
                expected_generation: ExecutionGeneration::initial(),
                expected_revision: Some(Revision::new(2).unwrap()),
                lease_owner: None,
                budget_usage: BudgetUsage::default(),
                actual_harness_id: None,
                actual_model_id: None,
                context_receipt_json: None,
                contribution_id: None,
                completion_outcome: None,
                failure_code: None,
                failure_detail: None,
                has_uncertain_external_effect: None,
                actor_principal_id: Some(owner_id.clone()),
                cause_kind: EventCauseKind::System,
                occurred_at: TEST_NOW.to_owned(),
            })
            .await
            .expect("running -> awaiting_approval");

        let tc_id = ResourceId::parse("tc_resume_01").unwrap();
        ToolCallStore::new(pool.clone())
            .create_tool_call(CreateToolCallCommand {
                tool_call_id: tc_id.clone(),
                run_id: run_id.clone(),
                turn_id: turn_id.clone(),
                room_id: room_id.clone(),
                bot_id: bot_id.clone(),
                bot_version: BotVersion::initial(),
                tool_id: tool_id.clone(),
                tool_version: ToolVersion::parse("1.0.0").unwrap(),
                initial_status: ToolCallStatus::AwaitingApproval,
                execution_generation: ExecutionGeneration::initial(),
                execution_mode: ExecutionMode::Synthetic,
                canonical_args_digest: CanonicalArgsDigest::parse(TEST_DIGEST).unwrap(),
                safe_input_summary: "Inspect AAPL lots".to_owned(),
                outcome_summary: None,
                isolation: WorkerIsolationReceiptRecord::synthetic_default(),
                cost: ToolCallCostSummaryRecord::default(),
                warnings: Vec::new(),
                actor_principal_id: Some(owner_id.clone()),
                requested_at: TEST_NOW.to_owned(),
            })
            .await
            .expect("create tool call");

        let approval_id = ApprovalId::parse("apr_resume_01").unwrap();
        let approval_store = ApprovalStore::new(pool.clone());
        approval_store
            .request_approval(RequestApprovalCommand {
                approval_id: approval_id.clone(),
                binding_ref: "bind_resume_01".to_owned(),
                room_id: room_id.clone(),
                turn_id: turn_id.clone(),
                run_id: run_id.clone(),
                tool_call_id: tc_id,
                requester_bot_id: bot_id,
                requester_bot_version: BotVersion::initial(),
                requester_display_name: "Vigil".to_owned(),
                owner_principal_id: owner_id.clone(),
                acting_principal_id: owner_id.clone(),
                tool_id,
                tool_version: ToolVersion::parse("1.0.0").unwrap(),
                canonical_args_digest: CanonicalArgsDigest::parse(TEST_DIGEST).unwrap(),
                target_resource_id: ResourceId::parse("res_aapl_lots").unwrap(),
                disclosure_audience: DisclosureAudience::Room(room_id),
                destination: ProcessingDestinationRecord::local_default(),
                policy_revision: Revision::zero(),
                max_uses: 1,
                purpose: "Rank AAPL tax lots.".to_owned(),
                action_summary: "Read AAPL tax lots once.".to_owned(),
                affected_resource_summary: "Local AAPL tax-lot table".to_owned(),
                safe_input_summary: "symbol=AAPL".to_owned(),
                expires_at: TEST_EXPIRES.to_owned(),
                created_at: TEST_NOW.to_owned(),
            })
            .await
            .expect("request approval");

        let decided = approval_store
            .decide_approval(DecideApprovalCommand {
                approval_id,
                authorizer_principal_id: owner_id.clone(),
                decision: ApprovalDecisionKind::Approve,
                expected_policy_revision: Revision::zero(),
                expected_canonical_args_digest: CanonicalArgsDigest::parse(TEST_DIGEST).unwrap(),
                note: Some("Approve once".to_owned()),
                idempotency_key: None,
                decided_at: TEST_NOW.to_owned(),
            })
            .await
            .expect("decide approval");

        (dir, pool, decided.approval, owner_id)
    }

    #[test]
    fn default_inline_wait_is_1500ms() {
        assert_eq!(DEFAULT_APPROVAL_RESUME_WAIT, Duration::from_millis(1_500));
    }

    #[tokio::test]
    async fn fast_path_auto_resume_consumes_single_use_and_emits_events() {
        let (dir, pool, approved, owner_id) = setup_approved_awaiting_fixture("fast").await;
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let resumer = ApprovalAutoResumer::new(
            ApprovalStore::new(pool.clone()),
            EventStore::new(pool.clone()),
        )
        .with_clock(fixed_clock())
        .with_event_sink(Arc::new(RecordingSink {
            events: Arc::clone(&recorded),
        }));

        let dispatch = resumer
            .trigger_approval_resume(&approved, &owner_id)
            .await
            .expect("fast path resume");
        let completed = match dispatch {
            ApprovalResumeDispatch::CompletedInline(done) => done,
            other => panic!("expected CompletedInline, got {other:?}"),
        };
        assert_eq!(completed.approval.status, "consumed");
        assert_eq!(completed.approval.uses_consumed, 1);
        assert_eq!(completed.resumed_run_id, "run_resume_01");
        assert!(completed.published_contribution_id.starts_with("ctb_"));

        let events = recorded.lock().unwrap().clone();
        assert!(
            events
                .iter()
                .any(|e| e.event_type() == "contribution.created")
        );
        assert!(events.iter().any(|e| e.event_type() == "approval.resolved"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn slow_path_auto_resume_returns_in_progress_and_completes_in_background() {
        let (dir, pool, approved, owner_id) = setup_approved_awaiting_fixture("slow").await;
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let resumer = ApprovalAutoResumer::new(
            ApprovalStore::new(pool.clone()),
            EventStore::new(pool.clone()),
        )
        .with_inline_wait(Duration::from_millis(25))
        .with_executor(Arc::new(DelayedExecutor {
            delay: Duration::from_millis(120),
        }))
        .with_clock(fixed_clock())
        .with_event_sink(Arc::new(RecordingSink {
            events: Arc::clone(&recorded),
        }));

        let dispatch = resumer
            .trigger_approval_resume(&approved, &owner_id)
            .await
            .expect("slow path dispatch");
        match dispatch {
            ApprovalResumeDispatch::InProgress {
                resumed_turn_id,
                resumed_run_id,
            } => {
                assert_eq!(resumed_turn_id, "trn_resume_01");
                assert_eq!(resumed_run_id, "run_resume_01");
            }
            other => panic!("expected InProgress, got {other:?}"),
        }

        // Wait for background continuation to settle and deliver events.
        let mut settled = false;
        for _ in 0..40 {
            let has_resolved = recorded
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.event_type() == "approval.resolved");
            if has_resolved {
                settled = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            settled,
            "background continuation should publish approval.resolved"
        );

        let stored = ApprovalStore::new(pool)
            .get_approval(&ApprovalId::parse("apr_resume_01").unwrap())
            .await
            .unwrap();
        assert_eq!(stored.status, "consumed");
        assert_eq!(stored.uses_consumed, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
