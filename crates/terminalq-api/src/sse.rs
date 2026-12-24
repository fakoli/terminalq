//! Ordered room-scoped SSE replay and framing.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_store::events::{
    DurableEvent, EventStore, EventStoreError, ReplayDecision, ReplayReset,
};
use tokio::sync::mpsc;

/// Subscriber queue size frozen by `contracts/events.yaml`.
pub const SUBSCRIBER_QUEUE_BOUND: usize = 64;
/// Durable stream heartbeat cadence frozen by `contracts/events.yaml`.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

/// UTC source injected into delivery for deterministic heartbeat tests.
pub trait UtcClock: Send + Sync + fmt::Debug {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Debug)]
struct SystemUtcClock;

impl UtcClock for SystemUtcClock {
    fn now(&self) -> DateTime<Utc> {
        SystemTime::now().into()
    }
}

/// One complete SSE frame with contract-ordered fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    id: Option<i64>,
    event: String,
    data: Value,
}

impl SseFrame {
    pub const fn id(&self) -> Option<i64> {
        self.id
    }

    pub fn event(&self) -> &str {
        &self.event
    }

    pub const fn data(&self) -> &Value {
        &self.data
    }

    /// Encodes one blank-line-terminated SSE frame using the canonical order.
    pub fn encode(&self) -> String {
        let data = serde_json::to_string(&self.data).expect("SSE data values are serializable");
        match self.id {
            Some(id) => format!("id: {id}\nevent: {}\ndata: {data}\n\n", self.event),
            None => format!("event: {}\ndata: {data}\n\n", self.event),
        }
    }

    fn reset(room_id: &RoomId, reason: ResetReason) -> Self {
        Self {
            id: None,
            event: "reset".to_owned(),
            data: json!({
                "required": true,
                "reason": reason.as_str(),
                "snapshot_url": format!("/api/v1/rooms/{}/snapshot", room_id.as_str()),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResetReason {
    ReplayExpired,
    SequenceGap,
    AuthorizationChanged,
    QueueOverflow,
}

impl ResetReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ReplayExpired => "replay_expired",
            Self::SequenceGap => "sequence_gap",
            Self::AuthorizationChanged => "authorization_changed",
            Self::QueueOverflow => "queue_overflow",
        }
    }

    const fn signal_code(self) -> u8 {
        match self {
            Self::QueueOverflow => 1,
            Self::AuthorizationChanged => 2,
            Self::ReplayExpired | Self::SequenceGap => 0,
        }
    }

    const fn from_signal_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::QueueOverflow),
            2 => Some(Self::AuthorizationChanged),
            _ => None,
        }
    }
}

impl From<ReplayReset> for ResetReason {
    fn from(reason: ReplayReset) -> Self {
        match reason {
            ReplayReset::ReplayExpired => Self::ReplayExpired,
            ReplayReset::SequenceGap => Self::SequenceGap,
        }
    }
}

/// Failure to open an authenticated room stream.
#[derive(Debug)]
pub enum SubscribeError {
    InvalidLastEventId,
    DeliveryUnavailable,
    Store(EventStoreError),
}

impl fmt::Display for SubscribeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLastEventId => formatter.write_str("Last-Event-ID must be decimal digits"),
            Self::DeliveryUnavailable => formatter.write_str("event delivery state is unavailable"),
            Self::Store(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for SubscribeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::InvalidLastEventId | Self::DeliveryUnavailable => None,
        }
    }
}

impl From<EventStoreError> for SubscribeError {
    fn from(error: EventStoreError) -> Self {
        Self::Store(error)
    }
}

/// Result of a non-blocking committed-event publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishDisposition {
    NoSubscribers,
    Delivered,
    QueueOverflow,
    DeliveryUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SubscriptionKey {
    room_id: String,
    principal_id: String,
}

impl SubscriptionKey {
    fn new(room_id: &RoomId, principal_id: &PrincipalId) -> Self {
        Self {
            room_id: room_id.as_str().to_owned(),
            principal_id: principal_id.as_str().to_owned(),
        }
    }
}

#[derive(Debug)]
struct Subscriber {
    key: SubscriptionKey,
    sender: mpsc::Sender<DurableEvent>,
    reset_signal: Arc<AtomicU8>,
}

#[derive(Debug, Default)]
struct HubInner {
    next_id: u64,
    subscribers: HashMap<u64, Subscriber>,
    pending_overflow: HashSet<SubscriptionKey>,
}

#[derive(Debug, Clone, Default)]
struct EventHub {
    inner: Arc<Mutex<HubInner>>,
}

struct Registration {
    id: u64,
    key: SubscriptionKey,
    receiver: mpsc::Receiver<DurableEvent>,
    reset_signal: Arc<AtomicU8>,
}

