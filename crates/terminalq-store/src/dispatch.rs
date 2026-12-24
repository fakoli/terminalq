//! Ordered durable event dispatch after mutation commit.
//!
//! `durable_events` is the outbox. A single background worker advances one
//! durable cursor per room only after the publication sink accepts each event.
//! Periodic polling makes commit delivery independent of request cancellation
//! and closes the lost-wakeup window.

use crate::events::{EventStore, EventStoreError, ReplayReset};
use crate::tx::{CommittedEventPublisher, DispatchPublishResult};
use sqlx::SqlitePool;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use terminalq_domain::room::RoomId;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

const DISPATCH_BATCH_SIZE: i64 = 64;
/// Production polling cadence that recovers a lost post-commit wakeup.
pub const DEFAULT_DISPATCH_RETRY_INTERVAL: Duration = Duration::from_millis(250);

/// Deterministic durable-read fault injection used by dispatch regressions.
#[derive(Debug, Clone, Default)]
pub struct DispatchFaultInjector {
    remaining_reads: Arc<AtomicUsize>,
}

impl DispatchFaultInjector {
    pub fn fail_next_reads(&self, count: usize) {
        self.remaining_reads.store(count, Ordering::Release);
    }

    pub fn remaining_reads(&self) -> usize {
        self.remaining_reads.load(Ordering::Acquire)
    }

    fn consume_read_failure(&self) -> bool {
        self.remaining_reads
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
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
        assert!(
            !retry_interval.is_zero(),
            "dispatch retry interval must be positive"
        );
        let notify = Arc::new(Notify::new());
        let handle = EventDispatchHandle {
            notify: Arc::clone(&notify),
        };
        let task = tokio::spawn(run_dispatcher(
            pool,
            publisher,
            notify,
            retry_interval,
            faults,
        ));
        Self { handle, task }
    }

    pub fn handle(&self) -> EventDispatchHandle {
        self.handle.clone()
    }
}

impl Drop for EventDispatcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn run_dispatcher(
    pool: SqlitePool,
    publisher: Arc<dyn CommittedEventPublisher>,
    notify: Arc<Notify>,
    retry_interval: Duration,
    faults: DispatchFaultInjector,
) {
    loop {
        dispatch_pending(&pool, publisher.as_ref(), &faults).await;
        tokio::select! {
            () = notify.notified() => {}
            () = tokio::time::sleep(retry_interval) => {}
        }
    }
}

async fn dispatch_pending(
    pool: &SqlitePool,
    publisher: &dyn CommittedEventPublisher,
    faults: &DispatchFaultInjector,
) {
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
        Err(_) => return,
    };

    let event_store = EventStore::new(pool.clone());
    'rooms: for (room_id, mut cursor, latest) in pending_rooms {
        let Ok(room_id) = RoomId::parse(room_id) else {
            continue;
        };
        while cursor < latest {
            if faults.consume_read_failure() {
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
                Err(_) => continue 'rooms,
            };
            if next_retained != Some(expected_sequence) {
                let reason = if cursor == 0 {
                    ReplayReset::ReplayExpired
                } else {
                    ReplayReset::SequenceGap
                };
                if publisher.reset_room(&room_id, reason) == DispatchPublishResult::Retry {
                    continue 'rooms;
                }
                let skip_to = next_retained
                    .and_then(|sequence| sequence.checked_sub(1))
                    .unwrap_or(latest);
                if !advance_cursor(pool, &room_id, skip_to).await {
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
                // following iteration. Other read failures retry on the next
                // durable polling cadence.
                Err(_) => match event_store
                    .committed_range(&room_id, expected_sequence, expected_sequence)
                    .await
                {
                    Ok(events) => events,
                    Err(EventStoreError::CorruptData(_)) => {
                        if publisher.reset_room(&room_id, ReplayReset::SequenceGap)
                            == DispatchPublishResult::Retry
                        {
                            continue 'rooms;
                        }
                        if !advance_cursor(pool, &room_id, expected_sequence).await {
                            continue 'rooms;
                        }
                        cursor = expected_sequence;
                        continue;
                    }
                    Err(_) => continue 'rooms,
                },
            };
            for event in events {
                if event.room_sequence() != cursor + 1 {
                    let _ = publisher.reset_room(&room_id, ReplayReset::SequenceGap);
                    continue 'rooms;
                }
                if publisher.publish_committed(event) == DispatchPublishResult::Retry {
                    continue 'rooms;
                }
                let next_cursor = cursor + 1;
                if !advance_cursor(pool, &room_id, next_cursor).await {
                    continue 'rooms;
                }
                cursor = next_cursor;
            }
        }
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
