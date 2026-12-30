//! Ordered room-scoped SSE replay and framing.

use crate::auth::AuthState;
use crate::config::Mode;
use crate::live_portfolio::LivePortfolioService;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::Response;
use axum::routing::get;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::hash::Hash;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_live::portfolio_store::LIVE_PORTFOLIO_ROOM_ID;
use terminalq_store::disclosures::{
    DisclosureStore, PRIVACY_DURABLE_EVENT_TYPES, PrivacyDurableEvent,
};
use terminalq_store::events::{
    DurableEvent, EventStore, EventStoreError, ReplayCursor, ReplayDecision, ReplayLimits,
    ReplayPageDecision, ReplayReset,
};
use terminalq_store::tx::{CommittedEventPublisher, DispatchPublishResult};
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Subscriber queue size frozen by `contracts/events.yaml`.
pub const SUBSCRIBER_QUEUE_BOUND: usize = 64;
/// Durable stream heartbeat cadence frozen by `contracts/events.yaml`.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
/// Default count bound for one replay allocation.
pub const DEFAULT_REPLAY_EVENT_CAP: usize = 10_000;
/// Default encoded input-byte bound for one replay allocation.
pub const DEFAULT_REPLAY_BYTE_CAP: usize = 8 * 1024 * 1024;
/// Default number of simultaneous room-event subscribers.
pub const DEFAULT_SUBSCRIBER_CAP: usize = 1_024;
/// Maximum number of distinct `(room_id, principal_id)` keys retained in
/// `pending_overflow` before deterministic LRU eviction (`TQ-116`).
pub const DEFAULT_PENDING_OVERFLOW_KEY_CAP: usize = 4_096;
/// Maximum number of pending overflow generations tracked per
/// `(room_id, principal_id)` key (`TQ-116`).
pub const DEFAULT_PENDING_OVERFLOW_PER_KEY_CAP: usize = 64;
/// Maximum number of in-memory authorization-change or room-revocation
/// watermarks retained before deterministic LRU eviction (`TQ-116`).
pub const DEFAULT_WATERMARK_CAP: usize = 4_096;
/// Maximum number of owner-only live Night Wire event scopes retained in memory
/// (authoritative persistence lives in the live sidecar SQLite table).
pub const DEFAULT_OWNER_SCOPE_CAP: usize = 8_192;
/// Self-describing event-ID prefix for `OwnerOnly` live Night Wire events so
/// LRU eviction from `owner_only_event_scopes` can never fail open (`F009`).
pub const LIVE_OWNER_ONLY_EVENT_ID_PREFIX: &str = "evt_live_own_";

/// Resource limits for replay and active delivery registrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SseLimits {
    pub replay_event_cap: usize,
    pub replay_byte_cap: usize,
    pub subscriber_cap: usize,
}

impl Default for SseLimits {
    fn default() -> Self {
        Self {
            replay_event_cap: DEFAULT_REPLAY_EVENT_CAP,
            replay_byte_cap: DEFAULT_REPLAY_BYTE_CAP,
            subscriber_cap: DEFAULT_SUBSCRIBER_CAP,
        }
    }
}

/// Hard upper bounds on internal [`SseService`] overflow and watermark maps
/// (`TQ-116`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SseMapBounds {
    pub pending_overflow_key_cap: usize,
    pub pending_overflow_per_key_cap: usize,
    pub auth_change_watermark_cap: usize,
    pub room_revocation_watermark_cap: usize,
}

impl Default for SseMapBounds {
    fn default() -> Self {
        Self {
            pending_overflow_key_cap: DEFAULT_PENDING_OVERFLOW_KEY_CAP,
            pending_overflow_per_key_cap: DEFAULT_PENDING_OVERFLOW_PER_KEY_CAP,
            auth_change_watermark_cap: DEFAULT_WATERMARK_CAP,
            room_revocation_watermark_cap: DEFAULT_WATERMARK_CAP,
        }
    }
}

/// Live occupancy snapshot of [`SseService`]'s bounded hub maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SseMapStats {
    pub active_subscribers: usize,
    pub pending_overflow_keys: usize,
    pub pending_overflow_entries: usize,
    pub auth_change_watermarks: usize,
    pub room_revocation_watermarks: usize,
}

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
            Self::ReplayExpired => 3,
            Self::SequenceGap => 4,
        }
    }

    const fn from_signal_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::QueueOverflow),
            2 => Some(Self::AuthorizationChanged),
            3 => Some(Self::ReplayExpired),
            4 => Some(Self::SequenceGap),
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
    SubscriberLimit,
    DeliveryUnavailable,
    Store(EventStoreError),
}

impl fmt::Display for SubscribeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLastEventId => formatter.write_str("Last-Event-ID must be decimal digits"),
            Self::SubscriberLimit => formatter.write_str("event subscriber limit reached"),
            Self::DeliveryUnavailable => formatter.write_str("event delivery state is unavailable"),
            Self::Store(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for SubscribeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::InvalidLastEventId | Self::SubscriberLimit | Self::DeliveryUnavailable => None,
        }
    }
}

#[derive(Clone)]
struct SseRouteState {
    auth_states: Vec<AuthState>,
    service: SseService,
    live_portfolio: Option<LivePortfolioService>,
}

const ROOM_EVENTS_PROBLEM_INSTANCE: &str = "/api/v1/rooms/events";

/// Builds the authenticated public room-event endpoint.
pub fn router(auth: AuthState, service: SseService) -> Router {
    router_with_auth_states(vec![auth], service)
}

/// Builds the authenticated public room-event endpoint accepting one or more
/// server-side cookie authentication states (for multi-principal integration).
pub fn router_with_auth_states(auth_states: Vec<AuthState>, service: SseService) -> Router {
    Router::new()
        .route("/api/v1/rooms/{room_id}/events", get(room_events))
        .with_state(SseRouteState {
            auth_states,
            service,
            live_portfolio: None,
        })
}

/// Builds the authenticated `Mode::Live` room-event endpoint backed primarily by
/// durable [`SseService`] (room & privacy events from `live/store.sqlite3`) with
/// clean routing to [`LivePortfolioService`]'s sidecar event log for
/// `room_live_portfolio` (`portfolio.imported`) and sidecar-only live Night Wire
/// rooms (`TQ-114`).
pub fn router_with_live_portfolio(
    auth: AuthState,
    service: SseService,
    live_portfolio: LivePortfolioService,
) -> Router {
    Router::new()
        .route("/api/v1/rooms/{room_id}/events", get(room_events))
        .with_state(SseRouteState {
            auth_states: vec![auth],
            service,
            live_portfolio: Some(live_portfolio),
        })
}

