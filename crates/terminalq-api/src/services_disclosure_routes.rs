//! Authenticated `/api/v1/me/services*`, `/api/v1/me/disclosures*`,
//! `/api/v1/rooms/{room_id}/privacy-policy`, temporary-room promotion privacy
//! hook, and per-principal authorized SSE delivery/replay
//! (`terminalq-04-memory-services:T405`).
//!
//! Enforces R006, R007, R016 and D005/D007/D009:
//! - Strict `cookieAuth`, loopback `Host`/`Origin`, `Cache-Control: no-store`,
//!   `X-Content-Type-Options: nosniff`, and duplicate-key JSON rejection (`400`).
//! - Read-only personal services (`portfolio`, `watchlist`, `market_data`) with
//!   zero automatic grants; invalid write/trading scopes fail closed with HTTP
//!   `400` (never `422`); stale revisions fail closed with HTTP `409`
//!   `PrivacyConflictProblem`.
//! - Immediate (`<=1s`) service revocation fires [`RevocationBus`], invalidates
//!   dependent grants/disclosures/partitioned cache entries, emits per-principal
//!   authorized SSE notifications (`service.revoked`), and emits
//!   `reset (reason: authorization_changed)` on replay across the revocation
//!   boundary without exposing revoked resources or client-side filtering.
//! - Read-versus-disclosure proposals remain owner-visible only until owner
//!   explicitly approves exact `(content_sha256, destination_room_id,
//!   audience_scope, policy_version, expected_revision)`; bot self-approval
//!   fails closed with HTTP `403`; drift or races return HTTP `409`
//!   `PrivacyConflictProblem`.
//! - Temporary rooms surface pre-creation expiry/survival rules, default memory
//!   capture to `disabled` (with optional recall disablement), refuse expired
//!   access, and retain only explicitly confirmed content, audience and
//!   retention policy via [`RoomPromotionPrivacyHook`].

#![forbid(unsafe_code)]

use crate::auth::{AuthState, Session};
use crate::errors::{
    CACHE_CONTROL_NO_STORE, ForbiddenCode, NotFoundCode, PROBLEM_MEDIA_TYPE, ProblemDetails,
    ProblemFieldError, sanitize_problem_instance,
};
use crate::policy_guard::{
    AllowedOrigin, apply_no_store_headers, extract_client_supplied_principals,
    validate_request_host_and_origin,
};
use crate::rooms_lifecycle::{
    RoomPromotionHookContext, RoomPromotionPrivacyHook, RoomsLifecycleState,
    router_with_state as rooms_router_with_state,
};
use crate::routes;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::stream;
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyService,
    PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::RoomId;
use terminalq_runtime::approval_resume::{
    ApprovalAutoResumer, ApprovalResumeError, DisclosureContinuationHook, DisclosureEventSink,
    DisclosureResumeDispatch,
};
use terminalq_runtime::revocation_bus::{
    AccountRef, RevocationBus, RevocationError, ServiceBindingRegistration,
};
use terminalq_store::approvals::ApprovalStore;
use terminalq_store::disclosures::{
    AtomicPromotionRequest, DecideDisclosureRequest, DisclosureAudienceScope,
    DisclosureDecisionKind, DisclosureList, DisclosureStatus, DisclosureStore,
    DisclosureStoreError, ListDisclosuresFilter, MemoryCaptureMode, PRIVACY_DURABLE_EVENT_TYPES,
    PrivacyDurableEvent, PromotionRetentionPolicy, RoomPrivacyPolicy, TemporaryRoomPrivacyRules,
    UpdateRoomPrivacyPolicyRequest, default_temporary_room_privacy_rules,
};
use terminalq_store::events::{EventStore, EventStoreError, ReplayCursor};
use terminalq_store::room_lifecycle::{RoomDetailRecord, RoomLifecycleStore};
use terminalq_store::service_bindings::{
    ConnectServiceBindingRequest, PrivacyConflictCode, RevokeServiceBindingRequest, ServiceBinding,
    ServiceBindingError, ServiceBindingStore, ServiceConnectionStatus, ServiceProcessingPolicy,
    ServiceProviderKind, UpdateServiceBindingRequest, VaultStatus,
};
use tokio::sync::mpsc;
use tokio::time::Instant;

const ME_SERVICES_PATH: &str = "/api/v1/me/services";
const ME_SERVICE_ITEM_PATH: &str = "/api/v1/me/services/{binding_id}";
const ME_SERVICE_REVOKE_PATH: &str = "/api/v1/me/services/{binding_id}/revoke";
const ME_DISCLOSURES_PATH: &str = "/api/v1/me/disclosures";
const ME_DISCLOSURE_DECIDE_PATH: &str = "/api/v1/me/disclosures/{disclosure_id}/decide";
const ROOM_PRIVACY_POLICY_PATH: &str = "/api/v1/rooms/{room_id}/privacy-policy";
const ROOM_EVENTS_PATH: &str = "/api/v1/rooms/{room_id}/events";

const FALLBACK_SERVICES_INSTANCE: &str = "/api/v1/me/services";
const FALLBACK_DISCLOSURES_INSTANCE: &str = "/api/v1/me/disclosures";
const FALLBACK_PRIVACY_INSTANCE: &str = "/api/v1/rooms/_/privacy-policy";
const FALLBACK_EVENTS_INSTANCE: &str = "/api/v1/rooms/_/events";

const MAX_JSON_BODY_BYTES: usize = 64 * 1024;
const MAX_IDENTIFIER_LEN: usize = 128;
const DEFAULT_LIST_LIMIT: usize = 50;
const MAX_LIST_LIMIT: usize = 100;
const MAX_SERVICE_IDEMPOTENCY_ENTRIES: usize = 1_024;
const MAX_TRACKED_PRINCIPALS: usize = 256;
const SSE_SUBSCRIBER_QUEUE_BOUND: usize = 64;
const SSE_REPLAY_EVENT_CAP: usize = 10_000;
const SSE_REPLAY_BYTE_CAP: usize = 8 * 1024 * 1024;
const SSE_SUBSCRIBER_CAP: usize = 1_024;
const SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

/// Frozen OpenAPI constants for `components.schemas.PrivacyConflictProblem` (HTTP 409).
pub const PROBLEM_SAFE_TYPE_PRIVACY_CONFLICT: &str =
    "https://terminalq.local/problems/privacy-conflict";
pub const PROBLEM_SAFE_TITLE_PRIVACY_CONFLICT: &str = "Conflict";
pub const PROBLEM_SAFE_DETAIL_PRIVACY_CONFLICT: &str =
    "The privacy operation could not be completed because of a conflict.";

/// Closed RFC 9457 `409 PrivacyConflictProblem` payload matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrivacyConflictProblem {
    #[serde(rename = "type")]
    pub problem_type: &'static str,
    pub title: &'static str,
    pub status: u16,
    pub detail: &'static str,
    pub code: &'static str,
    pub instance: String,
}

impl PrivacyConflictProblem {
    pub fn new(code: PrivacyConflictCode, instance: impl Into<String>) -> Self {
        Self {
            problem_type: PROBLEM_SAFE_TYPE_PRIVACY_CONFLICT,
            title: PROBLEM_SAFE_TITLE_PRIVACY_CONFLICT,
            status: StatusCode::CONFLICT.as_u16(),
            detail: PROBLEM_SAFE_DETAIL_PRIVACY_CONFLICT,
            code: code.as_str(),
            instance: sanitize_problem_instance(&instance.into()),
        }
    }
}

/// Serializes an exact RFC 9457 `409 PrivacyConflictProblem` response with
/// `application/problem+json` and `Cache-Control: no-store`.
pub fn privacy_conflict_response(code: PrivacyConflictCode, instance: &str) -> Response {
    let problem = PrivacyConflictProblem::new(code, instance);
    let Ok(body) = serde_json::to_vec(&problem) else {
        return routes::internal_problem(instance);
    };
    let mut response = (StatusCode::CONFLICT, body).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(PROBLEM_MEDIA_TYPE));
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
    );
    apply_no_store_headers(&mut response);
    response
}

/// Returns the server-authored temporary-room expiry and survival rules surfaced
/// before creating or contributing to a temporary room (R016, D005).
pub fn temporary_room_privacy_rules_preview(
    ttl_hours: Option<u32>,
) -> Result<TemporaryRoomPrivacyRules, DisclosureStoreError> {
    default_temporary_room_privacy_rules(ttl_hours)
}

// ============================================================================
// Wire response & request models matching contracts/openapi.yaml
// ============================================================================

/// Wire response matching `components.schemas.ServiceBindingList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceBindingListResponse {
    pub principal_id: String,
    pub items: Vec<ServiceBinding>,
    pub next_cursor: Option<String>,
    pub total: u64,
}

