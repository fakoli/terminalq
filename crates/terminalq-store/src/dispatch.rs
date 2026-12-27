//! Ordered durable event dispatch after mutation commit.
//!
//! `durable_events` is the outbox. A single background worker advances one
//! durable cursor per room only after the publication sink accepts each event.
//! Periodic polling makes commit delivery independent of request cancellation
//! and closes the lost-wakeup window.
//!
//! Under transient SQLite or publisher failures, `EventDispatcher` applies the
//! conservative exponential backoff policy agreed under `D002`:
//! - Initial failure backoff: `250ms` (`DEFAULT_INITIAL_BACKOFF`)
//! - Exponential doubling per consecutive failure capped strictly at `15s`
//!   (`DEFAULT_MAX_BACKOFF`)
//! - Degraded + dead-letter transition after `10` consecutive failures
//!   (`DEFAULT_DEGRADED_FAILURE_THRESHOLD`), notifying affected streams and
//!   continuing bounded recovery probes at the ceiling
//! - Clean reset to healthy state (`consecutive_failures = 0`, `degraded = false`)
//!   on the first subsequent successful poll

use crate::events::{EventStore, EventStoreError, ReplayReset};
use crate::tx::{CommittedEventPublisher, DispatchPublishResult};
use chrono::{DateTime, SecondsFormat, Utc};
use sqlx::SqlitePool;
use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use terminalq_domain::room::RoomId;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

const DISPATCH_BATCH_SIZE: i64 = 64;
const MAX_TRACKED_DEGRADED_ROOMS: usize = 256;

/// Production polling cadence that recovers a lost post-commit wakeup.
pub const DEFAULT_DISPATCH_RETRY_INTERVAL: Duration = Duration::from_millis(250);
/// Initial exponential failure backoff (`D002`).
pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(250);
/// Hard exponential failure backoff ceiling (`D002`).
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(15);
/// Consecutive failure count that marks the dispatcher degraded and records
/// dead-letter telemetry (`D002`).
pub const DEFAULT_DEGRADED_FAILURE_THRESHOLD: u32 = 10;

/// Conservative exponential retry backoff and degradation thresholds (`D002`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventDispatcherBackoffConfig {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub degraded_failure_threshold: u32,
}

impl Default for EventDispatcherBackoffConfig {
    fn default() -> Self {
        Self {
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            degraded_failure_threshold: DEFAULT_DEGRADED_FAILURE_THRESHOLD,
        }
    }
}

impl EventDispatcherBackoffConfig {
    /// Creates an explicit backoff configuration, validating positive bounds.
    pub fn new(
        initial_backoff: Duration,
        max_backoff: Duration,
        degraded_failure_threshold: u32,
    ) -> Self {
        assert!(
            !initial_backoff.is_zero(),
            "dispatcher initial backoff must be positive"
        );
        assert!(
            max_backoff >= initial_backoff,
            "dispatcher max backoff must be >= initial backoff"
        );
        assert!(
            degraded_failure_threshold > 0,
            "dispatcher degraded failure threshold must be positive"
        );
        Self {
            initial_backoff,
            max_backoff,
            degraded_failure_threshold,
        }
    }

    /// Derives a backoff configuration aligned to the caller's polling interval
    /// while preserving the `15s` ceiling and `10`-failure threshold (`D002`).
    pub fn for_retry_interval(retry_interval: Duration) -> Self {
        let initial = retry_interval.min(DEFAULT_INITIAL_BACKOFF);
        Self::new(
            initial,
            DEFAULT_MAX_BACKOFF.max(initial),
            DEFAULT_DEGRADED_FAILURE_THRESHOLD,
        )
    }