async fn room_events(
    State(state): State<SseRouteState>,
    room_path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(credential) = crate::routes::session_cookie(&headers) else {
        return crate::routes::unauthorized(ROOM_EVENTS_PROBLEM_INSTANCE);
    };
    let Some(session) = state
        .auth_states
        .iter()
        .find_map(|auth| auth.authenticate(credential))
    else {
        return crate::routes::unauthorized(ROOM_EVENTS_PROBLEM_INSTANCE);
    };
    let supplied = crate::policy_guard::extract_client_supplied_principals(&headers);
    if supplied
        .iter()
        .any(|id| *id != session.principal.principal_id)
    {
        return crate::routes::forbidden("forbidden", ROOM_EVENTS_PROBLEM_INSTANCE);
    }
    let principal_id = match PrincipalId::parse(session.principal.principal_id) {
        Ok(principal_id) => principal_id,
        Err(_) => return crate::routes::internal_problem(ROOM_EVENTS_PROBLEM_INSTANCE),
    };
    if uri.query().is_some() {
        return crate::routes::validation(
            ROOM_EVENTS_PROBLEM_INSTANCE,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    let room_id = match room_path {
        Ok(Path(room_id)) => room_id,
        Err(_) => {
            return crate::routes::validation(
                ROOM_EVENTS_PROBLEM_INSTANCE,
                "room_id",
                "invalid_format",
                "Room identifier format is invalid.",
            );
        }
    };
    if !valid_contract_identifier(&room_id) {
        return crate::routes::validation(
            ROOM_EVENTS_PROBLEM_INSTANCE,
            "room_id",
            "invalid_format",
            "Room identifier format is invalid.",
        );
    }
    let room_id = match RoomId::parse(room_id) {
        Ok(room_id) => room_id,
        Err(_) => {
            return crate::routes::validation(
                ROOM_EVENTS_PROBLEM_INSTANCE,
                "room_id",
                "invalid_format",
                "Room identifier format is invalid.",
            );
        }
    };
    let last_event_id_name = HeaderName::from_static("last-event-id");
    let mut cursors = headers.get_all(&last_event_id_name).iter();
    let last_event_id = match cursors.next() {
        Some(value) => match value.to_str() {
            Ok(value) if cursors.next().is_none() => Some(value),
            _ => {
                return crate::routes::validation(
                    ROOM_EVENTS_PROBLEM_INSTANCE,
                    "Last-Event-ID",
                    "invalid_format",
                    "Last-Event-ID must be one decimal value.",
                );
            }
        },
        None => None,
    };

    // In `Mode::Live`, `room_live_portfolio` streams owner-only metadata
    // (`portfolio.imported`) from the isolated live sidecar event log.
    if room_id.as_str() == LIVE_PORTFOLIO_ROOM_ID {
        if let Some(ref live_portfolio) = state.live_portfolio {
            if live_portfolio.mode() == Mode::Live {
                return subscribe_live_sidecar_events(
                    live_portfolio,
                    session.principal.kind,
                    &principal_id,
                    &room_id,
                    last_event_id,
                )
                .await;
            }
        }
    }

    // Authorize room existence & caller membership FIRST before touching the
    // sidecar DB or mutating global `owner_only_event_scopes` (`F012`).
    match state.service.authorize_room(&principal_id, &room_id).await {
        Ok(()) => {
            if let Some(ref live_portfolio) = state.live_portfolio {
                if live_portfolio.mode() == Mode::Live
                    && hydrate_live_owner_event_scopes(live_portfolio, &state.service, &room_id)
                        .await
                        .is_err()
                {
                    return crate::routes::problem(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "https://terminalq.local/problems/unavailable",
                        "Service unavailable",
                        "The store is temporarily unavailable.",
                        "store_unavailable",
                        ROOM_EVENTS_PROBLEM_INSTANCE,
                    );
                }
            }
        }
        Err(EventStoreError::Unauthorized) => {
            return crate::routes::forbidden("forbidden", ROOM_EVENTS_PROBLEM_INSTANCE);
        }
        Err(EventStoreError::RoomNotFound) => {
            if let Some(ref live_portfolio) = state.live_portfolio {
                if live_portfolio.mode() == Mode::Live {
                    return subscribe_live_sidecar_events(
                        live_portfolio,
                        session.principal.kind,
                        &principal_id,
                        &room_id,
                        last_event_id,
                    )
                    .await;
                }
            }
            return crate::routes::problem(
                StatusCode::NOT_FOUND,
                "https://terminalq.local/problems/not-found",
                "Not found",
                "The requested resource is not available.",
                "room_not_found",
                ROOM_EVENTS_PROBLEM_INSTANCE,
            );
        }
        Err(_) => {
            return crate::routes::problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "https://terminalq.local/problems/unavailable",
                "Service unavailable",
                "The store is temporarily unavailable.",
                "store_unavailable",
                ROOM_EVENTS_PROBLEM_INSTANCE,
            );
        }
    }

    let stream = match state
        .service
        .subscribe(&principal_id, &room_id, last_event_id)
        .await
    {
        Ok(stream) => stream,
        Err(SubscribeError::InvalidLastEventId) => {
            return crate::routes::validation(
                ROOM_EVENTS_PROBLEM_INSTANCE,
                "Last-Event-ID",
                "invalid_format",
                "Last-Event-ID must be one decimal value.",
            );
        }
        Err(SubscribeError::Store(EventStoreError::Unauthorized)) => {
            return crate::routes::forbidden("forbidden", ROOM_EVENTS_PROBLEM_INSTANCE);
        }
        Err(SubscribeError::Store(EventStoreError::RoomNotFound)) => {
            if let Some(ref live_portfolio) = state.live_portfolio {
                if live_portfolio.mode() == Mode::Live {
                    return subscribe_live_sidecar_events(
                        live_portfolio,
                        session.principal.kind,
                        &principal_id,
                        &room_id,
                        last_event_id,
                    )
                    .await;
                }
            }
            return crate::routes::problem(
                StatusCode::NOT_FOUND,
                "https://terminalq.local/problems/not-found",
                "Not found",
                "The requested resource is not available.",
                "room_not_found",
                ROOM_EVENTS_PROBLEM_INSTANCE,
            );
        }
        Err(SubscribeError::SubscriberLimit | SubscribeError::DeliveryUnavailable) => {
            return crate::routes::problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "https://terminalq.local/problems/unavailable",
                "Service unavailable",
                "The store is temporarily unavailable.",
                "store_unavailable",
                ROOM_EVENTS_PROBLEM_INSTANCE,
            );
        }
        Err(SubscribeError::Store(_)) => {
            return crate::routes::problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "https://terminalq.local/problems/unavailable",
                "Service unavailable",
                "The store is temporarily unavailable.",
                "store_unavailable",
                ROOM_EVENTS_PROBLEM_INSTANCE,
            );
        }
    };

    let frames = stream::unfold(stream, |mut stream| async move {
        stream.next_frame().await.map(|frame| {
            let bytes = Bytes::from(frame.encode());
            (Ok::<Bytes, std::convert::Infallible>(bytes), stream)
        })
    });
    // A stream may outlive a session. Never send a frame after sign-out or rotation.
    let auth_states = state.auth_states;
    let credential = credential.to_owned();
    let frames = frames.take_while(move |_| {
        std::future::ready(
            auth_states
                .iter()
                .any(|auth| auth.authenticate(&credential).is_some()),
        )
    });
    let mut response = Response::new(Body::from_stream(frames));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn hydrate_live_owner_event_scopes(
    live_portfolio: &LivePortfolioService,
    service: &SseService,
    room_id: &RoomId,
) -> Result<(), ()> {
    let pool = live_portfolio.sidecar_pool().await.map_err(|_| ())?;
    let rows: Result<Vec<(String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT event_id, owner_principal_id FROM live_owner_only_event_scopes WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_all(&pool)
    .await;
    match rows {
        Ok(entries) => {
            for (event_id, owner_id) in entries {
                service.record_owner_only_event_scope(&event_id, &owner_id);
            }
            Ok(())
        }
        Err(err) => {
            // Legacy sidecar table (new store-backed OwnerOnly events use
            // self-describing `evt_live_own_` prefixes); ignore only
            // missing-table errors and fail closed on genuine storage
            // corruption.
            if err.to_string().contains("no such table") {
                Ok(())
            } else {
                Err(())
            }
        }
    }
}

async fn subscribe_live_sidecar_events(
    live_portfolio: &LivePortfolioService,
    principal_kind: &str,
    principal_id: &PrincipalId,
    room_id: &RoomId,
    last_event_id: Option<&str>,
) -> Response {
    if principal_kind != "human" {
        return crate::routes::forbidden("forbidden", ROOM_EVENTS_PROBLEM_INSTANCE);
    }
    match live_portfolio
        .is_room_member(room_id.as_str(), principal_id.as_str())
        .await
    {
        Some(true) => {}
        Some(false) => {
            return crate::routes::forbidden("forbidden", ROOM_EVENTS_PROBLEM_INSTANCE);
        }
        None => {
            return crate::routes::problem(
                StatusCode::NOT_FOUND,
                "https://terminalq.local/problems/not-found",
                "Not found",
                "The requested resource is not available.",
                "room_not_found",
                ROOM_EVENTS_PROBLEM_INSTANCE,
            );
        }
    }
    let after_cursor = match last_event_id.map(parse_last_event_id).transpose() {
        Ok(cursor) => cursor,
        Err(_) => {
            return crate::routes::validation(
                ROOM_EVENTS_PROBLEM_INSTANCE,
                "Last-Event-ID",
                "invalid_format",
                "Last-Event-ID must be one decimal value.",
            );
        }
    };
    let after_sequence = match after_cursor {
        None => None,
        Some(ReplayCursor::Sequence(seq)) => Some(seq),
        Some(ReplayCursor::AheadOfStore) => Some(i64::MAX),
    };
    let Ok(event_log) = live_portfolio.event_log().await else {
        return crate::routes::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "https://terminalq.local/problems/unavailable",
            "Service unavailable",
            "The store is temporarily unavailable.",
            "store_unavailable",
            ROOM_EVENTS_PROBLEM_INSTANCE,
        );
    };
    let Ok(event_stream) = event_log
        .subscribe(principal_id, room_id, after_sequence)
        .await
    else {
        return crate::routes::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "https://terminalq.local/problems/unavailable",
            "Service unavailable",
            "The store is temporarily unavailable.",
            "store_unavailable",
            ROOM_EVENTS_PROBLEM_INSTANCE,
        );
    };
    let frames = stream::unfold(event_stream, |mut stream| async move {
        stream.next_frame().await.map(|frame| {
            let bytes = Bytes::from(frame.encode());
            (Ok::<Bytes, std::convert::Infallible>(bytes), stream)
        })
    });
    let mut response = Response::new(Body::from_stream(frames));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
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

#[derive(Debug, Clone)]
enum HubDelivery {
    Event(DurableEvent),
    PrivacyFrame { sequence: i64, frame: SseFrame },
    SkipPrivateSeq(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PrivacyDeliveryScope {
    RoomMembers,
    OwnerOnly(Option<String>),
}

fn is_owner_only_privacy_event_type(event_type: &str) -> bool {
    PRIVACY_DURABLE_EVENT_TYPES.contains(&event_type) || event_type == "portfolio.imported"
}

fn privacy_delivery_scope(event_type: &str, payload_json: &str) -> PrivacyDeliveryScope {
    if !is_owner_only_privacy_event_type(event_type) {
        return PrivacyDeliveryScope::RoomMembers;
    }
    let owner = serde_json::from_str::<Value>(payload_json)
        .ok()
        .and_then(|value| {
            value
                .get("owner_principal_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    PrivacyDeliveryScope::OwnerOnly(owner)
}

#[derive(Debug)]
struct Subscriber {
    key: SubscriptionKey,
    sender: mpsc::Sender<HubDelivery>,
    reset_signal: Arc<AtomicU8>,
    overflow_generation: Arc<AtomicU64>,
    delivery_watermark: i64,
    history_visible_from_seq: i64,
    handoff_suppressed: bool,
    suppressed_through: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingOverflow {
    generation: u64,
    recovery_floor: i64,
}

#[derive(Debug)]
struct HubInner {
    next_id: u64,
    next_overflow_generation: u64,
    subscribers: HashMap<u64, Subscriber>,
    pending_overflow: HashMap<SubscriptionKey, VecDeque<PendingOverflow>>,
    pending_overflow_order: VecDeque<SubscriptionKey>,
    auth_change_watermarks: HashMap<SubscriptionKey, i64>,
    auth_change_watermark_order: VecDeque<SubscriptionKey>,
    room_revocation_watermarks: HashMap<String, i64>,
    room_revocation_watermark_order: VecDeque<String>,
    owner_only_event_scopes: HashMap<String, String>,
    owner_only_event_scopes_order: VecDeque<String>,
    owner_scope_cap: usize,
    map_bounds: SseMapBounds,
}

impl Default for HubInner {
    fn default() -> Self {
        Self {
            next_id: 0,
            next_overflow_generation: 0,
            subscribers: HashMap::new(),
            pending_overflow: HashMap::new(),
            pending_overflow_order: VecDeque::new(),
            auth_change_watermarks: HashMap::new(),
            auth_change_watermark_order: VecDeque::new(),
            room_revocation_watermarks: HashMap::new(),
            room_revocation_watermark_order: VecDeque::new(),
            owner_only_event_scopes: HashMap::new(),
            owner_only_event_scopes_order: VecDeque::new(),
            owner_scope_cap: DEFAULT_OWNER_SCOPE_CAP,
            map_bounds: SseMapBounds::default(),
        }
    }
}

#[derive(Debug, Clone)]
struct EventHub {
    inner: Arc<Mutex<HubInner>>,
    subscriber_cap: usize,
}

struct Registration {
    id: u64,
    key: SubscriptionKey,
    receiver: mpsc::Receiver<HubDelivery>,
    reset_signal: Arc<AtomicU8>,
    overflow_generation: Arc<AtomicU64>,
}

enum RegistrationOutcome {
    Registered(Registration),
    PendingOverflow,
    AuthorizationChanged,
}

enum HandoffOutcome {
    Active(i64),
    Reset(ResetReason),
    Aborted,
}

/// Removes a registration if a subscription future is cancelled mid-replay.
struct RegistrationGuard {
    hub: EventHub,
    registration: Option<Registration>,
}

impl RegistrationGuard {
    fn new(hub: EventHub, registration: Registration) -> Self {
        Self {
            hub,
            registration: Some(registration),
        }
    }

    fn disarm(mut self) -> Registration {
        self.registration
            .take()
            .expect("registration guard is armed")
    }

    fn reset_signal(&self) -> Arc<AtomicU8> {
        Arc::clone(
            &self
                .registration
                .as_ref()
                .expect("registration guard is armed")
                .reset_signal,
        )
    }
}

impl Drop for RegistrationGuard {
    fn drop(&mut self) {
        if let Some(registration) = self.registration.take() {
            self.hub.cancel_registration(registration);
        }
    }
}

impl EventHub {
    fn new(subscriber_cap: usize) -> Self {
        Self::with_map_bounds(subscriber_cap, SseMapBounds::default())
    }

    fn with_map_bounds(subscriber_cap: usize, map_bounds: SseMapBounds) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HubInner {
                map_bounds,
                ..HubInner::default()
            })),
            subscriber_cap,
        }
    }

    fn set_map_bounds(&self, bounds: SseMapBounds) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.map_bounds = bounds;
            enforce_hub_map_bounds_locked(&mut inner);
        }
    }