/// Wire response matching `components.schemas.ServiceRevokeResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRevokeResultResponse {
    pub binding: ServiceBinding,
    pub revocation_epoch: u64,
    pub policy_version: u64,
    pub invalidated_disclosure_count: u64,
    pub invalidated_cache_entries: u64,
    pub revoked_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceConnectWireRequest {
    provider: String,
    account_ref: String,
    account_label: String,
    granted_scopes: Vec<String>,
    vault_ref: String,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceUpdateWireRequest {
    expected_revision: u64,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    account_label: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string_vec")]
    granted_scopes: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_string_vec")]
    permitted_bot_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_string_vec")]
    permitted_room_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_processing_policy")]
    processing_policy: Option<ServiceProcessingPolicy>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    expires_at: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_bool")]
    renew_binding: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceRevokeWireRequest {
    expected_revision: u64,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct DisclosureDecisionWireRequest {
    decision: String,
    expected_revision: u64,
    expected_content_sha256: String,
    expected_destination_room_id: String,
    expected_audience_scope: String,
    expected_policy_version: u64,
    #[serde(default, deserialize_with = "deserialize_non_null_bool")]
    acknowledge_non_recallable: Option<bool>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoomPrivacyPolicyUpdateWireRequest {
    expected_policy_version: u64,
    memory_capture_mode: String,
    memory_recall_enabled: bool,
    allow_service_invocations: bool,
    allowed_service_providers: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_bool")]
    local_only_processing: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_string")]
    idempotency_key: Option<String>,
}

// ============================================================================
// Per-principal authorized SSE hub, stream and replay
// ============================================================================

/// Encoded SSE frame matching `contracts/events.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedSseFrame {
    pub id: Option<i64>,
    pub event: String,
    pub data: serde_json::Value,
}

impl AuthorizedSseFrame {
    pub fn encode(&self) -> String {
        let data = serde_json::to_string(&self.data).expect("SSE JSON frame is serializable");
        match self.id {
            Some(id) => format!("id: {id}\nevent: {}\ndata: {data}\n\n", self.event),
            None => format!("event: {}\ndata: {data}\n\n", self.event),
        }
    }

    fn reset(room_id: &RoomId, reason: &'static str) -> Self {
        Self {
            id: None,
            event: "reset".to_owned(),
            data: serde_json::json!({
                "required": true,
                "reason": reason,
                "snapshot_url": format!("/api/v1/rooms/{}/snapshot", room_id.as_str()),
            }),
        }
    }

    fn heartbeat(room_id: &RoomId, at: DateTime<Utc>) -> Self {
        Self {
            id: None,
            event: "heartbeat".to_owned(),
            data: serde_json::json!({
                "at": at.to_rfc3339_opts(SecondsFormat::Secs, true),
                "room_id": room_id.as_str(),
            }),
        }
    }
}

const RESET_NONE: u8 = 0;
const RESET_AUTH_CHANGED: u8 = 1;
const RESET_QUEUE_OVERFLOW: u8 = 2;

#[derive(Debug, Clone)]
enum SubscriberMessage {
    Frame(AuthorizedSseFrame),
    /// Advances a non-owner subscriber's store sequence cursor across an
    /// owner-private durable event without emitting any frame or causing a
    /// spurious sequence-gap / authorization-changed reset.
    SkipPrivateSeq(i64),
}

struct AuthorizedSubscriber {
    room_id: String,
    principal_id: String,
    sender: mpsc::Sender<SubscriberMessage>,
    reset_signal: Arc<AtomicU8>,
}

#[derive(Default)]
struct AuthorizedSseHubInner {
    next_id: u64,
    subscribers: HashMap<u64, AuthorizedSubscriber>,
    /// Per `(room_id, principal_id)` watermark sequence at which authorization
    /// changed (service revocation, room policy tightening, member removal).
    /// Combined with durable `service.revoked` sequences in SQLite so offline
    /// room members and restarts preserve revocation boundaries.
    auth_change_watermarks: HashMap<(String, String), i64>,
}

/// Per-principal authorized SSE delivery and replay service.
///
/// Ensures:
/// - Server-side per-principal filtering on both live delivery and `Last-Event-ID`
///   replay (no client-side filtering; non-owners never observe another user's
///   `service.revoked`, `disclosure.requested`, `disclosure.resolved`,
///   `memory.updated` or `deletion.progressed` events).
/// - Non-owner streams skip owner-private events cleanly without entering an
///   inescapable `reset(authorization_changed)` loop on omitted `Last-Event-ID`
///   or normal live delivery, while genuine revocation boundaries (`service.revoked`
///   or room-permission tightening) still emit `reset (reason: authorization_changed)`
///   to live non-owners and stale `Last-Event-ID` replays.
/// - Heartbeats (`contracts/events.yaml#heartbeat`), replay count/byte limits
///   with explicit `reset (reason: replay_expired)` on truncation, durable
///   revocation watermarks across restarts/offline members, and expired
///   temporary-room refusal.
#[derive(Clone)]
pub struct AuthorizedPrivacySseService {
    event_store: EventStore,
    disclosure_store: DisclosureStore,
    inner: Arc<Mutex<AuthorizedSseHubInner>>,
    sse_sink: Option<crate::sse::SseService>,
    heartbeat_interval: Duration,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl AuthorizedPrivacySseService {
    pub fn new(event_store: EventStore, disclosure_store: DisclosureStore) -> Self {
        Self {
            event_store,
            disclosure_store,
            inner: Arc::new(Mutex::new(AuthorizedSseHubInner::default())),
            sse_sink: None,
            heartbeat_interval: SSE_HEARTBEAT_INTERVAL,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
        }
    }

    /// Bridges authorized privacy publications, service revocations and
    /// authorization-change resets into a mounted [`crate::sse::SseService`]
    /// so all room SSE subscribers share one isolated delivery pipeline.
    pub fn with_sse_sink(mut self, sse_sink: crate::sse::SseService) -> Self {
        self.sse_sink = Some(sse_sink);
        self
    }

    /// Overrides heartbeat cadence and UTC clock (for deterministic tests).
    pub fn with_heartbeat_timing(
        mut self,
        heartbeat_interval: Duration,
        clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    ) -> Self {
        assert!(
            !heartbeat_interval.is_zero(),
            "heartbeat interval must be positive"
        );
        self.heartbeat_interval = heartbeat_interval;
        self.clock = clock;
        self
    }

    pub fn heartbeat_interval(&self) -> Duration {
        self.heartbeat_interval
    }

    /// Publishes a committed durable event strictly to authorized live
    /// subscribers of `event.room_id()`. Privacy events with
    /// `payload.owner_principal_id` are delivered ONLY to that owner; non-owner
    /// subscribers advance their internal store sequence cursor without ever
    /// seeing the private payload.
    pub fn publish_authorized(&self, event: &PrivacyDurableEvent) -> usize {
        let Ok(envelope) = event.envelope() else {
            return 0;
        };
        let seq = event.room_sequence();
        let privacy_scope = privacy_event_delivery_scope(event.event_type(), &envelope);
        let frame = AuthorizedSseFrame {
            id: Some(seq),
            event: event.event_type().to_owned(),
            data: envelope,
        };
        let room_id = event.room_id().as_str();
        let mut delivered = 0_usize;
        if let Ok(mut inner) = self.inner.lock() {
            inner.subscribers.retain(|_, sub| {
                if sub.room_id != room_id {
                    return true;
                }
                if let PrivacyEventDeliveryScope::OwnerOnly(ref required_owner) = privacy_scope {
                    if required_owner.as_deref() != Some(sub.principal_id.as_str()) {
                        return match sub.sender.try_send(SubscriberMessage::SkipPrivateSeq(seq)) {
                            Ok(()) => true,
                            Err(mpsc::error::TrySendError::Full(_)) => {
                                sub.reset_signal
                                    .store(RESET_QUEUE_OVERFLOW, Ordering::Release);
                                false
                            }
                            Err(mpsc::error::TrySendError::Closed(_)) => false,
                        };
                    }
                }
                match sub.sender.try_send(SubscriberMessage::Frame(frame.clone())) {
                    Ok(()) => {
                        delivered += 1;
                        true
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        sub.reset_signal
                            .store(RESET_QUEUE_OVERFLOW, Ordering::Release);
                        false
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                }
            });
        }
        if let Some(ref sink) = self.sse_sink {
            delivered = delivered.saturating_add(sink.publish_privacy_event(event));
        }
        delivered
    }

    /// Records a service revocation boundary on `room_id`:
    /// 1. Delivers the authorized `service.revoked` notification to active
    ///    streams belonging strictly to `owner_principal_id` (never to others).
    /// 2. Marks the revocation watermark for `(room_id, owner_principal_id)`
    ///    (backed durably by `durable_events` for restarts and offline members)
    ///    so any replay with a stale `Last-Event-ID` before this boundary emits
    ///    `reset (reason: authorization_changed)` without exposing revoked resources.
    /// 3. Signals `reset (reason: authorization_changed)` to any non-owner live
    ///    subscribers in `room_id` without sending them the owner's private
    ///    `service.revoked` payload.
    pub fn notify_service_revoked(
        &self,
        owner_principal_id: &PrincipalId,
        revoked_event: &PrivacyDurableEvent,
    ) -> usize {
        let mut delivered = 0_usize;
        let seq = revoked_event.room_sequence();
        let effective_seq = seq.max(1);
        let room_key = revoked_event.room_id().as_str().to_owned();
        let maybe_frame_and_scope = revoked_event.envelope().ok().map(|envelope| {
            let scope = privacy_event_delivery_scope(revoked_event.event_type(), &envelope);
            let frame = AuthorizedSseFrame {
                id: Some(seq),
                event: revoked_event.event_type().to_owned(),
                data: envelope,
            };
            (frame, scope)
        });
        if let Ok(mut inner) = self.inner.lock() {
            let owner_key = (room_key.clone(), owner_principal_id.as_str().to_owned());
            let entry = inner.auth_change_watermarks.entry(owner_key).or_insert(0);
            *entry = (*entry).max(effective_seq);

            // Unconditionally record revocation watermark and signal non-owner
            // subscribers in the affected room to reset even if envelope
            // serialization fails; only emit the live frame to the authorized
            // owner when a valid envelope is present.
            let mut other_principals = Vec::new();
            inner.subscribers.retain(|_, sub| {
                if sub.room_id != room_key {
                    return true;
                }
                let is_owner_principal = sub.principal_id == owner_principal_id.as_str();
                if !is_owner_principal {
                    sub.reset_signal
                        .store(RESET_AUTH_CHANGED, Ordering::Release);
                    other_principals.push(sub.principal_id.clone());
                    return false;
                }
                let Some((ref frame, ref privacy_scope)) = maybe_frame_and_scope else {
                    return true;
                };
                let payload_authorizes_owner = match privacy_scope {
                    PrivacyEventDeliveryScope::OwnerOnly(required_owner) => {
                        required_owner.as_deref() == Some(owner_principal_id.as_str())
                    }
                    PrivacyEventDeliveryScope::RoomMembers => true,
                };
                if !payload_authorizes_owner {
                    return true;
                }
                match sub.sender.try_send(SubscriberMessage::Frame(frame.clone())) {
                    Ok(()) => {
                        delivered += 1;
                        true
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        sub.reset_signal
                            .store(RESET_QUEUE_OVERFLOW, Ordering::Release);
                        false
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                }
            });
            for other in other_principals {
                let entry = inner
                    .auth_change_watermarks
                    .entry((room_key.clone(), other))
                    .or_insert(0);
                *entry = (*entry).max(effective_seq);
            }
        }
        if let Some(ref sink) = self.sse_sink {
            delivered = delivered
                .saturating_add(sink.notify_service_revoked(owner_principal_id, revoked_event));
        }
        delivered
    }

    /// Records a revocation boundary on a secondary affected room and resets
    /// non-owner live streams without exposing private revocation details.
    pub fn signal_room_revocation(
        &self,
        room_id: &RoomId,
        owner_principal_id: &PrincipalId,
        watermark_seq: i64,
    ) -> usize {
        let mut reset_count = 0_usize;
        let effective_seq = watermark_seq.max(1);
        if let Ok(mut inner) = self.inner.lock() {
            let room_key = room_id.as_str().to_owned();
            let owner_key = (room_key.clone(), owner_principal_id.as_str().to_owned());
            let entry = inner.auth_change_watermarks.entry(owner_key).or_insert(0);
            *entry = (*entry).max(effective_seq);

            let mut other_principals = Vec::new();
            inner.subscribers.retain(|_, sub| {
                if sub.room_id == room_key && sub.principal_id != owner_principal_id.as_str() {
                    sub.reset_signal
                        .store(RESET_AUTH_CHANGED, Ordering::Release);
                    other_principals.push(sub.principal_id.clone());
                    reset_count += 1;
                    false
                } else {
                    true
                }
            });
            for other in other_principals {
                let entry = inner
                    .auth_change_watermarks
                    .entry((room_key.clone(), other))
                    .or_insert(0);
                *entry = (*entry).max(effective_seq);
            }
        }
        if let Some(ref sink) = self.sse_sink {
            reset_count = reset_count.saturating_add(sink.signal_room_revocation(
                room_id,
                owner_principal_id,
                effective_seq,
            ));
        }
        reset_count
    }

    /// Signals `reset (reason: authorization_changed)` to active streams for
    /// `(room_id, principal_id)` and records the replay watermark so stale
    /// `Last-Event-ID` replays emit `reset (reason: authorization_changed)`.
    pub fn signal_authorization_changed(
        &self,
        room_id: &RoomId,
        principal_id: &PrincipalId,
        watermark_seq: i64,
    ) -> usize {
        let mut reset_count = 0_usize;
        if let Ok(mut inner) = self.inner.lock() {
            let key = (
                room_id.as_str().to_owned(),
                principal_id.as_str().to_owned(),
            );
            let entry = inner.auth_change_watermarks.entry(key).or_insert(0);
            *entry = (*entry).max(watermark_seq.max(1));

            inner.subscribers.retain(|_, sub| {
                if sub.room_id == room_id.as_str() && sub.principal_id == principal_id.as_str() {
                    sub.reset_signal
                        .store(RESET_AUTH_CHANGED, Ordering::Release);
                    reset_count += 1;
                    false
                } else {
                    true
                }
            });
        }
        if let Some(ref sink) = self.sse_sink {
            reset_count = reset_count.saturating_add(sink.signal_authorization_changed_at(
                room_id,
                principal_id,
                watermark_seq,
            ));
        }
        reset_count
    }

    /// Opens an authorized per-principal SSE stream for `(principal_id, room_id)`.
    pub async fn subscribe(
        &self,
        principal_id: &PrincipalId,
        room_id: &RoomId,
        last_event_id: Option<&str>,
        now: &str,
    ) -> Result<AuthorizedSseStream, AuthorizedSseError> {
        match self.disclosure_store.is_room_expired(room_id, now).await {
            Ok(true) => return Err(AuthorizedSseError::Unauthorized),
            Ok(false) => {}
            Err(DisclosureStoreError::NotFound) => return Err(AuthorizedSseError::RoomNotFound),
            Err(_) => return Err(AuthorizedSseError::Unavailable),
        }

        self.event_store
            .authorize_room(principal_id, room_id)
            .await
            .map_err(|err| match err {
                EventStoreError::RoomNotFound => AuthorizedSseError::RoomNotFound,
                EventStoreError::Unauthorized => AuthorizedSseError::Unauthorized,
                _ => AuthorizedSseError::Unavailable,
            })?;

        let cursor = last_event_id.map(parse_last_event_id).transpose()?;
        let cursor_seq = match cursor {
            Some(ReplayCursor::Sequence(s)) => Some(s),
            Some(ReplayCursor::AheadOfStore) => None,
            None => None,
        };

        // Register subscriber and snapshot in-memory auth watermark under one
        // lock BEFORE reading durable watermarks/replay so concurrent
        // `notify_service_revoked` calls cannot slip between check and subscribe.
        let (sub_id, receiver, reset_signal, in_mem_watermark) = {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| AuthorizedSseError::Unavailable)?;
            if inner.subscribers.len() >= SSE_SUBSCRIBER_CAP {
                return Err(AuthorizedSseError::Unavailable);
            }
            let in_mem = inner
                .auth_change_watermarks
                .get(&(
                    room_id.as_str().to_owned(),
                    principal_id.as_str().to_owned(),
                ))
                .copied();
            let (sender, receiver) = mpsc::channel(SSE_SUBSCRIBER_QUEUE_BOUND);
            let reset_signal = Arc::new(AtomicU8::new(RESET_NONE));
            let id = inner.next_id;
            inner.next_id = inner.next_id.wrapping_add(1);
            inner.subscribers.insert(
                id,
                AuthorizedSubscriber {
                    room_id: room_id.as_str().to_owned(),
                    principal_id: principal_id.as_str().to_owned(),
                    sender,
                    reset_signal: Arc::clone(&reset_signal),
                },
            );
            (id, receiver, reset_signal, in_mem)
        };

        let durable_watermark = match self
            .disclosure_store
            .durable_service_revoked_watermark(room_id)
            .await
        {
            Ok(w) => w,
            Err(_) => {
                self.unregister(sub_id);
                return Err(AuthorizedSseError::Unavailable);
            }
        };
        let effective_auth_watermark = match (in_mem_watermark, durable_watermark) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let (Some(seq), Some(watermark)) = (cursor_seq, effective_auth_watermark) {
            if seq < watermark {
                self.unregister(sub_id);
                return Ok(AuthorizedSseStream::terminal_reset(
                    room_id.clone(),
                    "authorization_changed",
                    self.heartbeat_interval,
                    Arc::clone(&self.clock),
                ));
            }
        }

        let after_seq = match cursor {
            Some(ReplayCursor::Sequence(s)) => s,
            Some(ReplayCursor::AheadOfStore) => i64::MAX,
            None => 0,
        };
        let (first_retained, latest_sequence, replayed_events, truncated) = match self
            .disclosure_store
            .replay_room_events(room_id, after_seq.min(i64::MAX - 1), SSE_REPLAY_EVENT_CAP)
            .await
        {
            Ok(data) => data,
            Err(_) => {
                self.unregister(sub_id);
                return Err(AuthorizedSseError::Unavailable);
            }
        };

        if matches!(cursor, Some(ReplayCursor::AheadOfStore))
            || cursor_seq.is_some_and(|s| s > latest_sequence)
        {
            self.unregister(sub_id);
            return Ok(AuthorizedSseStream::terminal_reset(
                room_id.clone(),
                "sequence_gap",
                self.heartbeat_interval,
                Arc::clone(&self.clock),
            ));
        }
        if truncated || (first_retained > 1 && cursor_seq.is_none_or(|s| s < first_retained - 1)) {
            self.unregister(sub_id);
            return Ok(AuthorizedSseStream::terminal_reset(
                room_id.clone(),
                "replay_expired",
                self.heartbeat_interval,
                Arc::clone(&self.clock),
            ));
        }

        let mut initial_frames = VecDeque::new();
        let mut replay_bytes = 0_usize;
        let mut last_seen_store_seq = cursor_seq.unwrap_or(0);
        let mut expected_store_seq = last_seen_store_seq.saturating_add(1);

        for event in replayed_events {
            let seq = event.room_sequence();
            if seq != expected_store_seq {
                self.unregister(sub_id);
                return Ok(AuthorizedSseStream::terminal_reset(
                    room_id.clone(),
                    "sequence_gap",
                    self.heartbeat_interval,
                    Arc::clone(&self.clock),
                ));
            }
            let Ok(envelope) = event.envelope() else {
                self.unregister(sub_id);
                return Ok(AuthorizedSseStream::terminal_reset(
                    room_id.clone(),
                    "sequence_gap",
                    self.heartbeat_interval,
                    Arc::clone(&self.clock),
                ));
            };
            // Strict server-side per-principal authorization filter (fail-closed):
            // non-owners (and privacy events missing owner_principal_id) NEVER
            // receive another principal's private events, while remaining
            // subscribed without spurious reset loops.
            if let PrivacyEventDeliveryScope::OwnerOnly(required_owner) =
                privacy_event_delivery_scope(event.event_type(), &envelope)
            {
                if required_owner.as_deref() != Some(principal_id.as_str()) {
                    last_seen_store_seq = seq;
                    expected_store_seq = seq.saturating_add(1);
                    continue;
                }
            }
            let frame = AuthorizedSseFrame {
                id: Some(seq),
                event: event.event_type().to_owned(),
                data: envelope,
            };
            replay_bytes = replay_bytes.saturating_add(frame.encode().len());
            if replay_bytes > SSE_REPLAY_BYTE_CAP {
                self.unregister(sub_id);
                return Ok(AuthorizedSseStream::terminal_reset(
                    room_id.clone(),
                    "replay_expired",
                    self.heartbeat_interval,
                    Arc::clone(&self.clock),
                ));
            }
            last_seen_store_seq = seq;
            expected_store_seq = seq.saturating_add(1);
            initial_frames.push_back(frame);
        }

        Ok(AuthorizedSseStream {
            room_id: room_id.clone(),
            initial: initial_frames,
            close_after_initial: false,
            closed: false,
            last_seen_store_seq,
            receiver: Some(receiver),
            reset_signal,
            sub_id: Some(sub_id),
            hub: Some(Arc::clone(&self.inner)),
            heartbeat_interval: self.heartbeat_interval,
            next_heartbeat: Instant::now() + self.heartbeat_interval,
            clock: Arc::clone(&self.clock),
        })
    }

    fn unregister(&self, sub_id: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.subscribers.remove(&sub_id);
        }
    }
}

/// Errors opening an authorized SSE stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizedSseError {
    InvalidLastEventId,
    Unauthorized,
    RoomNotFound,
    Unavailable,
}

/// Live + replay per-principal authorized SSE stream with contract heartbeats.
pub struct AuthorizedSseStream {
    room_id: RoomId,
    initial: VecDeque<AuthorizedSseFrame>,
    close_after_initial: bool,
    closed: bool,
    last_seen_store_seq: i64,
    receiver: Option<mpsc::Receiver<SubscriberMessage>>,
    reset_signal: Arc<AtomicU8>,
    sub_id: Option<u64>,
    hub: Option<Arc<Mutex<AuthorizedSseHubInner>>>,
    heartbeat_interval: Duration,
    next_heartbeat: Instant,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl AuthorizedSseStream {
    fn terminal_reset(
        room_id: RoomId,
        reason: &'static str,
        heartbeat_interval: Duration,
        clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    ) -> Self {
        Self {
            initial: VecDeque::from([AuthorizedSseFrame::reset(&room_id, reason)]),
            room_id,
            close_after_initial: true,
            closed: false,
            last_seen_store_seq: 0,
            receiver: None,
            reset_signal: Arc::new(AtomicU8::new(RESET_NONE)),
            sub_id: None,
            hub: None,
            heartbeat_interval,
            next_heartbeat: Instant::now() + heartbeat_interval,
            clock,
        }
    }

    /// Returns the next authorized SSE frame (replay, live, heartbeat, or reset),
    /// or `None` once closed.
    pub async fn next_frame(&mut self) -> Option<AuthorizedSseFrame> {
        loop {
            if self.closed {
                return None;
            }
            if let Some(frame) = self.initial.pop_front() {
                if self.close_after_initial && self.initial.is_empty() {
                    self.close();
                }
                return Some(frame);
            }
            if let Some(reason) = self.take_reset_reason() {
                self.close();
                return Some(AuthorizedSseFrame::reset(&self.room_id, reason));
            }
            if Instant::now() >= self.next_heartbeat {
                self.next_heartbeat = Instant::now() + self.heartbeat_interval;
                return Some(AuthorizedSseFrame::heartbeat(&self.room_id, (self.clock)()));
            }
            let Some(rx) = self.receiver.as_mut() else {
                self.close();
                return None;
            };
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(self.next_heartbeat) => {
                    self.next_heartbeat = Instant::now() + self.heartbeat_interval;
                    return Some(AuthorizedSseFrame::heartbeat(&self.room_id, (self.clock)()));
                }
                maybe_msg = rx.recv() => {
                    match maybe_msg {
                        Some(SubscriberMessage::SkipPrivateSeq(seq)) => {
                            if seq > self.last_seen_store_seq {
                                self.last_seen_store_seq = seq;
                            }
                            continue;
                        }
                        Some(SubscriberMessage::Frame(frame)) => {
                            if let Some(seq) = frame.id {
                                if seq <= self.last_seen_store_seq {
                                    continue;
                                }
                                if self.last_seen_store_seq > 0
                                    && seq != self.last_seen_store_seq.saturating_add(1)
                                {
                                    self.close();
                                    return Some(AuthorizedSseFrame::reset(
                                        &self.room_id,
                                        "sequence_gap",
                                    ));
                                }
                                self.last_seen_store_seq = seq;
                            }
                            return Some(frame);
                        }
                        None => {
                            if let Some(reason) = self.take_reset_reason() {
                                self.close();
                                return Some(AuthorizedSseFrame::reset(&self.room_id, reason));
                            }
                            self.close();
                            return None;
                        }
                    }
                }
            }
        }
    }

    fn take_reset_reason(&self) -> Option<&'static str> {
        match self.reset_signal.swap(RESET_NONE, Ordering::AcqRel) {
            RESET_AUTH_CHANGED => Some("authorization_changed"),
            RESET_QUEUE_OVERFLOW => Some("queue_overflow"),
            _ => None,
        }
    }

    fn close(&mut self) {
        self.closed = true;
        self.receiver = None;
        if let (Some(sub_id), Some(hub)) = (self.sub_id.take(), self.hub.take()) {
            if let Ok(mut inner) = hub.lock() {
                inner.subscribers.remove(&sub_id);
            }
        }
    }
}

impl Drop for AuthorizedSseStream {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PrivacyEventDeliveryScope {
    RoomMembers,
    OwnerOnly(Option<String>),
}

fn privacy_event_delivery_scope(
    event_type: &str,
    envelope: &serde_json::Value,
) -> PrivacyEventDeliveryScope {
    if !PRIVACY_DURABLE_EVENT_TYPES.contains(&event_type) && event_type != "portfolio.imported" {
        return PrivacyEventDeliveryScope::RoomMembers;
    }
    let owner = envelope
        .get("payload")
        .and_then(|p| p.get("owner_principal_id"))
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    PrivacyEventDeliveryScope::OwnerOnly(owner)
}

fn parse_last_event_id(raw: &str) -> Result<ReplayCursor, AuthorizedSseError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AuthorizedSseError::InvalidLastEventId);
    }
    match raw.parse::<i64>() {
        Ok(seq) => Ok(ReplayCursor::Sequence(seq)),
        Err(_) => Ok(ReplayCursor::AheadOfStore),
    }
}