    /// Computes the exact exponential backoff delay for `consecutive_failures`
    /// (`1 -> initial`, `2 -> 2*initial`, ..., capped strictly at `max_backoff`).
    pub fn backoff_for_failure(&self, consecutive_failures: u32) -> Duration {
        if consecutive_failures == 0 {
            return Duration::ZERO;
        }
        let shift = consecutive_failures.saturating_sub(1).min(30);
        let multiplier = 1_u32 << shift;
        self.initial_backoff
            .saturating_mul(multiplier)
            .min(self.max_backoff)
    }
}

/// Sanitized dead-letter and health telemetry snapshot for [`EventDispatcher`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventDispatcherTelemetry {
    pub degraded: bool,
    pub consecutive_failures: u32,
    pub total_failures: u64,
    pub dead_letter_batches: u64,
    pub degraded_transitions: u64,
    pub recovery_count: u64,
    pub current_backoff_ms: u64,
    pub last_failure_reason: Option<&'static str>,
    pub last_degraded_at: Option<String>,
    pub last_recovered_at: Option<String>,
    pub degraded_rooms: Vec<String>,
}

#[derive(Debug, Default)]
struct TelemetryInner {
    degraded: bool,
    consecutive_failures: u32,
    total_failures: u64,
    dead_letter_batches: u64,
    degraded_transitions: u64,
    recovery_count: u64,
    current_backoff_ms: u64,
    last_failure_reason: Option<&'static str>,
    last_degraded_at: Option<String>,
    last_recovered_at: Option<String>,
    degraded_rooms: BTreeSet<String>,
    degraded_rooms_order: VecDeque<String>,
}

impl TelemetryInner {
    fn snapshot(&self) -> EventDispatcherTelemetry {
        EventDispatcherTelemetry {
            degraded: self.degraded,
            consecutive_failures: self.consecutive_failures,
            total_failures: self.total_failures,
            dead_letter_batches: self.dead_letter_batches,
            degraded_transitions: self.degraded_transitions,
            recovery_count: self.recovery_count,
            current_backoff_ms: self.current_backoff_ms,
            last_failure_reason: self.last_failure_reason,
            last_degraded_at: self.last_degraded_at.clone(),
            last_recovered_at: self.last_recovered_at.clone(),
            degraded_rooms: self.degraded_rooms.iter().cloned().collect(),
        }
    }