    fn map_stats(&self) -> SseMapStats {
        let Ok(inner) = self.inner.lock() else {
            return SseMapStats {
                active_subscribers: 0,
                pending_overflow_keys: 0,
                pending_overflow_entries: 0,
                auth_change_watermarks: 0,
                room_revocation_watermarks: 0,
            };
        };
        let pending_overflow_entries = inner.pending_overflow.values().map(VecDeque::len).sum();
        SseMapStats {
            active_subscribers: inner.subscribers.len(),
            pending_overflow_keys: inner.pending_overflow.len(),
            pending_overflow_entries,
            auth_change_watermarks: inner.auth_change_watermarks.len(),
            room_revocation_watermarks: inner.room_revocation_watermarks.len(),
        }
    }

    fn record_owner_only_event_scope(&self, event_id: &str, owner_principal_id: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            let inner = &mut *guard;
            let key = event_id.to_owned();
            let cap = inner.owner_scope_cap.max(1);
            inner
                .owner_only_event_scopes
                .insert(key.clone(), owner_principal_id.to_owned());
            touch_order(&mut inner.owner_only_event_scopes_order, key.clone());
            evict_lru_to_cap(
                &mut inner.owner_only_event_scopes,
                &mut inner.owner_only_event_scopes_order,
                cap,
                Some(&key),
                |_| true,
            );
        }
    }

    fn set_owner_scope_cap(&self, cap: usize) {
        if let Ok(mut guard) = self.inner.lock() {
            let inner = &mut *guard;
            let effective = cap.max(1);
            inner.owner_scope_cap = effective;
            evict_lru_to_cap(
                &mut inner.owner_only_event_scopes,
                &mut inner.owner_only_event_scopes_order,
                effective,
                None,
                |_| true,
            );
        }
    }

    fn resolve_event_scope(
        &self,
        event_id: &str,
        event_type: &str,
        payload_json: &str,
        actor_principal_id: Option<&PrincipalId>,
    ) -> PrivacyDeliveryScope {
        let Ok(inner) = self.inner.lock() else {
            return match privacy_delivery_scope(event_type, payload_json) {
                PrivacyDeliveryScope::OwnerOnly(_) => PrivacyDeliveryScope::OwnerOnly(None),
                PrivacyDeliveryScope::RoomMembers => {
                    if event_id.starts_with(LIVE_OWNER_ONLY_EVENT_ID_PREFIX) {
                        PrivacyDeliveryScope::OwnerOnly(None)
                    } else {
                        PrivacyDeliveryScope::RoomMembers
                    }
                }
            };
        };
        resolve_event_scope_locked(
            &inner,
            event_id,
            event_type,
            payload_json,
            actor_principal_id,
        )
    }

    fn register(
        &self,
        room_id: &RoomId,
        principal_id: &PrincipalId,
        delivery_watermark: i64,
        history_visible_from_seq: i64,
        cursor_seq: Option<i64>,
    ) -> Result<RegistrationOutcome, SubscribeError> {
        let key = SubscriptionKey::new(room_id, principal_id);
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| SubscribeError::DeliveryUnavailable)?;
        if let Some(c_seq) = cursor_seq {
            if let Some(wm) = auth_change_watermark_locked(&inner, &key) {
                if c_seq < wm {
                    return Ok(RegistrationOutcome::AuthorizationChanged);
                }
            }
        }
        if inner
            .pending_overflow
            .get(&key)
            .is_some_and(|generations| !generations.is_empty())
        {
            return Ok(RegistrationOutcome::PendingOverflow);
        }
        if inner.subscribers.len() >= self.subscriber_cap {
            return Err(SubscribeError::SubscriberLimit);
        }
        let (sender, receiver) = mpsc::channel(SUBSCRIBER_QUEUE_BOUND);
        let reset_signal = Arc::new(AtomicU8::new(0));
        let overflow_generation = Arc::new(AtomicU64::new(0));
        let id = inner.next_id;
        inner.next_id = inner.next_id.wrapping_add(1);
        inner.subscribers.insert(
            id,
            Subscriber {
                key: key.clone(),
                sender,
                reset_signal: Arc::clone(&reset_signal),
                overflow_generation: Arc::clone(&overflow_generation),
                delivery_watermark,
                history_visible_from_seq,
                handoff_suppressed: true,
                suppressed_through: delivery_watermark,
            },
        );
        Ok(RegistrationOutcome::Registered(Registration {
            id,
            key,
            receiver,
            reset_signal,
            overflow_generation,
        }))
    }

    fn unregister(&self, id: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.subscribers.remove(&id);
        }
    }

    fn finish_handoff(
        &self,
        id: u64,
        reset_signal: &AtomicU8,
        replay_watermark: Option<i64>,
        fallback_reset: Option<ResetReason>,
        cursor_seq: Option<i64>,
    ) -> Result<HandoffOutcome, SubscribeError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| SubscribeError::DeliveryUnavailable)?;
        let signaled_reset = ResetReason::from_signal_code(reset_signal.load(Ordering::Acquire));

        if let Some(fallback_reset) = fallback_reset {
            inner.subscribers.remove(&id);
            return Ok(HandoffOutcome::Reset(
                signaled_reset.unwrap_or(fallback_reset),
            ));
        }

        let Some(replay_watermark) = replay_watermark else {
            inner.subscribers.remove(&id);
            return Ok(match signaled_reset {
                Some(reason) => HandoffOutcome::Reset(reason),
                None => HandoffOutcome::Aborted,
            });
        };

        let Some(subscriber_key) = inner.subscribers.get(&id).map(|sub| sub.key.clone()) else {
            return match signaled_reset {
                Some(reason) => Ok(HandoffOutcome::Reset(reason)),
                None => Err(SubscribeError::DeliveryUnavailable),
            };
        };
        if let Some(c_seq) = cursor_seq {
            if let Some(wm) = auth_change_watermark_locked(&inner, &subscriber_key) {
                if c_seq < wm {
                    inner.subscribers.remove(&id);
                    return Ok(HandoffOutcome::Reset(ResetReason::AuthorizationChanged));
                }
            }
        }
        let subscriber = inner
            .subscribers
            .get_mut(&id)
            .expect("subscriber verified present above");
        let replay_through = replay_watermark.max(subscriber.suppressed_through);
        subscriber.delivery_watermark = replay_through;
        subscriber.handoff_suppressed = false;
        Ok(HandoffOutcome::Active(replay_through))
    }

    fn cancel_registration(&self, registration: Registration) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.subscribers.remove(&registration.id);
            let generation = registration.overflow_generation.load(Ordering::Acquire);
            if generation != 0 {
                remove_pending_overflow(&mut inner, &registration.key, generation);
            }
        }
    }

    fn acknowledge_snapshot(&self, key: &SubscriptionKey, watermark: i64) {
        if let Ok(mut inner) = self.inner.lock() {
            let remove_key = if let Some(pending) = inner.pending_overflow.get_mut(key) {
                pending.retain(|overflow| overflow.recovery_floor > watermark);
                pending.is_empty()
            } else {
                false
            };
            if remove_key {
                remove_pending_overflow_key_locked(&mut inner, key);
            }
        }
    }

    fn auth_change_watermark(&self, room_id: &RoomId, principal_id: &PrincipalId) -> Option<i64> {
        let Ok(inner) = self.inner.lock() else {
            return None;
        };
        let key = SubscriptionKey::new(room_id, principal_id);
        auth_change_watermark_locked(&inner, &key)
    }

    fn signal_room_revocation(
        &self,
        room_id: &RoomId,
        owner_principal_id: &PrincipalId,
        watermark_seq: i64,
    ) -> usize {
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        let room_str = room_id.as_str();
        let effective_seq = watermark_seq.max(1);
        record_room_revocation_watermark_locked(&mut inner, room_str.to_owned(), effective_seq);

        let mut other_principals = Vec::new();
        let mut reset_count = 0;
        inner.subscribers.retain(|_, subscriber| {
            if subscriber.key.room_id == room_str
                && subscriber.key.principal_id != owner_principal_id.as_str()
            {
                subscriber.reset_signal.store(
                    ResetReason::AuthorizationChanged.signal_code(),
                    Ordering::Release,
                );
                other_principals.push(subscriber.key.clone());
                reset_count += 1;
                false
            } else {
                true
            }
        });
        for key in other_principals {
            remove_pending_overflow_key_locked(&mut inner, &key);
        }
        reset_count
    }

    fn signal_authorization_changed_at(
        &self,
        room_id: &RoomId,
        principal_id: &PrincipalId,
        watermark_seq: i64,
    ) -> usize {
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        let key = SubscriptionKey::new(room_id, principal_id);
        record_auth_change_watermark_locked(&mut inner, key.clone(), watermark_seq.max(1));
        remove_pending_overflow_key_locked(&mut inner, &key);
        let mut reset_count = 0;
        inner.subscribers.retain(|_, subscriber| {
            if subscriber.key == key {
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

    fn authorization_changed(&self, key: &SubscriptionKey) -> usize {
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        remove_pending_overflow_key_locked(&mut inner, key);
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

    fn authorization_changed_room(&self, room_id: &RoomId) -> usize {
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        authorization_changed_room_locked(&mut inner, room_id.as_str())
    }

    fn reset_room(&self, room_id: &RoomId, reason: ResetReason) -> PublishDisposition {
        let Ok(mut inner) = self.inner.lock() else {
            return PublishDisposition::DeliveryUnavailable;
        };
        let room_id = room_id.as_str();
        let mut reset = false;
        inner.subscribers.retain(|_, subscriber| {
            if subscriber.key.room_id == room_id {
                subscriber
                    .reset_signal
                    .store(reason.signal_code(), Ordering::Release);
                reset = true;
                false
            } else {
                true
            }
        });
        if reset {
            PublishDisposition::Delivered
        } else {
            PublishDisposition::NoSubscribers
        }
    }

    fn publish(&self, event: DurableEvent) -> PublishDisposition {
        let Ok(mut inner) = self.inner.lock() else {
            return PublishDisposition::DeliveryUnavailable;
        };
        let room_id = event.room_id().as_str();
        if event.event_type() == "room.expired" {
            return if authorization_changed_room_locked(&mut inner, room_id) > 0 {
                PublishDisposition::Delivered
            } else {
                PublishDisposition::NoSubscribers
            };
        }

        let removed_principal: Option<String> = if event.event_type() == "member.removed" {
            serde_json::from_str::<Value>(event.payload_json())
                .ok()
                .and_then(|value| {
                    value
                        .get("principal_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
        } else {
            None
        };
        if let Some(removed_pid) = removed_principal.as_deref() {
            inner
                .pending_overflow
                .retain(|key, _| !(key.room_id == room_id && key.principal_id == removed_pid));
            inner
                .pending_overflow_order
                .retain(|key| !(key.room_id == room_id && key.principal_id == removed_pid));
        }

        let privacy_scope = resolve_event_scope_locked(
            &inner,
            event.event_id(),
            event.event_type(),
            event.payload_json(),
            event.actor_principal_id(),
        );
        let is_service_revoked = event.event_type() == "service.revoked";
        let recovery_floor = event.room_sequence();
        if is_service_revoked {
            record_room_revocation_watermark_locked(
                &mut inner,
                room_id.to_owned(),
                recovery_floor.max(1),
            );
        }

        let mut delivered = false;
        let mut overflowed = Vec::new();
        let mut revoked_other_principals = Vec::new();
        let mut next_generation = inner.next_overflow_generation;
        inner.subscribers.retain(|_, subscriber| {
            if subscriber.key.room_id != room_id {
                return true;
            }
            if removed_principal
                .as_deref()
                .is_some_and(|pid| subscriber.key.principal_id == pid)
            {
                subscriber.reset_signal.store(
                    ResetReason::AuthorizationChanged.signal_code(),
                    Ordering::Release,
                );
                delivered = true;
                return false;
            }
            if is_service_revoked {
                let authorized_owner = match &privacy_scope {
                    PrivacyDeliveryScope::OwnerOnly(owner_opt) => owner_opt
                        .as_deref()
                        .is_some_and(|owner| owner == subscriber.key.principal_id),
                    PrivacyDeliveryScope::RoomMembers => false,
                };
                if !authorized_owner {
                    subscriber.reset_signal.store(
                        ResetReason::AuthorizationChanged.signal_code(),
                        Ordering::Release,
                    );
                    revoked_other_principals.push(subscriber.key.clone());
                    delivered = true;
                    return false;
                }
            }
            if event.room_sequence() < subscriber.history_visible_from_seq {
                subscriber.delivery_watermark =
                    subscriber.delivery_watermark.max(event.room_sequence());
                delivered = true;
                return true;
            }
            if event.room_sequence() <= subscriber.delivery_watermark {
                delivered = true;
                return true;
            }
            let delivery_item = match &privacy_scope {
                PrivacyDeliveryScope::RoomMembers => HubDelivery::Event(event.clone()),
                PrivacyDeliveryScope::OwnerOnly(owner_opt) => {
                    let authorized_owner = owner_opt
                        .as_deref()
                        .is_some_and(|owner| owner == subscriber.key.principal_id);
                    if authorized_owner {
                        HubDelivery::Event(event.clone())
                    } else {
                        HubDelivery::SkipPrivateSeq(event.room_sequence())
                    }
                }
            };
            if subscriber.handoff_suppressed {
                subscriber.suppressed_through =
                    subscriber.suppressed_through.max(event.room_sequence());
                delivered = true;
                return true;
            }
            match subscriber.sender.try_send(delivery_item) {
                Ok(()) => {
                    subscriber.delivery_watermark = event.room_sequence();
                    delivered = true;
                    true
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    next_generation = next_generation.wrapping_add(1);
                    if next_generation == 0 {
                        next_generation = 1;
                    }
                    subscriber
                        .overflow_generation
                        .store(next_generation, Ordering::Release);
                    subscriber
                        .reset_signal
                        .store(ResetReason::QueueOverflow.signal_code(), Ordering::Release);
                    overflowed.push((
                        subscriber.key.clone(),
                        PendingOverflow {
                            generation: next_generation,
                            recovery_floor,
                        },
                    ));
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
        inner.next_overflow_generation = next_generation;
        for key in revoked_other_principals {
            remove_pending_overflow_key_locked(&mut inner, &key);
        }
        let had_overflow = !overflowed.is_empty();
        for (key, overflow) in overflowed {
            record_pending_overflow_locked(&mut inner, key, overflow);
        }
        if had_overflow {
            PublishDisposition::QueueOverflow
        } else if delivered {
            PublishDisposition::Delivered
        } else {
            PublishDisposition::NoSubscribers
        }
    }

    fn publish_privacy_event(
        &self,
        event: &PrivacyDurableEvent,
        is_revocation: bool,
        explicit_owner: Option<&PrincipalId>,
    ) -> usize {
        let effective_revocation = is_revocation || event.event_type() == "service.revoked";
        let seq = event.room_sequence();
        let maybe_frame = event.envelope().ok().map(|envelope| SseFrame {
            id: Some(seq),
            event: event.event_type().to_owned(),
            data: envelope,
        });
        if !effective_revocation && maybe_frame.is_none() {
            return 0;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        let room_id = event.room_id().as_str();
        let privacy_scope = resolve_event_scope_locked(
            &inner,
            event.event_id(),
            event.event_type(),
            event.payload_json(),
            event.actor_principal_id(),
        );
        if effective_revocation {
            record_room_revocation_watermark_locked(&mut inner, room_id.to_owned(), seq.max(1));
        }
        let mut delivered_count = 0_usize;
        let mut overflowed = Vec::new();
        let mut revoked_other_principals = Vec::new();
        let mut next_generation = inner.next_overflow_generation;
        inner.subscribers.retain(|_, subscriber| {
            if subscriber.key.room_id != room_id {
                return true;
            }
            let authorized_owner = match &privacy_scope {
                PrivacyDeliveryScope::RoomMembers => {
                    explicit_owner.is_none_or(|owner| owner.as_str() == subscriber.key.principal_id)
                }
                PrivacyDeliveryScope::OwnerOnly(owner_opt) => {
                    let matches_payload_owner = owner_opt
                        .as_deref()
                        .is_some_and(|owner| owner == subscriber.key.principal_id);
                    let matches_explicit_owner = explicit_owner
                        .is_none_or(|owner| owner.as_str() == subscriber.key.principal_id);
                    matches_payload_owner && matches_explicit_owner
                }
            };
            if effective_revocation && !authorized_owner {
                subscriber.reset_signal.store(
                    ResetReason::AuthorizationChanged.signal_code(),
                    Ordering::Release,
                );
                revoked_other_principals.push(subscriber.key.clone());
                return false;
            }
            if seq < subscriber.history_visible_from_seq {
                subscriber.delivery_watermark = subscriber.delivery_watermark.max(seq);
                return true;
            }
            if seq <= subscriber.delivery_watermark {
                return true;
            }
            let (delivery_item, counts_as_delivery) = match &privacy_scope {
                PrivacyDeliveryScope::RoomMembers => {
                    let Some(ref frame) = maybe_frame else {
                        return true;
                    };
                    (
                        HubDelivery::PrivacyFrame {
                            sequence: seq,
                            frame: frame.clone(),
                        },
                        true,
                    )
                }
                PrivacyDeliveryScope::OwnerOnly(_) => {
                    if authorized_owner {
                        let Some(ref frame) = maybe_frame else {
                            return true;
                        };
                        (
                            HubDelivery::PrivacyFrame {
                                sequence: seq,
                                frame: frame.clone(),
                            },
                            true,
                        )
                    } else {
                        (HubDelivery::SkipPrivateSeq(seq), false)
                    }
                }
            };
            if subscriber.handoff_suppressed {
                subscriber.suppressed_through = subscriber.suppressed_through.max(seq);
                return true;
            }
            match subscriber.sender.try_send(delivery_item) {
                Ok(()) => {
                    subscriber.delivery_watermark = seq;
                    if counts_as_delivery {
                        delivered_count += 1;
                    }
                    true
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    next_generation = next_generation.wrapping_add(1);
                    if next_generation == 0 {
                        next_generation = 1;
                    }
                    subscriber
                        .overflow_generation
                        .store(next_generation, Ordering::Release);
                    subscriber
                        .reset_signal
                        .store(ResetReason::QueueOverflow.signal_code(), Ordering::Release);
                    overflowed.push((
                        subscriber.key.clone(),
                        PendingOverflow {
                            generation: next_generation,
                            recovery_floor: seq,
                        },
                    ));
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
        inner.next_overflow_generation = next_generation;
        for key in revoked_other_principals {
            remove_pending_overflow_key_locked(&mut inner, &key);
        }
        for (key, overflow) in overflowed {
            record_pending_overflow_locked(&mut inner, key, overflow);
        }
        delivered_count
    }
}

fn resolve_event_scope_locked(
    inner: &HubInner,
    event_id: &str,
    event_type: &str,
    payload_json: &str,
    actor_principal_id: Option<&PrincipalId>,
) -> PrivacyDeliveryScope {
    match privacy_delivery_scope(event_type, payload_json) {
        PrivacyDeliveryScope::OwnerOnly(owner) => PrivacyDeliveryScope::OwnerOnly(owner),
        PrivacyDeliveryScope::RoomMembers => match inner.owner_only_event_scopes.get(event_id) {
            Some(owner) => PrivacyDeliveryScope::OwnerOnly(Some(owner.clone())),
            None if event_id.starts_with(LIVE_OWNER_ONLY_EVENT_ID_PREFIX) => {
                // Self-describing fail-closed fallback: even if an `evt_live_own_*`
                // scope entry was evicted from the bounded LRU cache, it remains
                // strictly scoped to its durable `actor_principal_id` (or `None`
                // matching zero principals if absent) and can never fail open (`F009`).
                PrivacyDeliveryScope::OwnerOnly(
                    actor_principal_id.map(|pid| pid.as_str().to_owned()),
                )
            }
            None => PrivacyDeliveryScope::RoomMembers,
        },
    }
}

fn touch_order<K: PartialEq>(order: &mut VecDeque<K>, key: K) {
    order.retain(|existing| existing != &key);
    order.push_back(key);
}

fn trim_pending_overflow_queue(queue: &mut VecDeque<PendingOverflow>, per_key_cap: usize) {
    let cap = per_key_cap.max(1);
    while queue.len() > cap {
        if let Some(evicted) = queue.pop_front() {
            if let Some(front) = queue.front_mut() {
                front.recovery_floor = front.recovery_floor.max(evicted.recovery_floor);
            }
        } else {
            break;
        }
    }
}

fn evict_lru_to_cap<K, V, F>(
    map: &mut HashMap<K, V>,
    order: &mut VecDeque<K>,
    cap: usize,
    pinned: Option<&K>,
    is_idle: F,
) where
    K: Eq + Hash + Clone,
    F: Fn(&K) -> bool,
{
    let effective_cap = cap.max(1);
    while map.len() > effective_cap {
        let idle_pos = order
            .iter()
            .position(|candidate| pinned != Some(candidate) && is_idle(candidate));
        let evict_pos =
            idle_pos.or_else(|| order.iter().position(|candidate| pinned != Some(candidate)));
        if let Some(pos) = evict_pos {
            if let Some(evicted_key) = order.remove(pos) {
                map.remove(&evicted_key);
                continue;
            }
        }
        let fallback_key = map
            .keys()
            .find(|candidate| pinned != Some(*candidate))
            .cloned();
        if let Some(evicted_key) = fallback_key {
            map.remove(&evicted_key);
            order.retain(|existing| existing != &evicted_key);
        } else {
            break;
        }
    }
}

fn remove_pending_overflow_key_locked(inner: &mut HubInner, key: &SubscriptionKey) {
    inner.pending_overflow.remove(key);
    inner
        .pending_overflow_order
        .retain(|existing| existing != key);
}

fn record_pending_overflow_locked(
    inner: &mut HubInner,
    key: SubscriptionKey,
    overflow: PendingOverflow,
) {
    let per_key_cap = inner.map_bounds.pending_overflow_per_key_cap.max(1);
    let key_cap = inner.map_bounds.pending_overflow_key_cap.max(1);
    {
        let queue = inner.pending_overflow.entry(key.clone()).or_default();
        queue.push_back(overflow);
        trim_pending_overflow_queue(queue, per_key_cap);
    }
    touch_order(&mut inner.pending_overflow_order, key.clone());
    evict_lru_to_cap(
        &mut inner.pending_overflow,
        &mut inner.pending_overflow_order,
        key_cap,
        Some(&key),
        |_| true,
    );
}

fn record_auth_change_watermark_locked(
    inner: &mut HubInner,
    key: SubscriptionKey,
    watermark_seq: i64,
) {
    let cap = inner.map_bounds.auth_change_watermark_cap.max(1);
    let entry = inner.auth_change_watermarks.entry(key.clone()).or_insert(0);
    *entry = (*entry).max(watermark_seq.max(1));
    touch_order(&mut inner.auth_change_watermark_order, key.clone());
    let subscribers = &inner.subscribers;
    evict_lru_to_cap(
        &mut inner.auth_change_watermarks,
        &mut inner.auth_change_watermark_order,
        cap,
        Some(&key),
        |candidate| !subscribers.values().any(|sub| sub.key == *candidate),
    );
}

fn record_room_revocation_watermark_locked(
    inner: &mut HubInner,
    room_id: String,
    watermark_seq: i64,
) {
    let cap = inner.map_bounds.room_revocation_watermark_cap.max(1);
    let entry = inner
        .room_revocation_watermarks
        .entry(room_id.clone())
        .or_insert(0);
    *entry = (*entry).max(watermark_seq.max(1));
    touch_order(&mut inner.room_revocation_watermark_order, room_id.clone());
    let subscribers = &inner.subscribers;
    evict_lru_to_cap(
        &mut inner.room_revocation_watermarks,
        &mut inner.room_revocation_watermark_order,
        cap,
        Some(&room_id),
        |candidate| {
            !subscribers
                .values()
                .any(|sub| sub.key.room_id == *candidate)
        },
    );
}

fn enforce_hub_map_bounds_locked(inner: &mut HubInner) {
    let per_key_cap = inner.map_bounds.pending_overflow_per_key_cap.max(1);
    for queue in inner.pending_overflow.values_mut() {
        trim_pending_overflow_queue(queue, per_key_cap);
    }
    let key_cap = inner.map_bounds.pending_overflow_key_cap.max(1);
    evict_lru_to_cap(
        &mut inner.pending_overflow,
        &mut inner.pending_overflow_order,
        key_cap,
        None,
        |_| true,
    );
    let auth_cap = inner.map_bounds.auth_change_watermark_cap.max(1);
    let room_cap = inner.map_bounds.room_revocation_watermark_cap.max(1);
    let subscribers = &inner.subscribers;
    evict_lru_to_cap(
        &mut inner.auth_change_watermarks,
        &mut inner.auth_change_watermark_order,
        auth_cap,
        None,
        |candidate| !subscribers.values().any(|sub| sub.key == *candidate),
    );
    evict_lru_to_cap(
        &mut inner.room_revocation_watermarks,
        &mut inner.room_revocation_watermark_order,
        room_cap,
        None,
        |candidate| {
            !subscribers
                .values()
                .any(|sub| sub.key.room_id == *candidate)
        },
    );
}

fn auth_change_watermark_locked(inner: &HubInner, key: &SubscriptionKey) -> Option<i64> {
    let principal_wm = inner.auth_change_watermarks.get(key).copied();
    let room_wm = inner
        .room_revocation_watermarks
        .get(key.room_id.as_str())
        .copied();
    match (principal_wm, room_wm) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn authorization_changed_room_locked(inner: &mut HubInner, room_id: &str) -> usize {
    inner
        .pending_overflow
        .retain(|key, _| key.room_id != room_id);
    inner
        .pending_overflow_order
        .retain(|key| key.room_id != room_id);
    let mut reset_count = 0;
    inner.subscribers.retain(|_, subscriber| {
        if subscriber.key.room_id == room_id {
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

fn remove_pending_overflow(inner: &mut HubInner, key: &SubscriptionKey, generation: u64) {
    let remove_key = if let Some(generations) = inner.pending_overflow.get_mut(key) {
        if let Some(position) = generations
            .iter()
            .position(|pending| pending.generation == generation)
        {
            generations.remove(position);
        }
        generations.is_empty()
    } else {
        false
    };
    if remove_key {
        remove_pending_overflow_key_locked(inner, key);
    }
}

/// Cloneable delivery service over the durable event store.
#[derive(Clone)]
pub struct SseService {
    store: EventStore,
    disclosure_store: Option<DisclosureStore>,
    hub: EventHub,
    heartbeat_interval: Duration,
    limits: SseLimits,
    clock: Arc<dyn UtcClock>,
}

impl fmt::Debug for SseService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SseService")
            .field("store", &self.store)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl SseService {
    pub fn new(store: EventStore) -> Self {
        Self::with_limits(
            store,
            HEARTBEAT_INTERVAL,
            Arc::new(SystemUtcClock),
            SseLimits::default(),
        )
    }

    /// Creates delivery with an injected cadence and UTC source for tests.
    pub fn with_timing(
        store: EventStore,
        heartbeat_interval: Duration,
        clock: Arc<dyn UtcClock>,
    ) -> Self {
        Self::with_limits(store, heartbeat_interval, clock, SseLimits::default())
    }

    /// Creates delivery with explicit replay and subscriber resource limits.
    pub fn with_limits(
        store: EventStore,
        heartbeat_interval: Duration,
        clock: Arc<dyn UtcClock>,
        limits: SseLimits,
    ) -> Self {
        assert!(
            !heartbeat_interval.is_zero(),
            "heartbeat interval must be positive"
        );
        assert!(
            limits.replay_event_cap > 0 && limits.replay_byte_cap > 0 && limits.subscriber_cap > 0,
            "SSE limits must be positive"
        );
        Self {
            store,
            disclosure_store: None,
            hub: EventHub::new(limits.subscriber_cap),
            heartbeat_interval,
            limits,
            clock,
        }
    }

    /// Attaches a [`DisclosureStore`] so durable `service.revoked` watermarks
    /// and privacy event replay filtering remain restart-safe.
    pub fn with_disclosure_store(mut self, disclosure_store: DisclosureStore) -> Self {
        self.disclosure_store = Some(disclosure_store);
        self
    }

    /// Overrides the hard upper bounds on internal overflow and watermark maps
    /// (`TQ-116`).
    pub fn with_map_bounds(self, bounds: SseMapBounds) -> Self {
        assert!(
            bounds.pending_overflow_key_cap > 0
                && bounds.pending_overflow_per_key_cap > 0
                && bounds.auth_change_watermark_cap > 0
                && bounds.room_revocation_watermark_cap > 0,
            "SSE map bounds must be positive"
        );
        self.hub.set_map_bounds(bounds);
        self
    }

    /// Returns a live occupancy snapshot of internal hub maps for diagnostics
    /// and deterministic bound verification.
    pub fn map_stats(&self) -> SseMapStats {
        self.hub.map_stats()
    }

    /// Registers an owner-only visibility scope for a durable event ID committed
    /// by live Night Wire into `durable_events` so non-owner subscribers skip it
    /// without breaking sequence continuity (`F001`).
    pub fn record_owner_only_event_scope(&self, event_id: &str, owner_principal_id: &str) {
        self.hub
            .record_owner_only_event_scope(event_id, owner_principal_id);
    }

    /// Overrides the in-memory LRU capacity of `owner_only_event_scopes` (used
    /// by tests to verify fail-closed eviction behavior under `F009`).
    pub fn with_owner_scope_cap(self, cap: usize) -> Self {
        assert!(cap > 0, "owner scope cap must be positive");
        self.hub.set_owner_scope_cap(cap);
        self
    }

    /// Returns the current number of entries in `owner_only_event_scopes`
    /// (used by tests verifying zero cache churn on unauthorized requests).
    pub fn owner_scope_cache_len(&self) -> usize {
        self.hub
            .inner
            .lock()
            .map(|inner| inner.owner_only_event_scopes.len())
            .unwrap_or(0)
    }

    /// Verifies room existence and caller membership in `EventStore` without
    /// consuming subscriber capacity or touching sidecar state (`F012`).
    async fn authorize_room(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
    ) -> Result<(), EventStoreError> {
        let now = self.clock.now();
        self.store
            .authorize_room_with_boundary_at(principal_id, room_id, now)
            .await
            .map(|_| ())
    }

    /// Publishes an authorized [`PrivacyDurableEvent`] to live subscribers
    /// while enforcing strict owner-only delivery for `PRIVACY_DURABLE_EVENT_TYPES`.
    pub fn publish_privacy_event(&self, event: &PrivacyDurableEvent) -> usize {
        self.hub.publish_privacy_event(event, false, None)
    }

    /// Delivers `service.revoked` strictly to `owner_principal_id`, records the
    /// revocation watermark, and signals `reset(authorization_changed)` to
    /// non-owner live subscribers in the affected room.
    pub fn notify_service_revoked(
        &self,
        owner_principal_id: &PrincipalId,
        revoked_event: &PrivacyDurableEvent,
    ) -> usize {
        self.hub
            .publish_privacy_event(revoked_event, true, Some(owner_principal_id))
    }

    /// Records a room-wide revocation watermark and resets non-owner active
    /// streams when a revocation affects multiple rooms.
    pub fn signal_room_revocation(
        &self,
        room_id: &RoomId,
        owner_principal_id: &PrincipalId,
        watermark_seq: i64,
    ) -> usize {
        self.hub
            .signal_room_revocation(room_id, owner_principal_id, watermark_seq)
    }

    /// Signals `reset(authorization_changed)` to active streams for
    /// `(room_id, principal_id)` and records the replay watermark so stale
    /// `Last-Event-ID` reconnects reset cleanly.
    pub fn signal_authorization_changed_at(
        &self,
        room_id: &RoomId,
        principal_id: &PrincipalId,
        watermark_seq: i64,
    ) -> usize {
        self.hub
            .signal_authorization_changed_at(room_id, principal_id, watermark_seq)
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

    /// Resets and closes every active stream in `room_id` (e.g., when a
    /// temporary room expires).
    pub fn authorization_changed_room(&self, room_id: &RoomId) -> usize {
        self.hub.authorization_changed_room(room_id)
    }

    /// Authorizes a room and prepares ordered replay from an optional SSE cursor.
    pub async fn subscribe(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        last_event_id: Option<&str>,
    ) -> Result<RoomEventStream, SubscribeError> {
        let now = self.clock.now();
        let initial_boundary = self
            .store
            .authorize_room_with_boundary_at(principal_id, room_id, now)
            .await?;
        let after_sequence = last_event_id.map(parse_last_event_id).transpose()?;
        let cursor_seq = match after_sequence {
            Some(ReplayCursor::Sequence(seq)) => Some(seq),
            Some(ReplayCursor::AheadOfStore) | None => None,
        };
        let replay_limits = ReplayLimits {
            event_cap: self.limits.replay_event_cap,
            byte_cap: self.limits.replay_byte_cap,
        };
        if let Some(c_seq) = cursor_seq {
            let in_mem_wm = self.hub.auth_change_watermark(room_id, principal_id);
            let durable_wm = match self.disclosure_store.as_ref() {
                Some(ds) => ds
                    .durable_service_revoked_watermark(room_id)
                    .await
                    .map_err(|_| SubscribeError::DeliveryUnavailable)?,
                None => None,
            };
            let effective_wm = match (in_mem_wm, durable_wm) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            if let Some(watermark) = effective_wm {
                if c_seq < watermark {
                    return Ok(self.terminal_reset_stream(
                        principal_id,
                        room_id,
                        after_sequence,
                        ResetReason::AuthorizationChanged,
                        replay_limits,
                    ));
                }
            }
        }

        // Decide terminal replay outcomes before consuming subscriber capacity.
        // A second replay after registration closes the replay/live race while
        // the guard keeps cancellation during that read leak-free.
        let decision = self
            .store
            .replay_at(principal_id, room_id, after_sequence, replay_limits, now)
            .await?;
        let (delivery_watermark, initial_visible_from) = match &decision {
            ReplayDecision::Reset { reason, .. } => {
                return Ok(self.terminal_reset_stream(
                    principal_id,
                    room_id,
                    after_sequence,
                    (*reason).into(),
                    replay_limits,
                ));
            }
            ReplayDecision::Events(window) => {
                // A reconnect watermark at or above an overflow's recovery floor
                // confirms that the authoritative snapshot covered every dropped
                // event. Newer committed events remain eligible for replay.
                if let Some(ReplayCursor::Sequence(sequence)) = after_sequence {
                    self.hub.acknowledge_snapshot(
                        &SubscriptionKey::new(room_id, principal_id),
                        sequence,
                    );
                }
                (window.latest_sequence(), window.history_visible_from_seq())
            }
        };

        let registration = match self.hub.register(
            room_id,
            principal_id,
            delivery_watermark,
            initial_visible_from.max(initial_boundary.history_visible_from_seq),
            cursor_seq,
        )? {
            RegistrationOutcome::Registered(registration) => registration,
            RegistrationOutcome::AuthorizationChanged => {
                return Ok(self.terminal_reset_stream(
                    principal_id,
                    room_id,
                    after_sequence,
                    ResetReason::AuthorizationChanged,
                    replay_limits,
                ));
            }
            RegistrationOutcome::PendingOverflow => {
                return Ok(self.pending_overflow_stream(
                    principal_id,
                    room_id,
                    after_sequence,
                    replay_limits,
                ));
            }
        };
        let registration_id = registration.id;
        let registration = RegistrationGuard::new(self.hub.clone(), registration);
        let reset_signal = registration.reset_signal();

        // Re-check durable service.revoked watermark AFTER registration so a
        // concurrent revocation committed between the pre-check and `register`
        // cannot slip past with a stale cursor.
        if let (Some(c_seq), Some(ds)) = (cursor_seq, self.disclosure_store.as_ref()) {
            let durable_wm = match ds.durable_service_revoked_watermark(room_id).await {
                Ok(wm) => wm,
                Err(_) => {
                    let _ = self.hub.finish_handoff(
                        registration_id,
                        &reset_signal,
                        None,
                        None,
                        cursor_seq,
                    );
                    return Err(SubscribeError::DeliveryUnavailable);
                }
            };
            if let Some(watermark) = durable_wm {
                if c_seq < watermark {
                    let reason = match self.hub.finish_handoff(
                        registration_id,
                        &reset_signal,
                        None,
                        Some(ResetReason::AuthorizationChanged),
                        cursor_seq,
                    )? {
                        HandoffOutcome::Reset(reason) => reason,
                        HandoffOutcome::Active(_) | HandoffOutcome::Aborted => {
                            ResetReason::AuthorizationChanged
                        }
                    };
                    return Ok(self.terminal_reset_stream(
                        principal_id,
                        room_id,
                        after_sequence,
                        reason,
                        replay_limits,
                    ));
                }
            }
        }

        let decision = match self
            .store
            .replay_at(
                principal_id,
                room_id,
                after_sequence,
                replay_limits,
                self.clock.now(),
            )
            .await
        {
            Ok(decision) => decision,
            Err(error) => {
                match self.hub.finish_handoff(
                    registration_id,
                    &reset_signal,
                    None,
                    None,
                    cursor_seq,
                )? {
                    HandoffOutcome::Reset(reason) => {
                        return Ok(self.terminal_reset_stream(
                            principal_id,
                            room_id,
                            after_sequence,
                            reason,
                            replay_limits,
                        ));
                    }
                    HandoffOutcome::Aborted => return Err(error.into()),
                    HandoffOutcome::Active(_) => {
                        unreachable!("an aborted handoff cannot become active")
                    }
                }
            }
        };
        let (replay_through, last_sequence, history_visible_from_seq, expires_at) = match decision {
            ReplayDecision::Events(window) => {
                let start_after = window.replay_start_after();
                match self.hub.finish_handoff(
                    registration_id,
                    &reset_signal,
                    Some(window.latest_sequence()),
                    None,
                    cursor_seq,
                )? {
                    HandoffOutcome::Active(latest) => (
                        (latest > start_after).then_some(latest),
                        start_after,
                        window.history_visible_from_seq(),
                        window.expires_at(),
                    ),
                    HandoffOutcome::Reset(reason) => {
                        return Ok(self.terminal_reset_stream(
                            principal_id,
                            room_id,
                            after_sequence,
                            reason,
                            replay_limits,
                        ));
                    }
                    HandoffOutcome::Aborted => {
                        unreachable!("a completed replay handoff cannot be aborted")
                    }
                }
            }
            ReplayDecision::Reset { reason, .. } => {
                let reason = match self.hub.finish_handoff(
                    registration_id,
                    &reset_signal,
                    None,
                    Some(reason.into()),
                    cursor_seq,
                )? {
                    HandoffOutcome::Reset(reason) => reason,
                    HandoffOutcome::Active(_) | HandoffOutcome::Aborted => {
                        unreachable!("a terminal replay decision must reset the handoff")
                    }
                };
                return Ok(self.terminal_reset_stream(
                    principal_id,
                    room_id,
                    after_sequence,
                    reason,
                    replay_limits,
                ));
            }
        };
        let registration = registration.disarm();
        Ok(RoomEventStream {
            principal_id: principal_id.clone(),
            room_id: room_id.clone(),
            store: self.store.clone(),
            replay_limits,
            replay_through,
            replay_events: VecDeque::new(),
            initial: VecDeque::new(),
            close_after_initial: false,
            closed: false,
            last_sequence,
            history_visible_from_seq,
            expires_at,
            receiver: registration.receiver,
            reset_signal: registration.reset_signal,
            subscription_id: Some(registration.id),
            hub: self.hub.clone(),
            heartbeat_interval: self.heartbeat_interval,
            next_heartbeat: Instant::now() + self.heartbeat_interval,
            clock: Arc::clone(&self.clock),
        })
    }

    fn terminal_reset_stream(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: Option<ReplayCursor>,
        reason: ResetReason,
        replay_limits: ReplayLimits,
    ) -> RoomEventStream {
        self.terminal_stream(principal_id, room_id, after_sequence, reason, replay_limits)
    }

    fn pending_overflow_stream(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: Option<ReplayCursor>,
        replay_limits: ReplayLimits,
    ) -> RoomEventStream {
        self.terminal_stream(
            principal_id,
            room_id,
            after_sequence,
            ResetReason::QueueOverflow,
            replay_limits,
        )
    }

    fn terminal_stream(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        after_sequence: Option<ReplayCursor>,
        reason: ResetReason,
        replay_limits: ReplayLimits,
    ) -> RoomEventStream {
        let (sender, receiver) = mpsc::channel(1);
        drop(sender);
        let last_sequence = match after_sequence {
            Some(ReplayCursor::Sequence(sequence)) => sequence,
            Some(ReplayCursor::AheadOfStore) | None => 0,
        };
        RoomEventStream {
            principal_id: principal_id.clone(),
            room_id: room_id.clone(),
            store: self.store.clone(),
            replay_limits,
            replay_through: None,
            replay_events: VecDeque::new(),
            initial: VecDeque::from([SseFrame::reset(room_id, reason)]),
            close_after_initial: true,
            closed: false,
            last_sequence,
            history_visible_from_seq: 0,
            expires_at: None,
            receiver,
            reset_signal: Arc::new(AtomicU8::new(0)),
            subscription_id: None,
            hub: self.hub.clone(),
            heartbeat_interval: self.heartbeat_interval,
            next_heartbeat: Instant::now() + self.heartbeat_interval,
            clock: Arc::clone(&self.clock),
        }
    }
}

impl CommittedEventPublisher for SseService {
    fn publish_committed(&self, event: DurableEvent) -> DispatchPublishResult {
        match SseService::publish_committed(self, event) {
            PublishDisposition::DeliveryUnavailable => DispatchPublishResult::Retry,
            PublishDisposition::NoSubscribers
            | PublishDisposition::Delivered
            | PublishDisposition::QueueOverflow => DispatchPublishResult::Accepted,
        }
    }

    fn reset_room(&self, room_id: &RoomId, reason: ReplayReset) -> DispatchPublishResult {
        match self.hub.reset_room(room_id, reason.into()) {
            PublishDisposition::DeliveryUnavailable => DispatchPublishResult::Retry,
            PublishDisposition::NoSubscribers
            | PublishDisposition::Delivered
            | PublishDisposition::QueueOverflow => DispatchPublishResult::Accepted,
        }
    }
}

/// One authenticated room stream. Reset frames terminate incremental delivery.
pub struct RoomEventStream {
    principal_id: PrincipalId,
    room_id: RoomId,
    store: EventStore,
    replay_limits: ReplayLimits,
    replay_through: Option<i64>,
    replay_events: VecDeque<DurableEvent>,
    initial: VecDeque<SseFrame>,
    close_after_initial: bool,
    closed: bool,
    last_sequence: i64,
    history_visible_from_seq: i64,
    expires_at: Option<DateTime<Utc>>,
    receiver: mpsc::Receiver<HubDelivery>,
    reset_signal: Arc<AtomicU8>,
    subscription_id: Option<u64>,
    hub: EventHub,
    heartbeat_interval: Duration,
    next_heartbeat: Instant,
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
                if self.close_after_initial && self.initial.is_empty() {
                    self.close();
                }
                return Some(frame);
            }
            if let Some(expires_at) = self.expires_at {
                if self.clock.now() >= expires_at {
                    match self
                        .store
                        .authorize_room_with_boundary_at(
                            &self.principal_id,
                            &self.room_id,
                            self.clock.now(),
                        )
                        .await
                    {
                        Ok(boundary) => {
                            self.expires_at = boundary.expires_at;
                            self.history_visible_from_seq = boundary.history_visible_from_seq;
                        }
                        Err(EventStoreError::Unauthorized | EventStoreError::RoomNotFound) => {
                            return Some(self.close_with_reset(ResetReason::AuthorizationChanged));
                        }
                        Err(_) => {
                            self.close();
                            return None;
                        }
                    }
                }
            }
            if Instant::now() >= self.next_heartbeat {
                if let Err(EventStoreError::Unauthorized | EventStoreError::RoomNotFound) = self
                    .store
                    .authorize_room_with_boundary_at(
                        &self.principal_id,
                        &self.room_id,
                        self.clock.now(),
                    )
                    .await
                {
                    return Some(self.close_with_reset(ResetReason::AuthorizationChanged));
                }
                return Some(self.heartbeat_frame());
            }
            if let Some(event) = self.replay_events.pop_front() {
                match self.event_frame(event) {
                    Ok(Some(frame)) => return Some(frame),
                    Ok(None) => continue,
                    Err(reason) => return Some(self.close_with_reset(reason)),
                }
            }
            if let Some(through_sequence) = self.replay_through {
                if self.last_sequence >= through_sequence {
                    self.replay_through = None;
                    continue;
                }
                match self
                    .store
                    .replay_page_at(
                        &self.principal_id,
                        &self.room_id,
                        self.last_sequence,
                        through_sequence,
                        self.replay_limits,
                        self.clock.now(),
                    )
                    .await
                {
                    Ok(ReplayPageDecision::Events(page)) => {
                        self.replay_events = page.into_events().into();
                        if self.replay_events.is_empty() {
                            self.replay_through = None;
                            continue;
                        }
                        continue;
                    }
                    Ok(ReplayPageDecision::Reset { reason }) => {
                        return Some(self.close_with_reset(reason.into()));
                    }
                    Err(EventStoreError::ReplayEventTooLarge | EventStoreError::CorruptData(_)) => {
                        return Some(self.close_with_reset(ResetReason::SequenceGap));
                    }
                    Err(EventStoreError::Unauthorized | EventStoreError::RoomNotFound) => {
                        return Some(self.close_with_reset(ResetReason::AuthorizationChanged));
                    }
                    Err(_) => {
                        self.close();
                        return None;
                    }
                }
            }

            let next_wake = match self.expires_at {
                Some(exp) => {
                    let remaining = (exp - self.clock.now())
                        .to_std()
                        .unwrap_or(Duration::ZERO)
                        .max(Duration::from_millis(1));
                    self.next_heartbeat.min(Instant::now() + remaining)
                }
                None => self.next_heartbeat,
            };

            tokio::select! {
                biased;
                () = tokio::time::sleep_until(next_wake) => {
                    continue;
                }
                maybe_delivery = self.receiver.recv() => {
                    if let Some(reason) = self.take_signaled_reset() {
                        return Some(self.close_with_reset(reason));
                    }
                    let Some(delivery) = maybe_delivery else {
                        self.close();
                        return None;
                    };
                    let frame_result = match delivery {
                        HubDelivery::Event(event) => self.event_frame(event),
                        HubDelivery::PrivacyFrame { sequence, frame } => {
                            self.privacy_frame(sequence, frame)
                        }
                        HubDelivery::SkipPrivateSeq(seq) => {
                            self.skip_private_seq(seq).map(|()| None)
                        }
                    };
                    match frame_result {
                        Ok(Some(frame)) => return Some(frame),
                        Ok(None) => continue,
                        Err(reason) => return Some(self.close_with_reset(reason)),
                    }
                }
            }
        }
    }

    fn advance_sequence(&mut self, sequence: i64) -> Result<bool, ResetReason> {
        if sequence < self.history_visible_from_seq {
            if sequence > self.last_sequence {
                self.last_sequence = sequence;
            }
            return Ok(false);
        }
        if sequence <= self.last_sequence {
            return Ok(false);
        }
        let expected_next = self
            .last_sequence
            .saturating_add(1)
            .max(self.history_visible_from_seq);
        if sequence != expected_next {
            return Err(ResetReason::SequenceGap);
        }
        self.last_sequence = sequence;
        Ok(true)
    }

    fn event_frame(&mut self, event: DurableEvent) -> Result<Option<SseFrame>, ResetReason> {
        if event.room_id() != &self.room_id {
            return Err(ResetReason::SequenceGap);
        }
        let sequence = event.room_sequence();
        if !self.advance_sequence(sequence)? {
            return Ok(None);
        }
        if let PrivacyDeliveryScope::OwnerOnly(owner_opt) = self.hub.resolve_event_scope(
            event.event_id(),
            event.event_type(),
            event.payload_json(),
            event.actor_principal_id(),
        ) {
            if owner_opt.as_deref() != Some(self.principal_id.as_str()) {
                return Ok(None);
            }
        }
        let data = event.envelope().map_err(|_| ResetReason::SequenceGap)?;
        Ok(Some(SseFrame {
            id: Some(sequence),
            event: event.event_type().to_owned(),
            data,
        }))
    }

    fn privacy_frame(
        &mut self,
        sequence: i64,
        frame: SseFrame,
    ) -> Result<Option<SseFrame>, ResetReason> {
        if !self.advance_sequence(sequence)? {
            return Ok(None);
        }
        Ok(Some(frame))
    }

    fn skip_private_seq(&mut self, sequence: i64) -> Result<(), ResetReason> {
        self.advance_sequence(sequence).map(|_| ())
    }

    fn heartbeat_frame(&mut self) -> SseFrame {
        let now = Instant::now();
        while self.next_heartbeat <= now {
            self.next_heartbeat += self.heartbeat_interval;
        }
        let at = self.clock.now().to_rfc3339_opts(SecondsFormat::Secs, true);
        SseFrame {
            id: None,
            event: "heartbeat".to_owned(),
            data: json!({
                "at": at,
                "room_id": self.room_id.as_str(),
            }),
        }
    }

    fn take_signaled_reset(&self) -> Option<ResetReason> {
        let code = self.reset_signal.swap(0, Ordering::AcqRel);
        ResetReason::from_signal_code(code)
    }

    fn close_with_reset(&mut self, reason: ResetReason) -> SseFrame {
        self.close();
        SseFrame::reset(&self.room_id, reason)
    }

    fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            if let Some(subscription_id) = self.subscription_id.take() {
                self.hub.unregister(subscription_id);
            }
            self.initial.clear();
            self.replay_events.clear();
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

fn valid_contract_identifier(value: &str) -> bool {
    let Some((prefix, suffix)) = value.split_once('_') else {
        return false;
    };
    !prefix.is_empty()
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && prefix
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
        && !suffix.is_empty()
        && suffix.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
        && suffix
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

fn parse_last_event_id(value: &str) -> Result<ReplayCursor, SubscribeError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(SubscribeError::InvalidLastEventId);
    }
    let normalized = value.trim_start_matches('0');
    if normalized.is_empty() {
        return Ok(ReplayCursor::Sequence(0));
    }
    const MAX_I64_DECIMAL: &str = "9223372036854775807";
    if normalized.len() > MAX_I64_DECIMAL.len()
        || (normalized.len() == MAX_I64_DECIMAL.len() && normalized > MAX_I64_DECIMAL)
    {
        return Ok(ReplayCursor::AheadOfStore);
    }
    normalized
        .parse::<i64>()
        .map(ReplayCursor::Sequence)
        .map_err(|_| SubscribeError::InvalidLastEventId)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;
    use terminalq_domain::ids::{EventId, IdempotencyKey};
    use terminalq_domain::room::ResourceId;
    use terminalq_store::idempotency::RequestFingerprint;
    use terminalq_store::tx::{AtomicMutationStore, CreateResourceMutation, NewEvent};

    async fn committed_test_event(room_id: &RoomId, principal_id: &PrincipalId) -> DurableEvent {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .expect("sqlite options")
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("connect sqlite memory");
        sqlx::raw_sql(include_str!(
            "../../terminalq-store/migrations/0001_initial.sql"
        ))
        .execute(&pool)
        .await
        .expect("apply migration");
        sqlx::raw_sql(include_str!(
            "../../terminalq-store/migrations/0003_event_dispatch_cursors.sql"
        ))
        .execute(&pool)
        .await
        .expect("apply dispatch migration");
        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at) \
             VALUES (?, 'human', 'Cancellation Reader', '2026-01-01T00:00:00Z')",
        )
        .bind(principal_id.as_str())
        .execute(&pool)
        .await
        .expect("seed principal");
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at) \
             VALUES (?, ?, 'Cancellation Room', '2026-01-01T00:00:00Z')",
        )
        .bind(room_id.as_str())
        .bind(principal_id.as_str())
        .execute(&pool)
        .await
        .expect("seed room");
        terminalq_store::migrations::migrate(&pool)
            .await
            .expect("migrate test store");
        let mutations = AtomicMutationStore::new(pool.clone());
        mutations.initialize().await.expect("initialize store");
        mutations
            .create_resource(CreateResourceMutation {
                actor_principal_id: principal_id.clone(),
                operation: "room_submission_create".to_owned(),
                idempotency_key: IdempotencyKey::parse("request:cancel-burst")
                    .expect("idempotency key"),
                request_fingerprint: RequestFingerprint::from_bytes(b"cancel-burst"),
                room_id: room_id.clone(),
                resource_id: ResourceId::parse("submission_cancel_burst")
                    .expect("resource id"),
                expected_room_revision: None,
                unmatchable_expected_room_revision: None,
                final_room_revision_json_pointer: None,
                state_json: r#"{"status":"filed"}"#.to_owned(),
                occurred_at: "2026-01-01T00:00:00Z".to_owned(),
                events: vec![NewEvent::new(
                    EventId::parse("evt_cancel-burst.0001").expect("event id"),
                    "submission.filing",
                    r#"{"submission_id":"submission_cancel_burst","step_id":"step_0001","label":"Step 1","status":"complete"}"#,
                    "2026-01-01T00:00:01Z",
                )
                .expect("event")],
            })
            .await
            .expect("commit event");
        EventStore::new(pool)
            .committed_after(room_id, 0)
            .await
            .expect("read event")
            .pop()
            .expect("one event")
    }

    #[tokio::test]
    async fn overflow_during_cancelled_replay_drops_its_phantom_marker() {
        let hub = EventHub::new(1);
        let room_id = RoomId::parse("room_cancel_burst").expect("room id");
        let principal_id = PrincipalId::parse("prn_cancel_human").expect("principal id");
        let event = committed_test_event(&room_id, &principal_id).await;
        let outcome = hub
            .register(&room_id, &principal_id, 0, 0, None)
            .expect("registration");
        let RegistrationOutcome::Registered(registration) = outcome else {
            panic!("unexpected pending overflow");
        };
        let registration_id = registration.id;
        let guard = RegistrationGuard::new(hub.clone(), registration);
        let reset_signal = guard.reset_signal();
        assert!(matches!(
            hub.finish_handoff(registration_id, &reset_signal, Some(0), None, None),
            Ok(HandoffOutcome::Active(0))
        ));
        let sender = hub
            .inner
            .lock()
            .expect("hub lock")
            .subscribers
            .values()
            .next()
            .expect("registered subscriber")
            .sender
            .clone();

        for _ in 0..SUBSCRIBER_QUEUE_BOUND {
            sender
                .try_send(HubDelivery::Event(event.clone()))
                .expect("fill replay handoff queue");
        }
        assert_eq!(
            hub.publish(event),
            PublishDisposition::QueueOverflow,
            "burst overflows while subscription is still replaying"
        );
        drop(guard);

        let outcome = hub
            .register(&room_id, &principal_id, 0, 0, None)
            .expect("cancelled replay releases subscriber capacity");
        assert!(
            matches!(outcome, RegistrationOutcome::Registered(_)),
            "cancelled replay must not leave a phantom pending overflow"
        );
    }

    #[tokio::test]
    async fn cancelling_during_replay_drops_registration_guard_without_pollution() {
        let hub = EventHub::new(1);
        let room_id = RoomId::parse("room_cancel").expect("room id");
        let principal_id = PrincipalId::parse("prn_cancel_human").expect("principal id");
        let task_hub = hub.clone();
        let task_room = room_id.clone();
        let task_principal = principal_id.clone();
        let (registered_tx, registered_rx) = tokio::sync::oneshot::channel();
        let pending = tokio::spawn(async move {
            let outcome = task_hub
                .register(&task_room, &task_principal, 0, 0, None)
                .expect("registration");
            let RegistrationOutcome::Registered(registration) = outcome else {
                panic!("unexpected pending overflow");
            };
            let _guard = RegistrationGuard::new(task_hub, registration);
            registered_tx.send(()).expect("test receiver");
            std::future::pending::<()>().await;
        });
        registered_rx
            .await
            .expect("registration reached replay wait");
        assert!(matches!(
            hub.register(&room_id, &principal_id, 0, 0, None),
            Err(SubscribeError::SubscriberLimit)
        ));

        pending.abort();
        let _ = pending.await;
        let outcome = hub
            .register(&room_id, &principal_id, 0, 0, None)
            .expect("cancelled replay released registration");
        let RegistrationOutcome::Registered(registration) = outcome else {
            panic!("unexpected pending overflow");
        };
        assert_eq!(registration.reset_signal.load(Ordering::Acquire), 0);
        hub.unregister(registration.id);
    }
}