// ============================================================================
// Shared route state & RoomPromotionPrivacyHook implementation
// ============================================================================

#[derive(Clone)]
struct CachedIdempotencyEntry {
    fingerprint: [u8; 32],
    status: StatusCode,
    body_json: serde_json::Value,
}

type ServiceOpKey = (String, String);
type PrincipalServiceInFlightLocks = HashMap<ServiceOpKey, Arc<tokio::sync::Mutex<()>>>;

#[derive(Default)]
struct PrincipalServiceIdempotencyBucket {
    order: VecDeque<ServiceOpKey>,
    entries: HashMap<ServiceOpKey, CachedIdempotencyEntry>,
}

struct BoundedIdempotencyMap {
    per_principal_cap: usize,
    max_tracked_principals: usize,
    principal_order: VecDeque<String>,
    principals: HashMap<String, PrincipalServiceIdempotencyBucket>,
    in_flight_locks: HashMap<String, PrincipalServiceInFlightLocks>,
}

impl Default for BoundedIdempotencyMap {
    fn default() -> Self {
        Self::with_per_principal_cap(MAX_SERVICE_IDEMPOTENCY_ENTRIES)
    }
}

impl BoundedIdempotencyMap {
    fn with_per_principal_cap(cap: usize) -> Self {
        Self {
            per_principal_cap: cap.max(1),
            max_tracked_principals: MAX_TRACKED_PRINCIPALS,
            principal_order: VecDeque::new(),
            principals: HashMap::new(),
            in_flight_locks: HashMap::new(),
        }
    }

    fn principal_has_active_locks(&self, principal_id: &str) -> bool {
        self.in_flight_locks
            .get(principal_id)
            .is_some_and(|locks| locks.values().any(|lock| Arc::strong_count(lock) > 1))
    }

    fn touch_principal(&mut self, principal_id: &str) {
        if let Some(pos) = self.principal_order.iter().position(|p| p == principal_id) {
            self.principal_order.remove(pos);
        }
        self.principal_order.push_back(principal_id.to_owned());
    }

    fn evict_one_principal_if_full(&mut self, incoming_principal: &str) {
        if self.principals.contains_key(incoming_principal) {
            return;
        }
        while self.principals.len() >= self.max_tracked_principals {
            let victim_pos = self
                .principal_order
                .iter()
                .position(|p| {
                    !self.principal_has_active_locks(p)
                        && self.principals.get(p).is_none_or(|b| b.entries.is_empty())
                })
                .or_else(|| {
                    self.principal_order
                        .iter()
                        .position(|p| !self.principal_has_active_locks(p))
                })
                .or_else(|| (!self.principal_order.is_empty()).then_some(0));
            let Some(pos) = victim_pos else {
                break;
            };
            if let Some(victim) = self.principal_order.remove(pos) {
                self.principals.remove(&victim);
                if !self.principal_has_active_locks(&victim) {
                    self.in_flight_locks.remove(&victim);
                }
            }
        }
    }

    fn get(&self, key: &(String, String, String)) -> Option<&CachedIdempotencyEntry> {
        let bucket = self.principals.get(&key.0)?;
        bucket.entries.get(&(key.1.clone(), key.2.clone()))
    }