impl EventHub {
    fn register(
        &self,
        room_id: &RoomId,
        principal_id: &PrincipalId,
    ) -> Result<Registration, SubscribeError> {
        let key = SubscriptionKey::new(room_id, principal_id);
        let (sender, receiver) = mpsc::channel(SUBSCRIBER_QUEUE_BOUND);
        let reset_signal = Arc::new(AtomicU8::new(0));
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| SubscribeError::DeliveryUnavailable)?;
        if inner.pending_overflow.contains(&key) {
            reset_signal.store(ResetReason::QueueOverflow.signal_code(), Ordering::Release);
        }
        let id = inner.next_id;
        inner.next_id = inner.next_id.wrapping_add(1);
        inner.subscribers.insert(
            id,
            Subscriber {
                key: key.clone(),
                sender,
                reset_signal: Arc::clone(&reset_signal),
            },
        );
        Ok(Registration {
            id,
            key,
            receiver,
            reset_signal,
        })
    }

    fn unregister(&self, id: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.subscribers.remove(&id);
        }
    }

    fn clear_pending_overflow(&self, key: &SubscriptionKey) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_overflow.remove(key);
        }
    }

    fn authorization_changed(&self, key: &SubscriptionKey) -> usize {
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        let mut reset_count = 0;
        inner.subscribers.retain(|_, subscriber| {
            if subscriber.key == *key {
                subscriber.reset_signal.store(
                    ResetReason::AuthorizationChanged.signal_code(),
                    Ordering::Release,
                );
                reset_count += 1;
                false
            } else {
                true
            }
        });
        reset_count
    }

    fn publish(&self, event: DurableEvent) -> PublishDisposition {
        let Ok(mut inner) = self.inner.lock() else {
            return PublishDisposition::DeliveryUnavailable;
        };
        let room_id = event.room_id().as_str();
        let mut delivered = false;
        let mut overflowed_keys = Vec::new();
        inner.subscribers.retain(|_, subscriber| {
            if subscriber.key.room_id != room_id {
                return true;
            }
            match subscriber.sender.try_send(event.clone()) {
                Ok(()) => {
                    delivered = true;
                    true
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    subscriber
                        .reset_signal
                        .store(ResetReason::QueueOverflow.signal_code(), Ordering::Release);
                    overflowed_keys.push(subscriber.key.clone());
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
        let overflowed = !overflowed_keys.is_empty();
        inner.pending_overflow.extend(overflowed_keys);
        if overflowed {
            PublishDisposition::QueueOverflow
        } else if delivered {
            PublishDisposition::Delivered
        } else {
            PublishDisposition::NoSubscribers
        }
    }
}

/// Cloneable delivery service over the durable event store.
#[derive(Clone)]
pub struct SseService {
    store: EventStore,
    hub: EventHub,
    heartbeat_interval: Duration,
    clock: Arc<dyn UtcClock>,
}

impl fmt::Debug for SseService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SseService")
            .field("store", &self.store)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .finish_non_exhaustive()
    }
}

impl SseService {
    pub fn new(store: EventStore) -> Self {
        Self::with_timing(store, HEARTBEAT_INTERVAL, Arc::new(SystemUtcClock))
    }

    /// Creates delivery with an injected cadence and UTC source for tests.
    pub fn with_timing(
        store: EventStore,
        heartbeat_interval: Duration,
        clock: Arc<dyn UtcClock>,
    ) -> Self {
        assert!(
            !heartbeat_interval.is_zero(),
            "heartbeat interval must be positive"
        );
        Self {
            store,
            hub: EventHub::default(),
            heartbeat_interval,
            clock,
        }
    }

    /// Publishes an event that was reconstructed from the committed event log.
    /// The bounded handoff uses `try_send`, so a slow subscriber never blocks
    /// the mutation writer or another room's stream.
    pub fn publish_committed(&self, event: DurableEvent) -> PublishDisposition {
        self.hub.publish(event)
    }

    /// Resets and closes every active stream for a principal whose room access
    /// changed. A reconnect must pass the store authorization check again.
    pub fn authorization_changed(&self, room_id: &RoomId, principal_id: &PrincipalId) -> usize {
        self.hub
            .authorization_changed(&SubscriptionKey::new(room_id, principal_id))
    }

    /// Authorizes a room and prepares ordered replay from an optional SSE cursor.
    pub async fn subscribe(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        last_event_id: Option<&str>,
    ) -> Result<RoomEventStream, SubscribeError> {
        let after_sequence = last_event_id.map(parse_last_event_id).transpose()?;
        let registration = self.hub.register(room_id, principal_id)?;
        let decision = match self
            .store
            .replay(principal_id, room_id, after_sequence)
            .await
        {
            Ok(decision) => decision,
            Err(error) => {
                self.hub.unregister(registration.id);
                return Err(error.into());
            }
        };
        let (frames, close_after_initial) = match decision {
            ReplayDecision::Events(batch) => {
                let frames = batch
                    .into_events()
                    .into_iter()
                    .map(|event| {
                        Ok(SseFrame {
                            id: Some(event.room_sequence()),
                            event: event.event_type().to_owned(),
                            data: event.envelope()?,
                        })
                    })
                    .collect::<Result<VecDeque<_>, EventStoreError>>();
                match frames {
                    Ok(frames) => (frames, false),
                    Err(error) => {
                        self.hub.unregister(registration.id);
                        return Err(error.into());
                    }
                }
            }
            ReplayDecision::Reset { reason, .. } => (
                VecDeque::from([SseFrame::reset(room_id, reason.into())]),
                true,
            ),
        };
        Ok(RoomEventStream {
            room_id: room_id.clone(),
            initial: frames,
            close_after_initial,
            closed: false,
            last_sequence: after_sequence.unwrap_or(0),
            receiver: registration.receiver,
            reset_signal: registration.reset_signal,
            subscription_id: registration.id,
            subscription_key: registration.key,
            hub: self.hub.clone(),
            heartbeat_interval: self.heartbeat_interval,
            clock: Arc::clone(&self.clock),
        })
    }
}

/// One authenticated room stream. Reset frames terminate incremental delivery.
pub struct RoomEventStream {
    room_id: RoomId,
    initial: VecDeque<SseFrame>,
    close_after_initial: bool,
    closed: bool,
    last_sequence: i64,
    receiver: mpsc::Receiver<DurableEvent>,
    reset_signal: Arc<AtomicU8>,
    subscription_id: u64,
    subscription_key: SubscriptionKey,
    hub: EventHub,
    heartbeat_interval: Duration,
    clock: Arc<dyn UtcClock>,
}

impl fmt::Debug for RoomEventStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RoomEventStream")
            .field("room_id", &self.room_id)
            .field("initial_frames", &self.initial.len())
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl RoomEventStream {
    /// Waits for and returns the next complete SSE frame.
    pub async fn next_frame(&mut self) -> Option<SseFrame> {
        loop {
            if self.closed {
                return None;
            }
            if let Some(reason) = self.take_signaled_reset() {
                return Some(self.close_with_reset(reason));
            }
            if let Some(frame) = self.initial.pop_front() {
                if let Some(sequence) = frame.id() {
                    if sequence != self.last_sequence + 1 {
                        return Some(self.close_with_reset(ResetReason::SequenceGap));
                    }
                    self.last_sequence = sequence;
                }
                if self.close_after_initial && self.initial.is_empty() {
                    self.close();
                }
                return Some(frame);
            }

            tokio::select! {
                maybe_event = self.receiver.recv() => {
                    if let Some(reason) = self.take_signaled_reset() {
                        return Some(self.close_with_reset(reason));
                    }
                    let Some(event) = maybe_event else {
                        self.close();
                        return None;
                    };
                    if event.room_id() != &self.room_id {
                        return Some(self.close_with_reset(ResetReason::SequenceGap));
                    }
                    let sequence = event.room_sequence();
                    if sequence <= self.last_sequence {
                        continue;
                    }
                    if sequence != self.last_sequence + 1 {
                        return Some(self.close_with_reset(ResetReason::SequenceGap));
                    }
                    let data = match event.envelope() {
                        Ok(data) => data,
                        Err(_) => return Some(self.close_with_reset(ResetReason::SequenceGap)),
                    };
                    self.last_sequence = sequence;
                    return Some(SseFrame {
                        id: Some(sequence),
                        event: event.event_type().to_owned(),
                        data,
                    });
                }
                () = tokio::time::sleep(self.heartbeat_interval) => {
                    let at = self
                        .clock
                        .now()
                        .to_rfc3339_opts(SecondsFormat::Secs, true);
                    return Some(SseFrame {
                        id: None,
                        event: "heartbeat".to_owned(),
                        data: json!({
                            "at": at,
                            "room_id": self.room_id.as_str(),
                        }),
                    });
                }
            }
        }
    }

    fn take_signaled_reset(&self) -> Option<ResetReason> {
        let code = self.reset_signal.swap(0, Ordering::AcqRel);
        ResetReason::from_signal_code(code)
    }

    fn close_with_reset(&mut self, reason: ResetReason) -> SseFrame {
        if reason == ResetReason::QueueOverflow {
            self.hub.clear_pending_overflow(&self.subscription_key);
        }
        self.close();
        SseFrame::reset(&self.room_id, reason)
    }

    fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            self.hub.unregister(self.subscription_id);
            self.initial.clear();
            self.receiver.close();
            while self.receiver.try_recv().is_ok() {}
        }
    }
}

impl Drop for RoomEventStream {
    fn drop(&mut self) {
        self.close();
    }
}

fn parse_last_event_id(value: &str) -> Result<i64, SubscribeError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(SubscribeError::InvalidLastEventId);
    }
    value
        .parse::<i64>()
        .map_err(|_| SubscribeError::InvalidLastEventId)
}