    fn record_degraded_room(&mut self, room_id: String) {
        if self.degraded_rooms.insert(room_id.clone()) {
            self.degraded_rooms_order.push_back(room_id);
            while self.degraded_rooms.len() > MAX_TRACKED_DEGRADED_ROOMS {
                if let Some(evicted) = self.degraded_rooms_order.pop_front() {
                    self.degraded_rooms.remove(&evicted);
                } else {
                    break;
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct DispatcherSharedState {
    degraded: AtomicBool,
    telemetry: Mutex<TelemetryInner>,
}

impl DispatcherSharedState {
    fn is_degraded(&self) -> bool {
        self.degraded.load(Ordering::Acquire)
    }

    fn snapshot(&self) -> EventDispatcherTelemetry {
        match self.telemetry.lock() {
            Ok(inner) => inner.snapshot(),
            Err(poisoned) => poisoned.into_inner().snapshot(),
        }
    }

    /// Records a failed poll cycle, returning `(backoff_delay, newly_degraded_rooms)`.
    fn record_failure(
        &self,
        config: &EventDispatcherBackoffConfig,
        reason: &'static str,
        affected_rooms: &[RoomId],
    ) -> (Duration, Vec<RoomId>) {
        let mut inner = match self.telemetry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        inner.consecutive_failures = inner.consecutive_failures.saturating_add(1);
        inner.total_failures = inner.total_failures.saturating_add(1);
        inner.last_failure_reason = Some(reason);
        let backoff = config.backoff_for_failure(inner.consecutive_failures);
        inner.current_backoff_ms = u64::try_from(backoff.as_millis()).unwrap_or(u64::MAX);

        let mut notify_rooms = Vec::new();
        if inner.consecutive_failures >= config.degraded_failure_threshold {
            let was_degraded = inner.degraded;
            if !was_degraded {
                inner.degraded = true;
                inner.degraded_transitions = inner.degraded_transitions.saturating_add(1);
                inner.last_degraded_at = Some(now_utc_rfc3339());
                self.degraded.store(true, Ordering::Release);
                notify_rooms.extend(affected_rooms.iter().cloned());
            } else {
                for room_id in affected_rooms {
                    if !inner.degraded_rooms.contains(room_id.as_str()) {
                        notify_rooms.push(room_id.clone());
                    }
                }
            }
            inner.dead_letter_batches = inner.dead_letter_batches.saturating_add(1);
            for room_id in affected_rooms {
                inner.record_degraded_room(room_id.as_str().to_owned());
            }
        }
        (backoff, notify_rooms)
    }

    /// Records a successful poll cycle, resetting failure backoff and clearing
    /// degraded state cleanly.
    fn record_success(&self) {
        let mut inner = match self.telemetry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if inner.consecutive_failures == 0 && !inner.degraded {
            return;
        }
        let was_degraded = inner.degraded;
        inner.consecutive_failures = 0;
        inner.current_backoff_ms = 0;
        if was_degraded {
            inner.degraded = false;
            inner.recovery_count = inner.recovery_count.saturating_add(1);
            inner.last_recovered_at = Some(now_utc_rfc3339());
            inner.degraded_rooms.clear();
            inner.degraded_rooms_order.clear();
            self.degraded.store(false, Ordering::Release);
        }
    }
}

fn now_utc_rfc3339() -> String {
    DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Deterministic durable-read fault injection used by dispatch regressions.
#[derive(Debug, Clone, Default)]
pub struct DispatchFaultInjector {
    remaining_reads: Arc<AtomicUsize>,
    remaining_polls: Arc<AtomicUsize>,
    remaining_sequence_mismatches: Arc<AtomicUsize>,
}

impl DispatchFaultInjector {
    pub fn fail_next_reads(&self, count: usize) {
        self.remaining_reads.store(count, Ordering::Release);
    }

    pub fn remaining_reads(&self) -> usize {
        self.remaining_reads.load(Ordering::Acquire)
    }

    /// Fails the next `count` top-level outbox poll cycles regardless of
    /// whether pending rooms exist (used by backoff and degraded telemetry tests).
    pub fn fail_next_polls(&self, count: usize) {
        self.remaining_polls.store(count, Ordering::Release);
    }

    pub fn remaining_polls(&self) -> usize {
        self.remaining_polls.load(Ordering::Acquire)
    }

    /// Forces the next `count` dispatched events to enter the
    /// `event.room_sequence() != cursor + 1` sequence-mismatch failure branch
    /// (`F004`, `D002`).
    pub fn fail_next_sequence_mismatches(&self, count: usize) {
        self.remaining_sequence_mismatches
            .store(count, Ordering::Release);
    }

    pub fn remaining_sequence_mismatches(&self) -> usize {
        self.remaining_sequence_mismatches.load(Ordering::Acquire)
    }

    fn decrement_nonzero(counter: &AtomicUsize) -> bool {
        let mut current = counter.load(Ordering::Acquire);
        while let Some(next) = current.checked_sub(1) {
            match counter.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
        false
    }

    fn consume_read_failure(&self) -> bool {
        Self::decrement_nonzero(&self.remaining_reads)
    }

    fn consume_poll_failure(&self) -> bool {
        Self::decrement_nonzero(&self.remaining_polls)
    }

    fn consume_sequence_mismatch_failure(&self) -> bool {
        Self::decrement_nonzero(&self.remaining_sequence_mismatches)
    }
}

/// Cheap non-blocking wake handle held by mutation request paths.
#[derive(Debug, Clone)]
pub struct EventDispatchHandle {
    notify: Arc<Notify>,
}

impl EventDispatchHandle {
    pub fn wake(&self) {
        self.notify.notify_one();
    }
}

/// Owns the single ordered durable-outbox worker.
#[derive(Debug)]
pub struct EventDispatcher {
    handle: EventDispatchHandle,
    backoff_config: EventDispatcherBackoffConfig,
    state: Arc<DispatcherSharedState>,
    task: JoinHandle<()>,
}

impl EventDispatcher {
    pub fn start(
        pool: SqlitePool,
        publisher: Arc<dyn CommittedEventPublisher>,
        retry_interval: Duration,
    ) -> Self {
        Self::start_with_faults(
            pool,
            publisher,
            retry_interval,
            DispatchFaultInjector::default(),
        )
    }

    pub fn start_with_faults(
        pool: SqlitePool,
        publisher: Arc<dyn CommittedEventPublisher>,
        retry_interval: Duration,
        faults: DispatchFaultInjector,
    ) -> Self {
        let backoff_config = EventDispatcherBackoffConfig::for_retry_interval(retry_interval);
        Self::start_with_config(pool, publisher, retry_interval, backoff_config, faults)
    }

    /// Starts the durable-outbox worker with an explicit exponential backoff
    /// and degraded/dead-letter threshold configuration (`D002`).
    pub fn start_with_config(
        pool: SqlitePool,
        publisher: Arc<dyn CommittedEventPublisher>,
        retry_interval: Duration,
        backoff_config: EventDispatcherBackoffConfig,
        faults: DispatchFaultInjector,
    ) -> Self {
        assert!(
            !retry_interval.is_zero(),
            "dispatch retry interval must be positive"
        );
        assert!(
            !backoff_config.initial_backoff.is_zero(),
            "dispatcher initial backoff must be positive"
        );
        assert!(
            backoff_config.max_backoff >= backoff_config.initial_backoff,
            "dispatcher max backoff must be >= initial backoff"
        );
        assert!(
            backoff_config.degraded_failure_threshold > 0,
            "dispatcher degraded failure threshold must be positive"
        );
        let notify = Arc::new(Notify::new());
        let handle = EventDispatchHandle {
            notify: Arc::clone(&notify),
        };
        let state = Arc::new(DispatcherSharedState::default());
        let task = tokio::spawn(run_dispatcher(
            pool,
            publisher,
            notify,
            retry_interval,
            backoff_config.clone(),
            faults,
            Arc::clone(&state),
        ));
        Self {
            handle,
            backoff_config,
            state,
            task,
        }
    }

    pub fn handle(&self) -> EventDispatchHandle {
        self.handle.clone()
    }

    /// Returns `true` when the dispatcher has reached or exceeded
    /// `degraded_failure_threshold` consecutive failures without recovering.
    pub fn is_degraded(&self) -> bool {
        self.state.is_degraded()
    }

    /// Returns a sanitized telemetry snapshot of failure counts, dead-letter
    /// batches, active backoff delay, and degradation/recovery timestamps.
    pub fn telemetry(&self) -> EventDispatcherTelemetry {
        self.state.snapshot()
    }

    /// Returns the active exponential backoff configuration.
    pub const fn backoff_config(&self) -> &EventDispatcherBackoffConfig {
        &self.backoff_config
    }
}

impl Drop for EventDispatcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct DispatchCycleOutcome {
    failure_reason: Option<&'static str>,
    failed_rooms: Vec<RoomId>,
}

impl DispatchCycleOutcome {
    fn ok() -> Self {
        Self {
            failure_reason: None,
            failed_rooms: Vec::new(),
        }
    }

    fn failed(&self) -> bool {
        self.failure_reason.is_some()
    }

    fn record_failure(&mut self, reason: &'static str, room_id: Option<RoomId>) {
        if self.failure_reason.is_none() {
            self.failure_reason = Some(reason);
        }
        if let Some(room_id) = room_id {
            if !self.failed_rooms.contains(&room_id) {
                self.failed_rooms.push(room_id);
            }
        }
    }
}

async fn run_dispatcher(
    pool: SqlitePool,
    publisher: Arc<dyn CommittedEventPublisher>,
    notify: Arc<Notify>,
    retry_interval: Duration,
    backoff_config: EventDispatcherBackoffConfig,
    faults: DispatchFaultInjector,
    state: Arc<DispatcherSharedState>,
) {
    loop {
        let outcome = dispatch_pending(&pool, publisher.as_ref(), &faults).await;
        if let Some(reason) = outcome.failure_reason {
            let (backoff_delay, notify_rooms) =
                state.record_failure(&backoff_config, reason, &outcome.failed_rooms);
            for room_id in notify_rooms {
                let _ = publisher.reset_room(&room_id, ReplayReset::SequenceGap);
            }
            tokio::time::sleep(backoff_delay).await;
        } else {
            state.record_success();
            tokio::select! {
                () = notify.notified() => {}
                () = tokio::time::sleep(retry_interval) => {}
            }
        }
    }
}

async fn dispatch_pending(
    pool: &SqlitePool,
    publisher: &dyn CommittedEventPublisher,
    faults: &DispatchFaultInjector,
) -> DispatchCycleOutcome {
    let mut outcome = DispatchCycleOutcome::ok();
    if faults.consume_poll_failure() {
        outcome.record_failure("outbox_poll_fault", None);
        return outcome;
    }

    let pending_rooms: Vec<(String, i64, i64)> = match sqlx::query_as(
        "SELECT heads.room_id, COALESCE(cursors.last_dispatched_sequence, 0), \
                heads.last_event_sequence \
         FROM room_mutation_heads AS heads \
         LEFT JOIN event_dispatch_cursors AS cursors ON cursors.room_id = heads.room_id \
         WHERE heads.last_event_sequence > COALESCE(cursors.last_dispatched_sequence, 0) \
         ORDER BY heads.room_id ASC",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rooms) => rooms,
        Err(_) => {
            outcome.record_failure("outbox_poll_error", None);
            return outcome;
        }
    };

    let event_store = EventStore::new(pool.clone());
    'rooms: for (room_id, mut cursor, latest) in pending_rooms {
        let Ok(room_id) = RoomId::parse(room_id) else {
            continue;
        };
        while cursor < latest {
            if faults.consume_read_failure() {
                outcome.record_failure("durable_read_fault", Some(room_id));
                break;
            }
            let Some(expected_sequence) = cursor.checked_add(1) else {
                break;
            };
            let next_retained: Option<i64> = match sqlx::query_scalar(
                "SELECT MIN(room_sequence) FROM durable_events \
                 WHERE room_id = ? AND room_sequence >= ?",
            )
            .bind(room_id.as_str())
            .bind(expected_sequence)
            .fetch_one(pool)
            .await
            {
                Ok(sequence) => sequence,
                Err(_) => {
                    outcome.record_failure("durable_read_error", Some(room_id));
                    continue 'rooms;
                }
            };
            if next_retained != Some(expected_sequence) {
                let reason = if cursor == 0 {
                    ReplayReset::ReplayExpired
                } else {
                    ReplayReset::SequenceGap
                };
                if publisher.reset_room(&room_id, reason) == DispatchPublishResult::Retry {
                    outcome.record_failure("publisher_retry", Some(room_id));
                    continue 'rooms;
                }
                let skip_to = next_retained
                    .and_then(|sequence| sequence.checked_sub(1))
                    .unwrap_or(latest);
                if !advance_cursor(pool, &room_id, skip_to).await {
                    outcome.record_failure("cursor_advance_error", Some(room_id));
                    continue 'rooms;
                }
                cursor = skip_to;
                continue;
            }

            let Some(batch_end) = cursor
                .checked_add(DISPATCH_BATCH_SIZE)
                .map(|end| end.min(latest))
            else {
                break;
            };
            let events = match event_store
                .committed_range(&room_id, expected_sequence, batch_end)
                .await
            {
                Ok(events) => events,
                // A gap later in the batch may have been retention-pruned.
                // Publish the present next event, then detect the gap on the
                // following iteration. Other read failures retry with exponential
                // backoff on the durable polling cadence.
                Err(_) => match event_store
                    .committed_range(&room_id, expected_sequence, expected_sequence)
                    .await
                {
                    Ok(events) => events,
                    Err(EventStoreError::CorruptData(_)) => {
                        if publisher.reset_room(&room_id, ReplayReset::SequenceGap)
                            == DispatchPublishResult::Retry
                        {
                            outcome.record_failure("publisher_retry", Some(room_id));
                            continue 'rooms;
                        }
                        if !advance_cursor(pool, &room_id, expected_sequence).await {
                            outcome.record_failure("cursor_advance_error", Some(room_id));
                            continue 'rooms;
                        }
                        cursor = expected_sequence;
                        continue;
                    }
                    Err(_) => {
                        outcome.record_failure("durable_read_error", Some(room_id));
                        continue 'rooms;
                    }
                },
            };
            for event in events {
                if event.room_sequence() != cursor + 1 || faults.consume_sequence_mismatch_failure()
                {
                    let reason = if publisher.reset_room(&room_id, ReplayReset::SequenceGap)
                        == DispatchPublishResult::Retry
                    {
                        "publisher_retry"
                    } else {
                        "sequence_mismatch"
                    };
                    outcome.record_failure(reason, Some(room_id));
                    continue 'rooms;
                }
                if publisher.publish_committed(event) == DispatchPublishResult::Retry {
                    outcome.record_failure("publisher_retry", Some(room_id));
                    continue 'rooms;
                }
                let next_cursor = cursor + 1;
                if !advance_cursor(pool, &room_id, next_cursor).await {
                    outcome.record_failure("cursor_advance_error", Some(room_id));
                    continue 'rooms;
                }
                cursor = next_cursor;
            }
        }
    }
    if outcome.failed() {
        outcome
    } else {
        DispatchCycleOutcome::ok()
    }
}

async fn advance_cursor(pool: &SqlitePool, room_id: &RoomId, sequence: i64) -> bool {
    sqlx::query(
        "INSERT INTO event_dispatch_cursors (room_id, last_dispatched_sequence) \
         VALUES (?, ?) \
         ON CONFLICT(room_id) DO UPDATE \
         SET last_dispatched_sequence = excluded.last_dispatched_sequence \
         WHERE event_dispatch_cursors.last_dispatched_sequence < excluded.last_dispatched_sequence",
    )
    .bind(room_id.as_str())
    .bind(sequence)
    .execute(pool)
    .await
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_backoff_curve_matches_d002_schedule() {
        let cfg = EventDispatcherBackoffConfig::default();
        assert_eq!(cfg.initial_backoff, Duration::from_millis(250));
        assert_eq!(cfg.max_backoff, Duration::from_secs(15));
        assert_eq!(cfg.degraded_failure_threshold, 10);

        assert_eq!(cfg.backoff_for_failure(0), Duration::ZERO);
        assert_eq!(cfg.backoff_for_failure(1), Duration::from_millis(250));
        assert_eq!(cfg.backoff_for_failure(2), Duration::from_millis(500));
        assert_eq!(cfg.backoff_for_failure(3), Duration::from_millis(1_000));
        assert_eq!(cfg.backoff_for_failure(4), Duration::from_millis(2_000));
        assert_eq!(cfg.backoff_for_failure(5), Duration::from_millis(4_000));
        assert_eq!(cfg.backoff_for_failure(6), Duration::from_millis(8_000));
        assert_eq!(cfg.backoff_for_failure(7), Duration::from_secs(15));
        assert_eq!(cfg.backoff_for_failure(10), Duration::from_secs(15));
        assert_eq!(cfg.backoff_for_failure(100), Duration::from_secs(15));
    }
}