    fn key_lock(&mut self, key: (String, String, String)) -> Arc<tokio::sync::Mutex<()>> {
        if self.in_flight_locks.len() >= self.max_tracked_principals
            && !self.in_flight_locks.contains_key(&key.0)
        {
            self.in_flight_locks.retain(|_, locks| {
                locks.retain(|_, lock| Arc::strong_count(lock) > 1);
                !locks.is_empty()
            });
        }
        let principal_locks = self.in_flight_locks.entry(key.0).or_default();
        let op_key = (key.1, key.2);
        if principal_locks.len() >= self.per_principal_cap && !principal_locks.contains_key(&op_key)
        {
            principal_locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        Arc::clone(
            principal_locks
                .entry(op_key)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn prune_idle_lock(&mut self, principal_id: &str, op_key: &ServiceOpKey) {
        let remove_principal = if let Some(locks) = self.in_flight_locks.get_mut(principal_id) {
            let remove_op = locks
                .get(op_key)
                .is_some_and(|lock| Arc::strong_count(lock) == 1);
            if remove_op {
                locks.remove(op_key);
            }
            locks.is_empty()
        } else {
            false
        };
        if remove_principal {
            self.in_flight_locks.remove(principal_id);
        }
    }

    fn insert(&mut self, key: (String, String, String), entry: CachedIdempotencyEntry) {
        self.evict_one_principal_if_full(&key.0);
        self.touch_principal(&key.0);
        let bucket = self.principals.entry(key.0).or_default();
        let op_key = (key.1, key.2);
        if !bucket.entries.contains_key(&op_key) {
            while bucket.entries.len() >= self.per_principal_cap {
                let Some(oldest) = bucket.order.pop_front() else {
                    break;
                };
                bucket.entries.remove(&oldest);
            }
            bucket.order.push_back(op_key.clone());
        }
        bucket.entries.insert(op_key, entry);
    }
}

struct ServiceIdempotencyLockGuard {
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
    cache: ServiceIdempotencyCache,
    principal_id: String,
    op_key: ServiceOpKey,
}

impl Drop for ServiceIdempotencyLockGuard {
    fn drop(&mut self) {
        self.guard.take();
        if let Ok(mut map) = self.cache.lock() {
            map.prune_idle_lock(&self.principal_id, &self.op_key);
        }
    }
}

/// Acquires a per-key async lock for service mutation idempotency so concurrent
/// retries sharing `(principal_id, operation, idempotency_key)` serialize
/// cleanly instead of racing past the check-then-act boundary.
async fn acquire_service_idempotency_lock(
    cache: &ServiceIdempotencyCache,
    principal_id: &str,
    operation: &str,
    key: &str,
) -> Option<ServiceIdempotencyLockGuard> {
    let lock = {
        let mut guard = cache.lock().ok()?;
        guard.key_lock((
            principal_id.to_owned(),
            operation.to_owned(),
            key.to_owned(),
        ))
    };
    let owned = lock.lock_owned().await;
    Some(ServiceIdempotencyLockGuard {
        guard: Some(owned),
        cache: Arc::clone(cache),
        principal_id: principal_id.to_owned(),
        op_key: (operation.to_owned(), key.to_owned()),
    })
}

type ServiceIdempotencyCache = Arc<Mutex<BoundedIdempotencyMap>>;

struct AuthorizedSseDisclosureEventSink {
    sse: AuthorizedPrivacySseService,
}

impl DisclosureEventSink for AuthorizedSseDisclosureEventSink {
    fn publish_privacy_event(&self, event: &PrivacyDurableEvent) {
        self.sse.publish_authorized(event);
    }
}

/// Shared state for `/api/v1/me/services*`, `/api/v1/me/disclosures*`,
/// `/api/v1/rooms/{room_id}/privacy-policy` and authorized privacy SSE routes.
#[derive(Clone)]
pub struct ServicesDisclosureState {
    auth: AuthState,
    service_store: ServiceBindingStore,
    disclosure_store: DisclosureStore,
    revocation_bus: Arc<RevocationBus>,
    sse: AuthorizedPrivacySseService,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    service_idempotency: ServiceIdempotencyCache,
    auto_resumer: ApprovalAutoResumer,
}

impl ServicesDisclosureState {
    pub fn new(
        auth: AuthState,
        service_store: ServiceBindingStore,
        disclosure_store: DisclosureStore,
        revocation_bus: Arc<RevocationBus>,
    ) -> Self {
        let pool = disclosure_store.pool().clone();
        let event_store = EventStore::new(pool.clone());
        let sse = AuthorizedPrivacySseService::new(event_store.clone(), disclosure_store.clone());
        let clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> =
            Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now()));
        let auto_resumer = ApprovalAutoResumer::new(ApprovalStore::new(pool), event_store)
            .with_clock(Arc::clone(&clock))
            .with_disclosure_event_sink(Arc::new(AuthorizedSseDisclosureEventSink {
                sse: sse.clone(),
            }));
        Self {
            auth,
            service_store,
            disclosure_store,
            revocation_bus,
            sse,
            clock,
            service_idempotency: Arc::new(Mutex::new(BoundedIdempotencyMap::default())),
            auto_resumer,
        }
    }

    /// Overrides the wall clock for deterministic expiry and revocation tests
    /// without resetting any configured SSE heartbeat interval.
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        let clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync> = Arc::new(clock);
        let interval = self.sse.heartbeat_interval();
        self.sse = self.sse.with_heartbeat_timing(interval, Arc::clone(&clock));
        self.auto_resumer = self
            .auto_resumer
            .with_clock(Arc::clone(&clock))
            .with_disclosure_event_sink(Arc::new(AuthorizedSseDisclosureEventSink {
                sse: self.sse.clone(),
            }));
        self.clock = clock;
        self
    }

    /// Overrides the bounded inline wait duration for disclosure auto-resume
    /// (defaults to `1500ms` per `D001`).
    pub fn with_inline_resume_wait(mut self, wait: Duration) -> Self {
        self.auto_resumer = self.auto_resumer.with_inline_wait(wait);
        self
    }

    /// Installs an optional disclosure continuation hook invoked on `approve_once`.
    pub fn with_disclosure_continuation_hook(
        mut self,
        hook: Arc<dyn DisclosureContinuationHook>,
    ) -> Self {
        self.auto_resumer = self.auto_resumer.with_disclosure_hook(hook);
        self
    }

    /// Overrides the SSE heartbeat cadence (for deterministic heartbeat tests).
    pub fn with_sse_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.sse = self
            .sse
            .with_heartbeat_timing(interval, Arc::clone(&self.clock));
        self.auto_resumer = self.auto_resumer.with_disclosure_event_sink(Arc::new(
            AuthorizedSseDisclosureEventSink {
                sse: self.sse.clone(),
            },
        ));
        self
    }

    /// Reuses an existing [`AuthorizedPrivacySseService`] hub across multiple routers.
    pub fn with_sse(mut self, sse: AuthorizedPrivacySseService) -> Self {
        self.auto_resumer = self.auto_resumer.with_disclosure_event_sink(Arc::new(
            AuthorizedSseDisclosureEventSink { sse: sse.clone() },
        ));
        self.sse = sse;
        self
    }

    /// Bridges this state's [`AuthorizedPrivacySseService`] into a mounted
    /// [`crate::sse::SseService`] so all privacy events and revocation resets
    /// reach live room SSE subscribers.
    pub fn with_sse_sink(mut self, sse_sink: crate::sse::SseService) -> Self {
        self.sse = self.sse.with_sse_sink(sse_sink);
        self.auto_resumer = self.auto_resumer.with_disclosure_event_sink(Arc::new(
            AuthorizedSseDisclosureEventSink {
                sse: self.sse.clone(),
            },
        ));
        self
    }

    /// Clones this shared state with a different principal [`AuthState`] while
    /// preserving the shared SSE hub, revocation bus, and per-principal
    /// idempotency cache.
    pub fn with_auth(&self, auth: AuthState) -> Self {
        let mut cloned = self.clone();
        cloned.auth = auth;
        cloned
    }

    /// Overrides the per-principal service idempotency cache bound (minimum 1).
    pub fn with_idempotency_cap_per_principal(mut self, cap: usize) -> Self {
        self.service_idempotency = Arc::new(Mutex::new(
            BoundedIdempotencyMap::with_per_principal_cap(cap),
        ));
        self
    }

    /// Returns the number of tracked principals in the service idempotency cache.
    pub fn idempotency_tracked_principals_len(&self) -> usize {
        self.service_idempotency
            .lock()
            .map(|guard| guard.principals.len())
            .unwrap_or(0)
    }

    /// Returns the number of non-empty principal lock buckets in the service idempotency cache.
    pub fn idempotency_in_flight_lock_buckets_len(&self) -> usize {
        self.service_idempotency
            .lock()
            .map(|guard| guard.in_flight_locks.len())
            .unwrap_or(0)
    }

    pub fn service_store(&self) -> &ServiceBindingStore {
        &self.service_store
    }

    pub fn disclosure_store(&self) -> &DisclosureStore {
        &self.disclosure_store
    }

    pub fn revocation_bus(&self) -> &Arc<RevocationBus> {
        &self.revocation_bus
    }

    pub fn sse(&self) -> &AuthorizedPrivacySseService {
        &self.sse
    }

    /// Returns a [`RoomPromotionPrivacyHook`] backed by this state's
    /// [`DisclosureStore`], [`RevocationBus`] and [`AuthorizedPrivacySseService`]
    /// for wiring into [`crate::rooms_lifecycle::RoomsLifecycleState::with_promotion_privacy_hook`].
    pub fn promotion_privacy_hook(&self) -> Arc<dyn RoomPromotionPrivacyHook> {
        Arc::new(DisclosurePromotionPrivacyHook {
            disclosure_store: self.disclosure_store.clone(),
            revocation_bus: Arc::clone(&self.revocation_bus),
            sse: self.sse.clone(),
        })
    }

    fn now_utc(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    fn now_utc_string(&self) -> String {
        self.now_utc().to_rfc3339_opts(SecondsFormat::Secs, true)
    }

    fn now_epoch_ms(&self) -> u64 {
        u64::try_from(self.now_utc().timestamp_millis().max(0)).unwrap_or(0)
    }
}

struct DisclosurePromotionPrivacyHook {
    disclosure_store: DisclosureStore,
    revocation_bus: Arc<RevocationBus>,
    sse: AuthorizedPrivacySseService,
}

impl RoomPromotionPrivacyHook for DisclosurePromotionPrivacyHook {
    fn promote_room<'a>(
        &'a self,
        ctx: &'a RoomPromotionHookContext,
        room_store: &'a RoomLifecycleStore,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<RoomDetailRecord, Response>> + Send + 'a>,
    > {
        Box::pin(async move {
            if ctx.actor_is_bot {
                return Err(
                    ProblemDetails::forbidden(ForbiddenCode::Forbidden, &ctx.instance)
                        .into_response(),
                );
            }

            let mut errors = Vec::new();
            if ctx.retained_content_ids.is_none() {
                errors.push(ProblemFieldError::sanitized(
                    "retained_content_ids",
                    "confirmation_required",
                    "Explicit retained_content_ids confirmation is required when promoting a temporary room.",
                ));
            }
            if ctx.audience_scope.is_none() {
                errors.push(ProblemFieldError::sanitized(
                    "audience_scope",
                    "confirmation_required",
                    "Explicit audience_scope confirmation is required when promoting a temporary room.",
                ));
            }
            if ctx.retention_policy.is_none() {
                errors.push(ProblemFieldError::sanitized(
                    "retention_policy",
                    "confirmation_required",
                    "Explicit retention_policy confirmation is required when promoting a temporary room.",
                ));
            }
            if !errors.is_empty() {
                return Err(ProblemDetails::validation(&ctx.instance, errors).into_response());
            }

            let audience_scope = DisclosureAudienceScope::parse(
                ctx.audience_scope.as_deref().expect("validated above"),
            )
            .map_err(|err| disclosure_error_response(&ctx.instance, err, true))?;
            let retention_policy = PromotionRetentionPolicy::parse(
                ctx.retention_policy.as_deref().expect("validated above"),
            )
            .map_err(|err| disclosure_error_response(&ctx.instance, err, true))?;
            let idempotency_key = match ctx.idempotency_key.as_deref() {
                Some(raw) => Some(IdempotencyKey::parse(raw).map_err(|_| {
                    routes::validation(
                        &ctx.instance,
                        "idempotency_key",
                        "invalid_format",
                        "Idempotency key must contain 8 to 128 contract-safe characters.",
                    )
                })?),
                None => None,
            };

            let now_dt = DateTime::parse_from_rfc3339(&ctx.now)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| DateTime::<Utc>::from(std::time::SystemTime::now()));
            let timestamp_ms = u64::try_from(now_dt.timestamp_millis().max(0)).unwrap_or(0);
            let caller = resolve_owner_caller(
                self.disclosure_store.policy(),
                &ctx.actor_principal_id,
                timestamp_ms,
            )
            .map_err(|_| {
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, &ctx.instance).into_response()
            })?;

            // Single atomic BEGIN IMMEDIATE SQLite transaction for room promotion,
            // durable confirmation, unconfirmed message pruning, policy update,
            // and pending-disclosure invalidation.
            let outcome = self
                .disclosure_store
                .promote_temporary_room_atomically(
                    &caller,
                    &ctx.room_id,
                    AtomicPromotionRequest {
                        confirm_promotion: ctx.confirm_promotion,
                        enable_durable_memory: ctx.enable_durable_memory.unwrap_or(false),
                        expected_revision: ctx.expected_revision,
                        retained_content_ids: ctx.retained_content_ids.clone().unwrap_or_default(),
                        retained_memory_scope: ctx.retained_memory_scope.clone(),
                        audience_scope,
                        retention_policy,
                        idempotency_key,
                        now: ctx.now.clone(),
                        timestamp_epoch_ms: timestamp_ms,
                    },
                )
                .await
                .map_err(|err| disclosure_error_response(&ctx.instance, err, true))?;

            if !outcome.replayed {
                sync_revocation_bus_policy_version(
                    &self.revocation_bus,
                    &ctx.actor_principal_id,
                    outcome.owner_policy_version,
                    now_dt,
                    &ctx.instance,
                )?;
                if let Some(room_evt) = outcome.room_updated_event.as_ref() {
                    self.sse.publish_authorized(room_evt);
                }
                for evt in &outcome.invalidated_disclosure_events {
                    self.sse.publish_authorized(evt);
                }
            }

            room_store
                .get_room_detail(&ctx.actor_principal_id, &ctx.room_id, &ctx.now)
                .await
                .map_err(|_| ProblemDetails::unavailable(&ctx.instance).into_response())
        })
    }
}

// ============================================================================
// Routers
// ============================================================================

/// Builds the authenticated, loopback-guarded REST router for
/// `/api/v1/me/services*`, `/api/v1/me/disclosures*`, and
/// `/api/v1/rooms/{room_id}/privacy-policy`.
///
/// Strictly non-overlapping with `crate::sse::router` and
/// `crate::rooms_lifecycle::router_with_state`; safe to merge alongside both.
pub fn router(state: ServicesDisclosureState) -> Router {
    Router::new()
        .route(ME_SERVICES_PATH, get(list_services).post(connect_service))
        .route(ME_SERVICE_ITEM_PATH, get(get_service).patch(update_service))
        .route(ME_SERVICE_REVOKE_PATH, post(revoke_service))
        .route(ME_DISCLOSURES_PATH, get(list_disclosures))
        .route(ME_DISCLOSURE_DECIDE_PATH, post(decide_disclosure))
        .route(
            ROOM_PRIVACY_POLICY_PATH,
            get(get_room_privacy_policy).put(update_room_privacy_policy),
        )
        .layer(middleware::from_fn(enforce_privacy_request_safety))
        .with_state(state)
}

/// Builds the authenticated, loopback-guarded per-principal authorized SSE
/// router for `GET /api/v1/rooms/{room_id}/events`.
///
/// Replaces `crate::sse::router` when privacy-authorized per-principal SSE
/// delivery and replay are enabled; do not merge alongside `crate::sse::router`
/// on the same Axum `Router`.
pub fn authorized_sse_router(state: ServicesDisclosureState) -> Router {
    Router::new()
        .route(ROOM_EVENTS_PATH, get(room_authorized_events))
        .layer(middleware::from_fn(enforce_privacy_request_safety))
        .with_state(state)
}

/// Builds the combined REST + per-principal authorized SSE router (replacing
/// `crate::sse::router`).
pub fn router_with_authorized_sse(state: ServicesDisclosureState) -> Router {
    router(state.clone()).merge(authorized_sse_router(state))
}

/// Composes `routes::router`, `rooms_lifecycle` (wired with the atomic
/// [`RoomPromotionPrivacyHook`]), `services_disclosure_routes::router`, and
/// `authorized_sse_router` without duplicating `/api/v1/rooms/{room_id}/events`.
pub fn compose_privacy_router(
    auth: AuthState,
    rooms_state: RoomsLifecycleState,
    privacy_state: ServicesDisclosureState,
) -> Router {
    let wired_rooms =
        rooms_state.with_promotion_privacy_hook(privacy_state.promotion_privacy_hook());
    routes::router(auth)
        .merge(rooms_router_with_state(wired_rooms))
        .merge(router_with_authorized_sse(privacy_state))
}

async fn enforce_privacy_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_privacy_request_instance(request.uri().path());
    let allowed_origin = request.extensions().get::<AllowedOrigin>();
    if let Err(code) =
        validate_request_host_and_origin(request.headers(), request.method(), allowed_origin)
    {
        let mut response = ProblemDetails::forbidden(code, &instance).into_response();
        apply_no_store_headers(&mut response);
        return response;
    }
    let mut response = next.run(request).await;
    apply_no_store_headers(&mut response);
    response
}

// ============================================================================
// Service Binding handlers (/api/v1/me/services*)
// ============================================================================

async fn list_services(
    State(state): State<ServicesDisclosureState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.service_store.policy(),
        &headers,
        OperationKind::Read,
        state.now_epoch_ms(),
        ME_SERVICES_PATH,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };

    let params = match parse_query_params(
        uri.query(),
        &["provider", "status", "vault_status", "limit", "cursor"],
        ME_SERVICES_PATH,
    ) {
        Ok(params) => params,
        Err(response) => return response,
    };

    let provider_filter = match params.get("provider").map(String::as_str) {
        Some(raw) => match ServiceProviderKind::parse(raw) {
            Ok(p) => Some(p),
            Err(_) => {
                return routes::validation(
                    ME_SERVICES_PATH,
                    "provider",
                    "invalid_enum",
                    "Provider must be portfolio, watchlist or market_data.",
                );
            }
        },
        None => None,
    };
    let status_filter = match params.get("status").map(String::as_str) {
        Some(raw) => match ServiceConnectionStatus::parse(raw) {
            Ok(s) => Some(s),
            Err(_) => {
                return routes::validation(
                    ME_SERVICES_PATH,
                    "status",
                    "invalid_enum",
                    "Status must be connected, expired, revoked or unavailable.",
                );
            }
        },
        None => None,
    };
    let vault_status_filter = match params.get("vault_status").map(String::as_str) {
        Some(raw) => match VaultStatus::parse(raw) {
            Ok(v) => Some(v),
            Err(_) => {
                return routes::validation(
                    ME_SERVICES_PATH,
                    "vault_status",
                    "invalid_enum",
                    "Vault status must be available, unavailable or revoked.",
                );
            }
        },
        None => None,
    };
    let limit = match parse_limit_param(params.get("limit").map(String::as_str), ME_SERVICES_PATH) {
        Ok(limit) => limit,
        Err(response) => return response,
    };
    let offset =
        match parse_cursor_param(params.get("cursor").map(String::as_str), ME_SERVICES_PATH) {
            Ok(offset) => offset,
            Err(response) => return response,
        };

    let now = state.now_utc_string();
    let all = match state
        .service_store
        .list_for_owner(&caller, &now, state.now_epoch_ms())
        .await
    {
        Ok(items) => items,
        Err(err) => return service_error_response(ME_SERVICES_PATH, err),
    };

    let filtered: Vec<ServiceBinding> = all
        .into_iter()
        .filter(|b| {
            provider_filter.is_none_or(|p| b.provider == p)
                && status_filter.is_none_or(|s| b.status == s)
                && vault_status_filter.is_none_or(|v| b.vault_status == v)
        })
        .collect();

    let total = filtered.len() as u64;
    let end = offset.saturating_add(limit).min(filtered.len());
    let page = if offset < filtered.len() {
        filtered[offset..end].to_vec()
    } else {
        Vec::new()
    };
    let next_cursor = if end < filtered.len() {
        Some(format!("off_{end}"))
    } else {
        None
    };

    routes::json_response(
        StatusCode::OK,
        ServiceBindingListResponse {
            principal_id: caller.initiating_user_id().as_str().to_owned(),
            items: page,
            next_cursor,
            total,
        },
    )
}

async fn connect_service(
    State(state): State<ServicesDisclosureState>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.service_store.policy(),
        &headers,
        OperationKind::Write,
        state.now_epoch_ms(),
        ME_SERVICES_PATH,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            ME_SERVICES_PATH,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            ME_SERVICES_PATH,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let req: ServiceConnectWireRequest = match parse_strict_json_body(ME_SERVICES_PATH, body) {
        Ok(req) => req,
        Err(response) => return response,
    };

    if let Some(key) = req.idempotency_key.as_deref() {
        if IdempotencyKey::parse(key).is_err() {
            return routes::validation(
                ME_SERVICES_PATH,
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            );
        }
    }

    let provider = match ServiceProviderKind::parse(&req.provider) {
        Ok(p) => p,
        Err(err) => return service_error_response(ME_SERVICES_PATH, err),
    };

    if caller.bot_attribution().is_some() {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, ME_SERVICES_PATH)
            .into_response();
    }

    let fingerprint = fingerprint_service_connect(&req);
    let _idem_guard = match req.idempotency_key.as_deref() {
        Some(key) => {
            acquire_service_idempotency_lock(
                &state.service_idempotency,
                caller.initiating_user_id().as_str(),
                "service_connect",
                key,
            )
            .await
        }
        None => None,
    };
    if let Some(key) = req.idempotency_key.as_deref() {
        if let Some(cached_resp) = check_service_idempotency(
            &state.service_idempotency,
            caller.initiating_user_id().as_str(),
            "service_connect",
            key,
            &fingerprint,
            ME_SERVICES_PATH,
        ) {
            return cached_resp;
        }
    }

    let now = state.now_utc_string();
    let binding_id = derive_service_binding_id(
        caller.initiating_user_id().as_str(),
        provider,
        &req.account_ref,
        &req.vault_ref,
    );

    let binding = match state
        .service_store
        .connect(
            &caller,
            ConnectServiceBindingRequest {
                binding_id,
                provider,
                account_ref: req.account_ref,
                account_label: req.account_label,
                granted_scopes: req.granted_scopes,
                vault_ref: req.vault_ref,
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: req.expires_at,
                now,
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(binding) => binding,
        Err(err) => return service_error_response(ME_SERVICES_PATH, err),
    };

    // Register binding on RevocationBus so immediate <=1s revocation propagates.
    if let Ok(account_ref) = AccountRef::parse(&binding.account_ref) {
        match state
            .revocation_bus
            .register_service_binding(ServiceBindingRegistration {
                binding_id: binding.binding_id.clone(),
                owner_principal_id: caller.initiating_user_id().clone(),
                account_ref,
                policy_version: binding.policy_version,
            }) {
            Ok(_) | Err(RevocationError::DuplicateIdentifier { .. }) => {}
            Err(_) => return routes::internal_problem(ME_SERVICES_PATH),
        }
    }

    if let Some(key) = req.idempotency_key.as_deref() {
        if let Ok(value) = serde_json::to_value(&binding) {
            store_service_idempotency(
                &state.service_idempotency,
                caller.initiating_user_id().as_str(),
                "service_connect",
                key,
                fingerprint,
                StatusCode::CREATED,
                value,
            );
        }
    }

    routes::json_response(StatusCode::CREATED, binding)
}

async fn get_service(
    State(state): State<ServicesDisclosureState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (binding_id, instance) = match parse_prefixed_path(
        path,
        "binding_id",
        "/api/v1/me/services/",
        None,
        "/api/v1/me/services/_",
    ) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.service_store.policy(),
        &headers,
        OperationKind::Read,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let now = state.now_utc_string();
    match state
        .service_store
        .get(&caller, &binding_id, &now, state.now_epoch_ms())
        .await
    {
        Ok(binding) => routes::json_response(StatusCode::OK, binding),
        Err(err) => service_error_response(&instance, err),
    }
}

async fn update_service(
    State(state): State<ServicesDisclosureState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let (binding_id, instance) = match parse_prefixed_path(
        path,
        "binding_id",
        "/api/v1/me/services/",
        None,
        "/api/v1/me/services/_",
    ) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.service_store.policy(),
        &headers,
        OperationKind::Write,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let req: ServiceUpdateWireRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };

    if req.expected_revision == 0 {
        return routes::validation(
            &instance,
            "expected_revision",
            "out_of_range",
            "Expected revision must be at least 1.",
        );
    }
    if let Some(key) = req.idempotency_key.as_deref() {
        if IdempotencyKey::parse(key).is_err() {
            return routes::validation(
                &instance,
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            );
        }
    }

    if caller.bot_attribution().is_some() {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }

    let fingerprint = fingerprint_service_update(&binding_id, &req);
    let _idem_guard = match req.idempotency_key.as_deref() {
        Some(key) => {
            acquire_service_idempotency_lock(
                &state.service_idempotency,
                caller.initiating_user_id().as_str(),
                "service_update",
                key,
            )
            .await
        }
        None => None,
    };
    if let Some(key) = req.idempotency_key.as_deref() {
        if let Some(cached_resp) = check_service_idempotency(
            &state.service_idempotency,
            caller.initiating_user_id().as_str(),
            "service_update",
            key,
            &fingerprint,
            &instance,
        ) {
            return cached_resp;
        }
    }

    let expected_revision = match Revision::new(req.expected_revision) {
        Ok(rev) => rev,
        Err(_) => {
            return routes::validation(
                &instance,
                "expected_revision",
                "out_of_range",
                "Expected revision is invalid.",
            );
        }
    };

    let permitted_bot_ids = match req.permitted_bot_ids {
        Some(raw_bots) => {
            let mut seen = BTreeSet::new();
            let mut parsed = Vec::with_capacity(raw_bots.len());
            for raw in raw_bots {
                if !is_prefixed_identifier(&raw) || !seen.insert(raw.clone()) {
                    return routes::validation(
                        &instance,
                        "permitted_bot_ids",
                        "invalid_identifier",
                        "Permitted bot identifiers must be unique contract identifiers.",
                    );
                }
                match BotId::parse(raw) {
                    Ok(id) => parsed.push(id),
                    Err(_) => {
                        return routes::validation(
                            &instance,
                            "permitted_bot_ids",
                            "invalid_identifier",
                            "Permitted bot identifier is invalid.",
                        );
                    }
                }
            }
            Some(parsed)
        }
        None => None,
    };

    let permitted_room_ids = match req.permitted_room_ids {
        Some(raw_rooms) => {
            let mut seen = BTreeSet::new();
            let mut parsed = Vec::with_capacity(raw_rooms.len());
            for raw in raw_rooms {
                if !is_prefixed_identifier(&raw) || !seen.insert(raw.clone()) {
                    return routes::validation(
                        &instance,
                        "permitted_room_ids",
                        "invalid_identifier",
                        "Permitted room identifiers must be unique contract identifiers.",
                    );
                }
                match RoomId::parse(raw) {
                    Ok(id) => parsed.push(id),
                    Err(_) => {
                        return routes::validation(
                            &instance,
                            "permitted_room_ids",
                            "invalid_identifier",
                            "Permitted room identifier is invalid.",
                        );
                    }
                }
            }
            Some(parsed)
        }
        None => None,
    };

    let now_dt = state.now_utc();
    let now = state.now_utc_string();
    let prior_rooms: BTreeSet<String> = state
        .service_store
        .get(&caller, &binding_id, &now, state.now_epoch_ms())
        .await
        .ok()
        .map(|b| b.permitted_room_ids.into_iter().collect())
        .unwrap_or_default();

    let updated = match state
        .service_store
        .update(
            &caller,
            &binding_id,
            UpdateServiceBindingRequest {
                expected_revision,
                account_label: req.account_label,
                granted_scopes: req.granted_scopes,
                bot_grants: None,
                permitted_bot_ids,
                permitted_room_ids,
                processing_policy: req.processing_policy,
                expires_at: req.expires_at,
                vault_status: None,
                renew_binding: req.renew_binding.unwrap_or(false),
                now,
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(binding) => binding,
        Err(err) => return service_error_response(&instance, err),
    };

    if let Err(response) = sync_revocation_bus_policy_version(
        &state.revocation_bus,
        caller.initiating_user_id(),
        updated.policy_version,
        now_dt,
        &instance,
    ) {
        return response;
    }

    // Signal authorization_changed on any room removed from permitted_room_ids.
    let next_rooms: BTreeSet<&str> = updated
        .permitted_room_ids
        .iter()
        .map(String::as_str)
        .collect();
    for removed_room in prior_rooms {
        if !next_rooms.contains(removed_room.as_str()) {
            if let Ok(rid) = RoomId::parse(removed_room) {
                let watermark = state
                    .disclosure_store
                    .current_room_event_sequence(&rid)
                    .await
                    .unwrap_or(0)
                    .max(1);
                state.sse.signal_authorization_changed(
                    &rid,
                    caller.initiating_user_id(),
                    watermark,
                );
            }
        }
    }

    if let Some(key) = req.idempotency_key.as_deref() {
        if let Ok(value) = serde_json::to_value(&updated) {
            store_service_idempotency(
                &state.service_idempotency,
                caller.initiating_user_id().as_str(),
                "service_update",
                key,
                fingerprint,
                StatusCode::OK,
                value,
            );
        }
    }

    routes::json_response(StatusCode::OK, updated)
}

async fn revoke_service(
    State(state): State<ServicesDisclosureState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let (binding_id, instance) = match parse_prefixed_path(
        path,
        "binding_id",
        "/api/v1/me/services/",
        Some("revoke"),
        "/api/v1/me/services/_/revoke",
    ) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.service_store.policy(),
        &headers,
        OperationKind::Delete,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let req: ServiceRevokeWireRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };

    if req.expected_revision == 0 {
        return routes::validation(
            &instance,
            "expected_revision",
            "out_of_range",
            "Expected revision must be at least 1.",
        );
    }
    if let Some(key) = req.idempotency_key.as_deref() {
        if IdempotencyKey::parse(key).is_err() {
            return routes::validation(
                &instance,
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            );
        }
    }

    if caller.bot_attribution().is_some() {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }

    let fingerprint = fingerprint_service_revoke(&binding_id, &req);
    let _idem_guard = match req.idempotency_key.as_deref() {
        Some(key) => {
            acquire_service_idempotency_lock(
                &state.service_idempotency,
                caller.initiating_user_id().as_str(),
                "service_revoke",
                key,
            )
            .await
        }
        None => None,
    };
    if let Some(key) = req.idempotency_key.as_deref() {
        if let Some(cached_resp) = check_service_idempotency(
            &state.service_idempotency,
            caller.initiating_user_id().as_str(),
            "service_revoke",
            key,
            &fingerprint,
            &instance,
        ) {
            return cached_resp;
        }
    }

    let expected_revision = match Revision::new(req.expected_revision) {
        Ok(rev) => rev,
        Err(_) => {
            return routes::validation(
                &instance,
                "expected_revision",
                "out_of_range",
                "Expected revision is invalid.",
            );
        }
    };

    let now_dt = state.now_utc();
    let now = state.now_utc_string();

    // Capture previously permitted rooms first (prioritizing explicitly granted
    // rooms before general owner rooms) before revocation clears grants.
    let mut seen_rooms = BTreeSet::new();
    let mut affected_rooms = Vec::new();
    if let Ok(binding) = state
        .service_store
        .get(&caller, &binding_id, &now, state.now_epoch_ms())
        .await
    {
        for room_id in binding.permitted_room_ids {
            if seen_rooms.insert(room_id.clone()) {
                affected_rooms.push(room_id);
            }
        }
    }
    if let Ok(owner_rooms) = state
        .disclosure_store
        .list_owner_room_ids(caller.initiating_user_id(), &now)
        .await
    {
        for room_id in owner_rooms {
            let id_str = room_id.as_str().to_owned();
            if seen_rooms.insert(id_str.clone()) {
                affected_rooms.push(id_str);
            }
        }
    }

    let revoked = match state
        .service_store
        .revoke(
            &caller,
            &binding_id,
            RevokeServiceBindingRequest {
                expected_revision,
                reason: req.reason,
                now: now.clone(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(result) => result,
        Err(err) => return service_error_response(&instance, err),
    };

    // Immediately (<=1s) fire RevocationBus to invalidate grants, pending
    // disclosures and attached AuthPartitionedCache entries synchronously.
    let bus_receipt = state
        .revocation_bus
        .revoke_service_binding(&binding_id, now_dt)
        .ok();
    if let Err(response) = sync_revocation_bus_policy_version(
        &state.revocation_bus,
        caller.initiating_user_id(),
        revoked.policy_version.get(),
        now_dt,
        &instance,
    ) {
        return response;
    }
    let invalidated_cache_entries = bus_receipt
        .as_ref()
        .map(|r| u64::try_from(r.invalidated_cache_entries).unwrap_or(0))
        .unwrap_or(0);
    let bus_invalidated_disclosures = bus_receipt
        .as_ref()
        .map(|r| u64::try_from(r.invalidated_disclosure_ids.len()).unwrap_or(0))
        .unwrap_or(0);
    let effective_revocation_epoch = bus_receipt
        .as_ref()
        .map(|r| r.revocation_epoch.max(revoked.revocation_epoch))
        .unwrap_or(revoked.revocation_epoch)
        .max(1);
    let invalidated_disclosure_count = revoked
        .invalidated_disclosure_count
        .max(bus_invalidated_disclosures);

    // Emit durable metadata-only `service.revoked` events to active, non-expired
    // affected rooms and push per-principal authorized SSE notifications +
    // replay reset boundaries.
    for room_id_str in affected_rooms {
        let Ok(room_id) = RoomId::parse(room_id_str) else {
            continue;
        };
        if !state
            .disclosure_store
            .is_room_active(&room_id, &now)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        if let Ok(event) = state
            .disclosure_store
            .append_service_revoked_event(
                &room_id,
                caller.initiating_user_id(),
                &revoked.binding.binding_id,
                revoked.binding.provider,
                revoked.binding.vault_status,
                revoked.binding.status,
                effective_revocation_epoch,
                revoked.policy_version.get(),
                revoked.binding.revision,
                invalidated_disclosure_count,
                &revoked.revoked_at,
            )
            .await
        {
            state
                .sse
                .notify_service_revoked(caller.initiating_user_id(), &event);
        } else {
            let watermark = state
                .disclosure_store
                .current_room_event_sequence(&room_id)
                .await
                .unwrap_or(0)
                .max(1);
            state
                .sse
                .signal_room_revocation(&room_id, caller.initiating_user_id(), watermark);
        }
    }

    let response_payload = ServiceRevokeResultResponse {
        binding: revoked.binding,
        revocation_epoch: effective_revocation_epoch,
        policy_version: revoked.policy_version.get(),
        invalidated_disclosure_count,
        invalidated_cache_entries,
        revoked_at: revoked.revoked_at,
    };

    if let Some(key) = req.idempotency_key.as_deref() {
        if let Ok(value) = serde_json::to_value(&response_payload) {
            store_service_idempotency(
                &state.service_idempotency,
                caller.initiating_user_id().as_str(),
                "service_revoke",
                key,
                fingerprint,
                StatusCode::OK,
                value,
            );
        }
    }

    routes::json_response(StatusCode::OK, response_payload)
}

// ============================================================================
// Disclosure handlers (/api/v1/me/disclosures*)
// ============================================================================

async fn list_disclosures(
    State(state): State<ServicesDisclosureState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.disclosure_store.policy(),
        &headers,
        OperationKind::Read,
        state.now_epoch_ms(),
        ME_DISCLOSURES_PATH,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };

    let params = match parse_query_params(
        uri.query(),
        &["status", "room_id", "limit", "cursor"],
        ME_DISCLOSURES_PATH,
    ) {
        Ok(params) => params,
        Err(response) => return response,
    };

    let status = match params.get("status").map(String::as_str) {
        Some(raw) => match DisclosureStatus::parse(raw) {
            Ok(st) => Some(st),
            Err(err) => return disclosure_error_response(ME_DISCLOSURES_PATH, err, false),
        },
        None => None,
    };
    let room_id = match params.get("room_id").map(String::as_str) {
        Some(raw) => {
            if !is_prefixed_identifier(raw) {
                return routes::validation(
                    ME_DISCLOSURES_PATH,
                    "room_id",
                    "invalid_identifier",
                    "Room identifier is invalid.",
                );
            }
            match RoomId::parse(raw) {
                Ok(id) => Some(id),
                Err(_) => {
                    return routes::validation(
                        ME_DISCLOSURES_PATH,
                        "room_id",
                        "invalid_identifier",
                        "Room identifier is invalid.",
                    );
                }
            }
        }
        None => None,
    };
    let limit =
        match parse_limit_param(params.get("limit").map(String::as_str), ME_DISCLOSURES_PATH) {
            Ok(limit) => Some(limit),
            Err(response) => return response,
        };
    if let Some(raw_cursor) = params.get("cursor").map(String::as_str) {
        if parse_cursor_param(Some(raw_cursor), ME_DISCLOSURES_PATH).is_err() {
            return routes::validation(
                ME_DISCLOSURES_PATH,
                "cursor",
                "invalid_cursor",
                "Cursor format is invalid.",
            );
        }
    }

    let filter = ListDisclosuresFilter {
        status,
        room_id,
        limit,
        cursor: params.get("cursor").cloned(),
        now: state.now_utc_string(),
        timestamp_epoch_ms: state.now_epoch_ms(),
    };

    match state.disclosure_store.list_proposals(&caller, filter).await {
        Ok(list) => {
            let list: DisclosureList = list;
            routes::json_response(StatusCode::OK, list)
        }
        Err(err) => disclosure_error_response(ME_DISCLOSURES_PATH, err, false),
    }
}

async fn decide_disclosure(
    State(state): State<ServicesDisclosureState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let (disclosure_id, instance) = match parse_prefixed_path(
        path,
        "disclosure_id",
        "/api/v1/me/disclosures/",
        Some("decide"),
        "/api/v1/me/disclosures/_/decide",
    ) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.disclosure_store.policy(),
        &headers,
        OperationKind::Write,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let req: DisclosureDecisionWireRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };

    let decision = match DisclosureDecisionKind::parse(&req.decision) {
        Ok(d) => d,
        Err(err) => return disclosure_error_response(&instance, err, true),
    };
    let expected_revision = match Revision::new(req.expected_revision) {
        Ok(rev) if rev.get() >= 1 => rev,
        _ => {
            return routes::validation(
                &instance,
                "expected_revision",
                "out_of_range",
                "Expected revision must be at least 1.",
            );
        }
    };
    if !is_prefixed_identifier(&req.expected_destination_room_id) {
        return routes::validation(
            &instance,
            "expected_destination_room_id",
            "invalid_identifier",
            "Expected destination room identifier is invalid.",
        );
    }
    let expected_destination_room_id = match RoomId::parse(req.expected_destination_room_id) {
        Ok(id) => id,
        Err(_) => {
            return routes::validation(
                &instance,
                "expected_destination_room_id",
                "invalid_identifier",
                "Expected destination room identifier is invalid.",
            );
        }
    };
    let expected_audience_scope = match DisclosureAudienceScope::parse(&req.expected_audience_scope)
    {
        Ok(scope) => scope,
        Err(err) => return disclosure_error_response(&instance, err, true),
    };
    let idempotency_key = match req.idempotency_key.as_deref() {
        Some(raw) => match IdempotencyKey::parse(raw) {
            Ok(key) => Some(key),
            Err(_) => {
                return routes::validation(
                    &instance,
                    "idempotency_key",
                    "invalid_format",
                    "Idempotency key must contain 8 to 128 contract-safe characters.",
                );
            }
        },
        None => None,
    };

    let outcome = match state
        .disclosure_store
        .decide_proposal(
            &caller,
            &disclosure_id,
            DecideDisclosureRequest {
                decision,
                expected_revision,
                expected_content_sha256: req.expected_content_sha256,
                expected_destination_room_id,
                expected_audience_scope,
                expected_policy_version: req.expected_policy_version,
                acknowledge_non_recallable: req.acknowledge_non_recallable,
                note: req.note,
                idempotency_key,
                now: state.now_utc_string(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(DisclosureStoreError::Conflict {
            code,
            committed_event,
            ..
        }) => {
            if let Some(evt) = committed_event.as_deref() {
                state.sse.publish_authorized(evt);
            }
            return privacy_conflict_response(code, &instance);
        }
        Err(err) => return disclosure_error_response(&instance, err, true),
    };

    // Publish approved room contribution (if any) followed by owner-private
    // metadata-only `disclosure.resolved` in committed room_seq order, and
    // auto-resume any blocked disclosure `BotRun` within the bounded 1500ms wait.
    // On idempotent replay after an inline error, recover cleanly if the run is
    // still awaiting approval (`F-010`).
    let should_trigger_resume = if !outcome.replayed {
        if let Some(msg_event) = outcome.published_message_event.as_ref() {
            state.sse.publish_authorized(msg_event);
        }
        state.sse.publish_authorized(&outcome.event);
        decision == DisclosureDecisionKind::ApproveOnce
            && (outcome.blocked_run_present || state.auto_resumer.has_disclosure_hook())
    } else if decision == DisclosureDecisionKind::ApproveOnce {
        let Ok(dest_room_id) = RoomId::parse(&outcome.result.disclosure.destination_room_id) else {
            return routes::internal_problem(&instance);
        };
        match state
            .disclosure_store
            .is_run_awaiting_approval(&dest_room_id, &outcome.result.disclosure.source_run_id)
            .await
        {
            Ok(awaiting) => awaiting,
            Err(err) => return disclosure_error_response(&instance, err, true),
        }
    } else {
        false
    };

    if should_trigger_resume {
        let Ok(dest_room_id) = RoomId::parse(&outcome.result.disclosure.destination_room_id) else {
            return routes::internal_problem(&instance);
        };
        match state
            .auto_resumer
            .trigger_disclosure_resume(
                &state.disclosure_store,
                &disclosure_id,
                &dest_room_id,
                &outcome.result.disclosure.source_run_id,
                outcome.result.published_contribution_id.as_deref(),
            )
            .await
        {
            Ok(DisclosureResumeDispatch::CompletedInline { .. })
            | Ok(DisclosureResumeDispatch::InProgress { .. }) => {}
            Err(ApprovalResumeError::DisclosureStore(err)) => {
                return disclosure_error_response(&instance, err, true);
            }
            Err(_) => {
                return routes::internal_problem(&instance);
            }
        }
    }

    routes::json_response(StatusCode::OK, outcome.result)
}

// ============================================================================
// Room Privacy Policy handlers (/api/v1/rooms/{room_id}/privacy-policy)
// ============================================================================

async fn get_room_privacy_policy(
    State(state): State<ServicesDisclosureState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (room_id, instance) = match parse_room_id_path(path, "privacy-policy") {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.disclosure_store.policy(),
        &headers,
        OperationKind::Read,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if caller.bot_attribution().is_some() {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    let now = state.now_utc_string();
    match state
        .disclosure_store
        .get_room_privacy_policy(&caller, &room_id, &now, state.now_epoch_ms())
        .await
    {
        Ok(policy) => {
            let policy: RoomPrivacyPolicy = policy;
            routes::json_response(StatusCode::OK, policy)
        }
        Err(err) => disclosure_error_response(&instance, err, false),
    }
}

async fn update_room_privacy_policy(
    State(state): State<ServicesDisclosureState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let (room_id, instance) = match parse_room_id_path(path, "privacy-policy") {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.disclosure_store.policy(),
        &headers,
        OperationKind::Write,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            &instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let req: RoomPrivacyPolicyUpdateWireRequest = match parse_strict_json_body(&instance, body) {
        Ok(req) => req,
        Err(response) => return response,
    };

    let memory_capture_mode = match MemoryCaptureMode::parse(&req.memory_capture_mode) {
        Ok(mode) => mode,
        Err(err) => return disclosure_error_response(&instance, err, true),
    };
    let mut allowed_service_providers = Vec::with_capacity(req.allowed_service_providers.len());
    for raw in &req.allowed_service_providers {
        match ServiceProviderKind::parse(raw) {
            Ok(p) => allowed_service_providers.push(p),
            Err(_) => {
                return routes::validation(
                    &instance,
                    "allowed_service_providers",
                    "invalid_enum",
                    "Allowed service provider must be portfolio, watchlist or market_data.",
                );
            }
        }
    }
    let idempotency_key = match req.idempotency_key.as_deref() {
        Some(raw) => match IdempotencyKey::parse(raw) {
            Ok(key) => Some(key),
            Err(_) => {
                return routes::validation(
                    &instance,
                    "idempotency_key",
                    "invalid_format",
                    "Idempotency key must contain 8 to 128 contract-safe characters.",
                );
            }
        },
        None => None,
    };

    let now_dt = state.now_utc();
    let outcome = match state
        .disclosure_store
        .update_room_privacy_policy(
            &caller,
            &room_id,
            UpdateRoomPrivacyPolicyRequest {
                expected_policy_version: req.expected_policy_version,
                memory_capture_mode,
                memory_recall_enabled: req.memory_recall_enabled,
                allow_service_invocations: req.allow_service_invocations,
                allowed_service_providers,
                local_only_processing: req.local_only_processing,
                idempotency_key,
                now: state.now_utc_string(),
                timestamp_epoch_ms: state.now_epoch_ms(),
            },
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => return disclosure_error_response(&instance, err, true),
    };

    if let Err(response) = sync_revocation_bus_policy_version(
        &state.revocation_bus,
        caller.initiating_user_id(),
        outcome.owner_policy_version,
        now_dt,
        &instance,
    ) {
        return response;
    }
    for event in &outcome.invalidated_disclosure_events {
        state.sse.publish_authorized(event);
    }

    routes::json_response(StatusCode::OK, outcome.policy)
}

// ============================================================================
// Per-principal authorized SSE handler (GET /api/v1/rooms/{room_id}/events)
// ============================================================================

async fn room_authorized_events(
    State(state): State<ServicesDisclosureState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (room_id, instance) = match parse_room_id_path(path, "events") {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let caller = match authenticate_resolved_caller(
        &state.auth,
        state.disclosure_store.policy(),
        &headers,
        OperationKind::Read,
        state.now_epoch_ms(),
        &instance,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if caller.bot_attribution().is_some() {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }
    if uri.query().is_some() {
        return routes::validation(
            &instance,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    let last_event_id_header = HeaderName::from_static("last-event-id");
    let mut cursors = headers.get_all(&last_event_id_header).iter();
    let last_event_id = match cursors.next() {
        Some(value) => match value.to_str() {
            Ok(v) if cursors.next().is_none() => Some(v),
            _ => {
                return routes::validation(
                    &instance,
                    "Last-Event-ID",
                    "invalid_format",
                    "Last-Event-ID must be one decimal value.",
                );
            }
        },
        None => None,
    };

    let stream = match state
        .sse
        .subscribe(
            caller.initiating_user_id(),
            &room_id,
            last_event_id,
            &state.now_utc_string(),
        )
        .await
    {
        Ok(stream) => stream,
        Err(AuthorizedSseError::InvalidLastEventId) => {
            return routes::validation(
                &instance,
                "Last-Event-ID",
                "invalid_format",
                "Last-Event-ID must be one decimal value.",
            );
        }
        Err(AuthorizedSseError::Unauthorized) => {
            return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
        }
        Err(AuthorizedSseError::RoomNotFound) => {
            return ProblemDetails::not_found(NotFoundCode::RoomNotFound, &instance)
                .into_response();
        }
        Err(AuthorizedSseError::Unavailable) => {
            return ProblemDetails::unavailable(&instance).into_response();
        }
    };

    let frames = stream::unfold(stream, |mut stream| async move {
        stream.next_frame().await.map(|frame| {
            let bytes = Bytes::from(frame.encode());
            (Ok::<Bytes, std::convert::Infallible>(bytes), stream)
        })
    });
    let mut response = Response::new(Body::from_stream(frames));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL_NO_STORE),
    );
    response
}

// ============================================================================
// Authentication, error mapping, query & strict JSON helpers
// ============================================================================

#[allow(clippy::result_large_err)]
fn authenticate_resolved_caller(
    auth: &AuthState,
    policy: PolicyService,
    headers: &HeaderMap,
    operation: OperationKind,
    timestamp_epoch_ms: u64,
    instance: &str,
) -> Result<ResolvedCaller, Response> {
    let session = routes::authenticated_session(auth, headers);
    let supplied = extract_client_supplied_principals(headers);
    let caller_identity = session.as_ref().and_then(session_to_caller_identity);
    let resolution = policy.resolve_caller(CallerResolutionInput {
        authenticated_session: caller_identity,
        client_supplied_principal_ids: &supplied,
        surface: ProtectedSurface::Rest,
        operation,
        policy_revision: Revision::new(1).expect("revision 1"),
        timestamp_epoch_ms,
    });
    match resolution {
        Ok((caller, _audit)) => Ok(caller),
        Err(denial) => {
            if session.is_none()
                && denial.reason == terminalq_domain::policy::PolicyDenialReason::Unauthenticated
            {
                Err(routes::unauthorized(instance))
            } else {
                Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response())
            }
        }
    }
}

fn session_to_caller_identity(session: &Session) -> Option<CallerIdentity> {
    let principal_id = PrincipalId::parse(session.principal.principal_id.as_str()).ok()?;
    match session.principal.kind {
        "human" => {
            let principal = Principal::new(
                principal_id,
                PrincipalKind::Human,
                session.principal.display_name.as_str(),
            )
            .ok()?;
            let role = match session.principal.role {
                "owner" => PrincipalRole::Owner,
                "member" => PrincipalRole::Member,
                "reader" => PrincipalRole::Reader,
                _ => return None,
            };
            CallerIdentity::authenticated_human(principal, session.session_id.clone(), role).ok()
        }
        "bot" => {
            let bot_principal = Principal::new(
                principal_id,
                PrincipalKind::Bot,
                session.principal.display_name.as_str(),
            )
            .ok()?;
            let owner_id_str = session.principal.owner_principal_id?;
            let owner_id = PrincipalId::parse(owner_id_str).ok()?;
            let owner_principal =
                Principal::new(owner_id, PrincipalKind::Human, "Workspace Owner").ok()?;
            let role = match session.principal.role {
                "owner" => PrincipalRole::Owner,
                "member" => PrincipalRole::Member,
                "reader" => PrincipalRole::Reader,
                _ => return None,
            };
            let bot_id = BotId::parse(session.principal.principal_id.as_str()).ok()?;
            let room_id = RoomId::parse("room_bot_session").ok()?;
            let run_id = BotRunId::parse("run_bot_session").ok()?;
            let attr = BotActionAttribution::new(
                bot_principal,
                bot_id,
                owner_principal,
                session.session_id.clone(),
                role,
                room_id,
                run_id,
            )
            .ok()?;
            Some(CallerIdentity::Bot(attr))
        }
        _ => None,
    }
}

#[allow(clippy::result_large_err)]
fn sync_revocation_bus_policy_version(
    bus: &RevocationBus,
    owner_principal_id: &PrincipalId,
    target_policy_version: u64,
    now_dt: DateTime<Utc>,
    instance: &str,
) -> Result<(), Response> {
    if target_policy_version <= bus.min_policy_version(owner_principal_id) {
        return Ok(());
    }
    match bus.advance_policy_version(owner_principal_id, target_policy_version, now_dt) {
        Ok(_) => Ok(()),
        Err(RevocationError::PolicyVersionRegression { .. }) => Ok(()),
        Err(_) => Err(routes::internal_problem(instance)),
    }
}

fn resolve_owner_caller(
    policy: PolicyService,
    owner_id: &PrincipalId,
    timestamp_epoch_ms: u64,
) -> Result<ResolvedCaller, ()> {
    let principal = Principal::new(owner_id.clone(), PrincipalKind::Human, "Workspace Owner")
        .map_err(|_| ())?;
    let caller_identity =
        CallerIdentity::authenticated_human(principal, "ses_hook_promotion", PrincipalRole::Owner)
            .map_err(|_| ())?;
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(caller_identity),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).expect("revision 1"),
            timestamp_epoch_ms,
        })
        .map(|(caller, _)| caller)
        .map_err(|_| ())
}

fn service_error_response(instance: &str, error: ServiceBindingError) -> Response {
    match error {
        ServiceBindingError::Validation(err) => ProblemDetails::validation(
            instance,
            vec![ProblemFieldError::sanitized(
                err.field, err.code, err.detail,
            )],
        )
        .into_response(),
        ServiceBindingError::Unauthorized(_) => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        ServiceBindingError::Conflict { code, .. } => privacy_conflict_response(code, instance),
        ServiceBindingError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        ServiceBindingError::Storage(_) => ProblemDetails::unavailable(instance).into_response(),
        ServiceBindingError::CorruptData(_) => routes::internal_problem(instance),
    }
}

fn disclosure_error_response(
    instance: &str,
    error: DisclosureStoreError,
    conflict_on_expired: bool,
) -> Response {
    match error {
        DisclosureStoreError::Validation(err) => ProblemDetails::validation(
            instance,
            vec![ProblemFieldError::sanitized(
                err.field, err.code, err.detail,
            )],
        )
        .into_response(),
        DisclosureStoreError::Unauthorized(_) => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        DisclosureStoreError::Conflict { code, .. } => privacy_conflict_response(code, instance),
        DisclosureStoreError::RoomExpired => {
            if conflict_on_expired {
                privacy_conflict_response(PrivacyConflictCode::PolicyChanged, instance)
            } else {
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
            }
        }
        DisclosureStoreError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        DisclosureStoreError::Storage(_) => ProblemDetails::unavailable(instance).into_response(),
        DisclosureStoreError::CorruptData(_) => routes::internal_problem(instance),
    }
}

#[allow(clippy::result_large_err)]
fn parse_prefixed_path(
    path: Result<Path<String>, PathRejection>,
    field: &'static str,
    prefix: &str,
    suffix: Option<&str>,
    fallback: &str,
) -> Result<(String, String), Response> {
    let raw = match path {
        Ok(Path(val)) => val,
        Err(_) => {
            return Err(routes::validation(
                fallback,
                field,
                "invalid_identifier",
                "Identifier is invalid.",
            ));
        }
    };
    if !is_prefixed_identifier(&raw) {
        return Err(routes::validation(
            fallback,
            field,
            "invalid_identifier",
            "Identifier is invalid.",
        ));
    }
    let instance = match suffix {
        Some(sub) => format!("{prefix}{raw}/{sub}"),
        None => format!("{prefix}{raw}"),
    };
    Ok((raw, instance))
}

#[allow(clippy::result_large_err)]
fn parse_room_id_path(
    path: Result<Path<String>, PathRejection>,
    suffix: &str,
) -> Result<(RoomId, String), Response> {
    let fallback = format!("/api/v1/rooms/_/{suffix}");
    let raw = match path {
        Ok(Path(val)) => val,
        Err(_) => {
            return Err(routes::validation(
                &fallback,
                "room_id",
                "invalid_identifier",
                "Room identifier is invalid.",
            ));
        }
    };
    if !is_prefixed_identifier(&raw) {
        return Err(routes::validation(
            &fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    }
    let Ok(room_id) = RoomId::parse(raw.clone()) else {
        return Err(routes::validation(
            &fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    Ok((room_id, format!("/api/v1/rooms/{raw}/{suffix}")))
}

fn safe_privacy_request_instance(path: &str) -> String {
    if path == ME_SERVICES_PATH {
        return ME_SERVICES_PATH.to_owned();
    }
    if path == ME_DISCLOSURES_PATH {
        return ME_DISCLOSURES_PATH.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/me/services/") {
        let mut parts = rest.split('/');
        let first = parts.next().unwrap_or("");
        let second = parts.next();
        if parts.next().is_none() && is_prefixed_identifier(first) {
            return match second {
                None => format!("/api/v1/me/services/{first}"),
                Some("revoke") => format!("/api/v1/me/services/{first}/revoke"),
                _ => FALLBACK_SERVICES_INSTANCE.to_owned(),
            };
        }
        return FALLBACK_SERVICES_INSTANCE.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/me/disclosures/") {
        let mut parts = rest.split('/');
        let first = parts.next().unwrap_or("");
        let second = parts.next();
        if parts.next().is_none() && is_prefixed_identifier(first) && second == Some("decide") {
            return format!("/api/v1/me/disclosures/{first}/decide");
        }
        return FALLBACK_DISCLOSURES_INSTANCE.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/rooms/") {
        let mut parts = rest.split('/');
        let first = parts.next().unwrap_or("");
        let second = parts.next();
        if parts.next().is_none() && is_prefixed_identifier(first) {
            return match second {
                Some("privacy-policy") => format!("/api/v1/rooms/{first}/privacy-policy"),
                Some("events") => format!("/api/v1/rooms/{first}/events"),
                _ => FALLBACK_PRIVACY_INSTANCE.to_owned(),
            };
        }
        if rest.ends_with("/events") {
            return FALLBACK_EVENTS_INSTANCE.to_owned();
        }
    }
    FALLBACK_PRIVACY_INSTANCE.to_owned()
}

#[allow(clippy::result_large_err)]
fn parse_query_params(
    query: Option<&str>,
    allowed: &[&str],
    instance: &str,
) -> Result<HashMap<String, String>, Response> {
    let mut map = HashMap::new();
    let Some(query) = query else {
        return Ok(map);
    };
    if query.is_empty() {
        return Ok(map);
    }
    for pair in query.split('&') {
        let Some((raw_k, raw_v)) = pair.split_once('=') else {
            return Err(routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameters must be key=value pairs.",
            ));
        };
        if !allowed.contains(&raw_k) {
            return Err(routes::validation(
                instance,
                "$query",
                "unknown_parameter",
                "Unknown query parameter is not allowed.",
            ));
        }
        if map.contains_key(raw_k) {
            return Err(routes::validation(
                instance,
                "$query",
                "duplicate_parameter",
                "Duplicate query parameters are not allowed.",
            ));
        }
        let decoded_v = percent_decode_simple(raw_v).ok_or_else(|| {
            routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameter value encoding is invalid.",
            )
        })?;
        map.insert(raw_k.to_owned(), decoded_v);
    }
    Ok(map)
}

fn percent_decode_simple(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = from_hex_digit(bytes[i + 1])?;
            let lo = from_hex_digit(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[allow(clippy::result_large_err)]
fn parse_limit_param(raw: Option<&str>, instance: &str) -> Result<usize, Response> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_LIST_LIMIT);
    };
    let parsed = raw.parse::<usize>().map_err(|_| {
        routes::validation(
            instance,
            "limit",
            "out_of_range",
            "Limit must be an integer between 1 and 100.",
        )
    })?;
    if !(1..=MAX_LIST_LIMIT).contains(&parsed) {
        return Err(routes::validation(
            instance,
            "limit",
            "out_of_range",
            "Limit must be an integer between 1 and 100.",
        ));
    }
    Ok(parsed)
}

#[allow(clippy::result_large_err)]
fn parse_cursor_param(raw: Option<&str>, instance: &str) -> Result<usize, Response> {
    let Some(raw) = raw else {
        return Ok(0);
    };
    if raw.is_empty()
        || raw.len() > MAX_IDENTIFIER_LEN
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'=' | b'-'))
    {
        return Err(routes::validation(
            instance,
            "cursor",
            "invalid_cursor",
            "Cursor format is invalid.",
        ));
    }
    let Some(rest) = raw.strip_prefix("off_") else {
        return Err(routes::validation(
            instance,
            "cursor",
            "invalid_cursor",
            "Cursor format is invalid.",
        ));
    };
    rest.parse::<usize>().map_err(|_| {
        routes::validation(
            instance,
            "cursor",
            "invalid_cursor",
            "Cursor format is invalid.",
        )
    })
}

fn is_prefixed_identifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    let Some(underscore) = value.find('_') else {
        return false;
    };
    let valid_len = (3..=MAX_IDENTIFIER_LEN).contains(&bytes.len());
    let valid_prefix = underscore >= 1
        && bytes[0].is_ascii_lowercase()
        && bytes[1..underscore]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let suffix = &bytes[underscore + 1..];
    let valid_suffix = !suffix.is_empty()
        && (suffix[0].is_ascii_lowercase() || suffix[0].is_ascii_digit())
        && suffix.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    valid_len && valid_prefix && valid_suffix
}

fn derive_service_binding_id(
    owner_principal_id: &str,
    provider: ServiceProviderKind,
    account_ref: &str,
    vault_ref: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:service_binding:v1\0");
    hasher.update(owner_principal_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(provider.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(account_ref.as_bytes());
    hasher.update(b"\0");
    hasher.update(vault_ref.as_bytes());
    let digest = hasher.finalize();
    format!("bnd_{}", encode_hex(&digest[..12]))
}

fn hash_len_prefixed_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    hasher.update(len.to_be_bytes());
    hasher.update(bytes);
}

fn hash_opt_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        None => hasher.update([0u8]),
        Some(s) => {
            hasher.update([1u8]);
            hash_len_prefixed_bytes(hasher, s.as_bytes());
        }
    }
}

fn hash_opt_nullable_str(hasher: &mut Sha256, value: Option<&Option<String>>) {
    match value {
        None => hasher.update([0u8]),
        Some(None) => hasher.update([1u8]),
        Some(Some(s)) => {
            hasher.update([2u8]);
            hash_len_prefixed_bytes(hasher, s.as_bytes());
        }
    }
}

fn hash_opt_str_vec(hasher: &mut Sha256, value: Option<&[String]>) {
    match value {
        None => hasher.update([0u8]),
        Some(items) => {
            hasher.update([1u8]);
            let count = u64::try_from(items.len()).unwrap_or(u64::MAX);
            hasher.update(count.to_be_bytes());
            for item in items {
                hash_len_prefixed_bytes(hasher, item.as_bytes());
            }
        }
    }
}

fn fingerprint_service_connect(req: &ServiceConnectWireRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:svc_connect:v2\0");
    hash_len_prefixed_bytes(&mut hasher, req.provider.as_bytes());
    hash_len_prefixed_bytes(&mut hasher, req.account_ref.as_bytes());
    hash_len_prefixed_bytes(&mut hasher, req.account_label.as_bytes());
    hash_opt_str_vec(&mut hasher, Some(&req.granted_scopes));
    hash_len_prefixed_bytes(&mut hasher, req.vault_ref.as_bytes());
    hash_opt_str(&mut hasher, req.expires_at.as_deref());
    hasher.finalize().into()
}

fn fingerprint_service_update(binding_id: &str, req: &ServiceUpdateWireRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:svc_update:v2\0");
    hash_len_prefixed_bytes(&mut hasher, binding_id.as_bytes());
    hasher.update(req.expected_revision.to_be_bytes());
    hash_opt_str(&mut hasher, req.account_label.as_deref());
    hash_opt_str_vec(&mut hasher, req.granted_scopes.as_deref());
    hash_opt_str_vec(&mut hasher, req.permitted_bot_ids.as_deref());
    hash_opt_str_vec(&mut hasher, req.permitted_room_ids.as_deref());
    match req.processing_policy.as_ref() {
        None => hasher.update([0u8]),
        Some(policy) => {
            hasher.update([1u8]);
            let encoded = serde_json::to_vec(policy).unwrap_or_default();
            hash_len_prefixed_bytes(&mut hasher, &encoded);
        }
    }
    hash_opt_nullable_str(&mut hasher, req.expires_at.as_ref());
    match req.renew_binding {
        None => hasher.update([0u8]),
        Some(false) => hasher.update([1u8]),
        Some(true) => hasher.update([2u8]),
    }
    hasher.finalize().into()
}

fn fingerprint_service_revoke(binding_id: &str, req: &ServiceRevokeWireRequest) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:svc_revoke:v2\0");
    hash_len_prefixed_bytes(&mut hasher, binding_id.as_bytes());
    hasher.update(req.expected_revision.to_be_bytes());
    hash_opt_str(&mut hasher, req.reason.as_deref());
    hasher.finalize().into()
}

fn check_service_idempotency(
    cache: &ServiceIdempotencyCache,
    principal_id: &str,
    operation: &str,
    key: &str,
    fingerprint: &[u8; 32],
    instance: &str,
) -> Option<Response> {
    let guard = cache.lock().ok()?;
    let entry = guard.get(&(
        principal_id.to_owned(),
        operation.to_owned(),
        key.to_owned(),
    ))?;
    if entry.fingerprint != *fingerprint {
        return Some(privacy_conflict_response(
            PrivacyConflictCode::ConflictingIdempotencyKey,
            instance,
        ));
    }
    Some(routes::json_response(entry.status, entry.body_json.clone()))
}

fn store_service_idempotency(
    cache: &ServiceIdempotencyCache,
    principal_id: &str,
    operation: &str,
    key: &str,
    fingerprint: [u8; 32],
    status: StatusCode,
    body_json: serde_json::Value,
) {
    if let Ok(mut guard) = cache.lock() {
        guard.insert(
            (
                principal_id.to_owned(),
                operation.to_owned(),
                key.to_owned(),
            ),
            CachedIdempotencyEntry {
                fingerprint,
                status,
                body_json,
            },
        );
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

// ============================================================================
// Strict duplicate-key JSON parser & non-null deserializers
// ============================================================================

struct StrictNoDuplicateKeys;

impl<'de> Deserialize<'de> for StrictNoDuplicateKeys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct StrictVisitor;

        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = StrictNoDuplicateKeys;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a valid JSON value without duplicate object keys")
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                while seq.next_element::<StrictNoDuplicateKeys>()?.is_some() {}
                Ok(StrictNoDuplicateKeys)
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut seen = HashSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key) {
                        return Err(serde::de::Error::custom("duplicate_json_key"));
                    }
                    let _: StrictNoDuplicateKeys = map.next_value()?;
                }
                Ok(StrictNoDuplicateKeys)
            }
        }

        deserializer.deserialize_any(StrictVisitor)
    }
}

#[allow(clippy::result_large_err)]
fn parse_strict_json_body<T: DeserializeOwned>(
    instance: &str,
    body: Result<Bytes, BytesRejection>,
) -> Result<T, Response> {
    let bytes = match body {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(routes::validation(
                instance,
                "$body",
                "invalid_json",
                "A valid JSON request body is required.",
            ));
        }
    };
    if bytes.is_empty() || bytes.len() > MAX_JSON_BODY_BYTES {
        return Err(routes::validation(
            instance,
            "$body",
            "invalid_json",
            "Request body must be non-empty JSON within the allowed size limit.",
        ));
    }
    if let Err(error) = serde_json::from_slice::<StrictNoDuplicateKeys>(&bytes) {
        if error.to_string().contains("duplicate_json_key") {
            return Err(routes::validation(
                instance,
                "$body",
                "duplicate_key",
                "Request JSON must not contain duplicate object keys.",
            ));
        }
        return Err(routes::validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        ));
    }
    serde_json::from_slice::<T>(&bytes).map_err(|_| {
        routes::validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        )
    })
}

fn deserialize_non_null_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

fn deserialize_non_null_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    bool::deserialize(deserializer).map(Some)
}

fn deserialize_non_null_string_vec<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<String>::deserialize(deserializer).map(Some)
}

fn deserialize_non_null_processing_policy<'de, D>(
    deserializer: D,
) -> Result<Option<ServiceProcessingPolicy>, D::Error>
where
    D: Deserializer<'de>,
{
    ServiceProcessingPolicy::deserialize(deserializer).map(Some)
}

fn deserialize_optional_nullable_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}
