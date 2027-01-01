//! Authenticated `/api/v1/rooms` lifecycle HTTP endpoints
//! (`terminalq-02-rooms:T204`).
//!
//! Provides cookie-authenticated, loopback-guarded REST routes for creating
//! private persistent or temporary rooms, reading room detail and lists,
//! updating policy with optimistic concurrency (`409 RoomConflictProblem`),
//! renewing or promoting temporary rooms, archiving to read-only, and reading
//! minimal non-content tombstones for expired temporary rooms.

#![forbid(unsafe_code)]

use crate::auth::AuthState;
use crate::errors::{
    CACHE_CONTROL_NO_STORE, ForbiddenCode, NotFoundCode, PROBLEM_MEDIA_TYPE, ProblemDetails,
    ProblemFieldError, sanitize_problem_instance,
};
use crate::policy_guard::{
    AllowedOrigin, apply_no_store_headers, extract_client_supplied_principals,
    validate_request_host_and_origin,
};
use crate::routes;
use crate::submission::{ExpectedRevision, INVALID_REVISION_MARKER, deserialize_non_null_revision};
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::sync::Arc;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{
    RoomExecutionLimits, RoomKind, RoomReplyPolicy, RoomReplyPolicyMode,
};
use terminalq_store::room_lifecycle::{
    ArchiveRoomCommand, CreateRoomCommand, PromoteRoomCommand, RenewRoomCommand, RoomConflictCode,
    RoomDetailRecord, RoomLifecycleError, RoomLifecycleStore, RoomProfile, RoomSummaryRecord,
    TemporaryRoomRetentionRecord, UpdateRoomCommand, is_contract_identifier,
    preview_temporary_room_retention,
};

const ROOM_LIST_EVENTS: &str = "/api/v1/room-list/events";
const ROOMS_COLLECTION_PATH: &str = "/api/v1/rooms";
const ROOM_ITEM_PATH: &str = "/api/v1/rooms/{room_id}";
const ROOM_ARCHIVE_PATH: &str = "/api/v1/rooms/{room_id}/archive";
const ROOM_RENEW_PATH: &str = "/api/v1/rooms/{room_id}/renew";
const ROOM_PROMOTE_PATH: &str = "/api/v1/rooms/{room_id}/promote";
const ROOM_TOMBSTONE_PATH: &str = "/api/v1/rooms/{room_id}/tombstone";

const FALLBACK_ROOM_INSTANCE: &str = "/api/v1/rooms/_";
const MAX_ROOM_ID_LEN: usize = 240 - "/api/v1/rooms//tombstone".len();
const MAX_JSON_BODY_BYTES: usize = 64 * 1024;

/// Frozen OpenAPI constants for `components.schemas.RoomConflictProblem` (HTTP 409).
pub const PROBLEM_SAFE_TYPE_ROOM_CONFLICT: &str = "https://terminalq.local/problems/room-conflict";
pub const PROBLEM_SAFE_TITLE_ROOM_CONFLICT: &str = "Conflict";
pub const PROBLEM_SAFE_DETAIL_ROOM_CONFLICT: &str =
    "The room operation could not be completed because of a conflict.";

const VALID_MEMORY_SCOPES: [&str; 4] = ["user_private", "user_bot", "room_shared", "room_bot"];
const VALID_AUDIENCE_SCOPES: [&str; 3] = ["owner_only", "room_members", "room_all_participants"];
const VALID_RETENTION_POLICIES: [&str; 4] = [
    "room_lifetime",
    "memory_until_forgotten",
    "days_90",
    "custom_expiry",
];

const INVALID_TITLE_TYPE_MARKER: &str = "title must be a string";
const INVALID_IDEMPOTENCY_KEY_TYPE_MARKER: &str = "idempotency_key must be a string";
const INVALID_ACK_TYPE_MARKER: &str = "acknowledge_temporary_exceptions must be a boolean";
const INVALID_ENABLE_MEMORY_TYPE_MARKER: &str = "enable_durable_memory must be a boolean";
const INVALID_INITIAL_BOTS_TYPE_MARKER: &str = "initial_bot_principal_ids must be an array";
const INVALID_REPLY_POLICY_TYPE_MARKER: &str = "reply_policy must be an object";
const INVALID_LIMITS_TYPE_MARKER: &str = "execution_limits must be an object";
const INVALID_RETAINED_IDS_TYPE_MARKER: &str = "retained_content_ids must be an array";
const INVALID_MEMORY_SCOPE_TYPE_MARKER: &str = "retained_memory_scope must be a string";
const INVALID_AUDIENCE_SCOPE_TYPE_MARKER: &str = "audience_scope must be a string";
const INVALID_RETENTION_POLICY_TYPE_MARKER: &str = "retention_policy must be a string";
const INVALID_POLICY_REVISION_MARKER: &str =
    "expected_policy_revision must be a non-negative integer";

/// Context passed to [`RoomPromotionPrivacyHook`] around
/// `POST /api/v1/rooms/{room_id}/promote`.
#[derive(Debug, Clone)]
pub struct RoomPromotionHookContext {
    pub room_id: RoomId,
    pub actor_principal_id: PrincipalId,
    pub actor_is_bot: bool,
    pub confirm_promotion: bool,
    pub enable_durable_memory: Option<bool>,
    pub retained_content_ids: Option<Vec<String>>,
    pub retained_memory_scope: Option<String>,
    pub audience_scope: Option<String>,
    pub retention_policy: Option<String>,
    pub expected_revision: u64,
    pub idempotency_key: Option<String>,
    pub now: String,
    pub instance: String,
}

/// Optional privacy-confirmation hook invoked by `POST /api/v1/rooms/{room_id}/promote`
/// so PRD-4 enforces retained-content, audience and retention confirmation atomically
/// in a single transaction without duplicating the route path.
pub trait RoomPromotionPrivacyHook: Send + Sync {
    /// Atomically validates privacy confirmation fields, promotes the active
    /// temporary room to persistent, records durable promotion confirmation,
    /// prunes unconfirmed temporary messages, updates room privacy policy, and
    /// returns the resulting [`RoomDetailRecord`] (or an HTTP problem [`Response`]).
    fn promote_room<'a>(
        &'a self,
        ctx: &'a RoomPromotionHookContext,
        room_store: &'a RoomLifecycleStore,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<RoomDetailRecord, Response>> + Send + 'a>,
    >;
}

/// Shared state for `/api/v1/rooms` lifecycle handlers.
#[derive(Clone)]
pub struct RoomsLifecycleState {
    auth: AuthState,
    store: RoomLifecycleStore,
    room_created: tokio::sync::watch::Sender<()>,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    promotion_privacy_hook: Option<Arc<dyn RoomPromotionPrivacyHook>>,
}

impl RoomsLifecycleState {
    pub fn new(auth: AuthState, store: RoomLifecycleStore) -> Self {
        Self {
            auth,
            store,
            room_created: tokio::sync::watch::channel(()).0,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
            promotion_privacy_hook: None,
        }
    }

    /// Overrides the wall clock for deterministic lifecycle and expiry tests.
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Attaches an optional privacy-confirmation hook invoked around
    /// `POST /api/v1/rooms/{room_id}/promote`.
    pub fn with_promotion_privacy_hook(mut self, hook: Arc<dyn RoomPromotionPrivacyHook>) -> Self {
        self.promotion_privacy_hook = Some(hook);
        self
    }

    pub fn store(&self) -> &RoomLifecycleStore {
        &self.store
    }

    fn now_utc_string(&self) -> String {
        (self.clock)().to_rfc3339_opts(SecondsFormat::Secs, true)
    }
}

/// Builds the authenticated, loopback-guarded `/api/v1/rooms` lifecycle router.
pub fn router(auth: AuthState, store: RoomLifecycleStore) -> Router {
    router_with_state(RoomsLifecycleState::new(auth, store))
}

/// Builds the `/api/v1/rooms` lifecycle router from an explicit state handle.
pub fn router_with_state(state: RoomsLifecycleState) -> Router {
    Router::new()
        .route(ROOM_LIST_EVENTS, get(room_list_events))
        .route(ROOMS_COLLECTION_PATH, get(list_rooms).post(create_room))
        .route(ROOM_ITEM_PATH, get(get_room).patch(update_room))
        .route(ROOM_ARCHIVE_PATH, post(archive_room))
        .route(ROOM_RENEW_PATH, post(renew_room))
        .route(ROOM_PROMOTE_PATH, post(promote_room))
        .route(ROOM_TOMBSTONE_PATH, get(get_room_tombstone))
        .layer(middleware::from_fn(enforce_rooms_request_safety))
        .with_state(state)
}

/// Returns the server-authored expiry and retention exceptions surfaced before
/// creating a temporary room (R002, D006).
pub fn temporary_room_retention_preview(
    ttl_hours: Option<u32>,
) -> Result<TemporaryRoomRetentionRecord, RoomLifecycleError> {
    preview_temporary_room_retention(ttl_hours)
}

/// Closed RFC 9457 `409 RoomConflictProblem` payload matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomConflictProblem {
    #[serde(rename = "type")]
    pub problem_type: &'static str,
    pub title: &'static str,
    pub status: u16,
    pub detail: &'static str,
    pub code: &'static str,
    pub instance: String,
}

impl RoomConflictProblem {
    pub fn new(code: RoomConflictCode, instance: impl Into<String>) -> Self {
        Self {
            problem_type: PROBLEM_SAFE_TYPE_ROOM_CONFLICT,
            title: PROBLEM_SAFE_TITLE_ROOM_CONFLICT,
            status: StatusCode::CONFLICT.as_u16(),
            detail: PROBLEM_SAFE_DETAIL_ROOM_CONFLICT,
            code: code.as_str(),
            instance: sanitize_problem_instance(&instance.into()),
        }
    }
}

/// Serializes an exact RFC 9457 `409 RoomConflictProblem` response with
/// `application/problem+json` and `Cache-Control: no-store`.
pub fn room_conflict_response(code: RoomConflictCode, instance: &str) -> Response {
    let problem = RoomConflictProblem::new(code, instance);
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

/// Wire response matching `components.schemas.RoomList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomListResponse {
    pub rooms: Vec<RoomSummaryRecord>,
}

/// Wire request matching `components.schemas.RoomReplyPolicy`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomReplyPolicyRequest {
    pub mode: String,
    #[serde(default)]
    pub coordinator_principal_id: Option<String>,
    pub allow_broadcast: bool,
    pub allow_handoffs: bool,
}

impl RoomReplyPolicyRequest {
    fn to_domain(&self) -> Result<RoomReplyPolicy, ProblemFieldError> {
        let mode = match self.mode.as_str() {
            "explicit_only" => RoomReplyPolicyMode::ExplicitOnly,
            "coordinator_opt_in" => RoomReplyPolicyMode::CoordinatorOptIn,
            _ => {
                return Err(ProblemFieldError::sanitized(
                    "reply_policy.mode",
                    "invalid_enum",
                    "Reply policy mode must be explicit_only or coordinator_opt_in.",
                ));
            }
        };
        let coordinator = match self.coordinator_principal_id.as_deref() {
            Some(raw) => {
                if !is_contract_identifier(raw) {
                    return Err(ProblemFieldError::sanitized(
                        "reply_policy.coordinator_principal_id",
                        "invalid_identifier",
                        "Coordinator principal identifier is invalid.",
                    ));
                }
                Some(PrincipalId::parse(raw).map_err(|_| {
                    ProblemFieldError::sanitized(
                        "reply_policy.coordinator_principal_id",
                        "invalid_identifier",
                        "Coordinator principal identifier is invalid.",
                    )
                })?)
            }
            None => None,
        };
        RoomReplyPolicy::new(mode, coordinator, self.allow_broadcast, self.allow_handoffs).map_err(
            |_| {
                ProblemFieldError::sanitized(
                    "reply_policy.coordinator_principal_id",
                    "invalid_policy",
                    "Coordinator principal must be provided for coordinator_opt_in and null for explicit_only.",
                )
            },
        )
    }
}

/// Wire request matching `components.schemas.RoomExecutionLimits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomExecutionLimitsRequest {
    pub max_active_turns_per_bot: u32,
    pub max_bot_replies_per_message: u32,
    pub max_handoff_hops: u32,
    pub max_runs_per_turn: u32,
    pub max_tool_calls_per_turn: u32,
    pub token_budget: u64,
    pub run_timeout_seconds: u64,
}

impl RoomExecutionLimitsRequest {
    fn to_domain(self) -> Result<RoomExecutionLimits, ProblemFieldError> {
        RoomExecutionLimits::new(
            self.max_active_turns_per_bot,
            self.max_bot_replies_per_message,
            self.max_handoff_hops,
            self.max_runs_per_turn,
            self.max_tool_calls_per_turn,
            self.token_budget,
            self.run_timeout_seconds,
        )
        .map_err(|_| {
            ProblemFieldError::sanitized(
                "execution_limits",
                "out_of_range",
                "Execution limits must stay within workspace ceilings.",
            )
        })
    }
}

/// Wire request matching `components.schemas.RoomCreateRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomCreateRequest {
    pub title: String,
    #[serde(default)]
    pub purpose: Option<String>,
    pub profile: String,
    pub room_kind: String,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_string_vec")]
    pub initial_bot_principal_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_reply_policy")]
    pub reply_policy: Option<RoomReplyPolicyRequest>,
    #[serde(default, deserialize_with = "deserialize_non_null_limits")]
    pub execution_limits: Option<RoomExecutionLimitsRequest>,
    #[serde(default)]
    pub ttl_hours: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_non_null_ack")]
    pub acknowledge_temporary_exceptions: Option<bool>,
    pub idempotency_key: String,
}

/// Wire request matching `components.schemas.RoomUpdateRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomUpdateRequest {
    #[serde(default, deserialize_with = "deserialize_non_null_title")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    pub purpose: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_reply_policy")]
    pub reply_policy: Option<RoomReplyPolicyRequest>,
    #[serde(default, deserialize_with = "deserialize_non_null_limits")]
    pub execution_limits: Option<RoomExecutionLimitsRequest>,
    #[serde(deserialize_with = "deserialize_required_revision")]
    pub expected_revision: ExpectedRevision,
    #[serde(default, deserialize_with = "deserialize_non_null_policy_revision")]
    pub expected_policy_revision: Option<ExpectedRevision>,
    #[serde(default, deserialize_with = "deserialize_non_null_idempotency_key")]
    pub idempotency_key: Option<String>,
}

/// Wire request matching `components.schemas.RoomArchiveRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomArchiveRequest {
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(deserialize_with = "deserialize_required_revision")]
    pub expected_revision: ExpectedRevision,
    #[serde(default, deserialize_with = "deserialize_non_null_idempotency_key")]
    pub idempotency_key: Option<String>,
}

/// Wire request matching `components.schemas.RoomRenewRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomRenewRequest {
    pub extend_hours: u32,
    #[serde(deserialize_with = "deserialize_required_revision")]
    pub expected_revision: ExpectedRevision,
    #[serde(default, deserialize_with = "deserialize_non_null_idempotency_key")]
    pub idempotency_key: Option<String>,
}

/// Wire request matching `components.schemas.RoomPromoteRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomPromoteRequest {
    pub confirm_promotion: bool,
    #[serde(default, deserialize_with = "deserialize_non_null_enable_memory")]
    pub enable_durable_memory: Option<bool>,
    #[serde(deserialize_with = "deserialize_required_revision")]
    pub expected_revision: ExpectedRevision,
    #[serde(default, deserialize_with = "deserialize_non_null_idempotency_key")]
    pub idempotency_key: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_retained_ids")]
    pub retained_content_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_memory_scope")]
    pub retained_memory_scope: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_audience_scope")]
    pub audience_scope: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_retention_policy")]
    pub retention_policy: Option<String>,
}

// ============================================================================
// Middleware & handlers
// ============================================================================

async fn enforce_rooms_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_rooms_request_instance(request.uri().path());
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

// Room streams cannot announce a room the browser does not yet know about. The
// single workspace owner gets an invalidation only. Even on reconnect the
// authorized list, never the notification, determines which rooms are visible.
async fn room_list_events(
    State(state): State<RoomsLifecycleState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let session = match authenticated_room_session(&state.auth, &headers, ROOM_LIST_EVENTS) {
        Ok(session) => session,
        Err(response) => return response,
    };
    if session.principal.role != "owner" || session.principal.kind != "human" {
        return routes::forbidden("forbidden", ROOM_LIST_EVENTS);
    }
    if uri.query().is_some() {
        return routes::validation(
            ROOM_LIST_EVENTS,
            "$query",
            "not_allowed",
            "Query parameters are not allowed.",
        );
    }
    let updates = state.room_created.subscribe();
    if state.room_created.receiver_count() > crate::sse::DEFAULT_SUBSCRIBER_CAP {
        return ProblemDetails::unavailable(ROOM_LIST_EVENTS).into_response();
    }
    let frames = futures_util::stream::unfold((updates, true), move |(mut updates, opening)| {
        let auth = state.auth.clone();
        let headers = headers.clone();
        async move {
            let frame = if opening {
                ": ready\n\n"
            } else {
                match tokio::time::timeout(std::time::Duration::from_secs(12), updates.changed())
                    .await
                {
                    Ok(Ok(())) => "event: room.created\ndata: {}\n\n",
                    Ok(Err(_)) => return None,
                    Err(_) => ": keep-alive\n\n",
                }
            };
            routes::authenticated_session(&auth, &headers)?;
            Some((Ok::<_, std::convert::Infallible>(frame), (updates, false)))
        }
    });
    let mut response = Response::new(axum::body::Body::from_stream(frames));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn list_rooms(
    State(state): State<RoomsLifecycleState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth, &headers, ROOMS_COLLECTION_PATH) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            ROOMS_COLLECTION_PATH,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    let now = state.now_utc_string();
    match state.store.list_rooms(&actor, &now).await {
        Ok(rooms) => routes::json_response(StatusCode::OK, RoomListResponse { rooms }),
        Err(error) => lifecycle_error_response(ROOMS_COLLECTION_PATH, error, false),
    }
}

async fn create_room(
    State(state): State<RoomsLifecycleState>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth, &headers, ROOMS_COLLECTION_PATH) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if uri.query().is_some() {
        return routes::validation(
            ROOMS_COLLECTION_PATH,
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }
    if !routes::is_application_json(&headers) {
        return routes::validation(
            ROOMS_COLLECTION_PATH,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let request: RoomCreateRequest = match parse_strict_json_body(ROOMS_COLLECTION_PATH, body) {
        Ok(request) => request,
        Err(response) => return response,
    };

    let command = match build_create_command(actor, request, state.now_utc_string()) {
        Ok(command) => command,
        Err(errors) => {
            return ProblemDetails::validation(ROOMS_COLLECTION_PATH, errors).into_response();
        }
    };

    let initial_bots = command.initial_bot_principal_ids.clone();
    let grant_actor = command.actor_principal_id.clone();
    let grant_now = command.now.clone();

    match state.store.create_room(command).await {
        Ok(detail) => {
            for bot_principal_id in &initial_bots {
                let _ = crate::rooms_membership::ensure_operator_accepted_bot_room_grant(
                    state.store.pool(),
                    &detail.room.room_id,
                    bot_principal_id.as_str(),
                    "member",
                    &grant_actor,
                    &grant_now,
                )
                .await;
            }
            state.room_created.send_replace(());
            routes::json_response(StatusCode::CREATED, detail)
        }
        Err(error) => lifecycle_error_response(ROOMS_COLLECTION_PATH, error, true),
    }
}

async fn get_room(
    State(state): State<RoomsLifecycleState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth, &headers, FALLBACK_ROOM_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, None) {
        Ok(parsed) => parsed,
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
    match state.store.get_room_detail(&actor, &room_id, &now).await {
        Ok(detail) => routes::json_response(StatusCode::OK, detail),
        Err(error) => lifecycle_error_response(&instance, error, false),
    }
}

async fn update_room(
    State(state): State<RoomsLifecycleState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth, &headers, FALLBACK_ROOM_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, None) {
        Ok(parsed) => parsed,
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
    let request: RoomUpdateRequest = match parse_strict_json_body(&instance, body) {
        Ok(request) => request,
        Err(response) => return response,
    };

    let command = match build_update_command(room_id, actor, request, state.now_utc_string()) {
        Ok(command) => command,
        Err(errors) => return ProblemDetails::validation(&instance, errors).into_response(),
    };

    match state.store.update_room(command).await {
        Ok(detail) => routes::json_response(StatusCode::OK, detail),
        Err(error) => lifecycle_error_response(&instance, error, true),
    }
}

async fn archive_room(
    State(state): State<RoomsLifecycleState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth, &headers, "/api/v1/rooms/_/archive") {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, Some("archive")) {
        Ok(parsed) => parsed,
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
    let request: RoomArchiveRequest = match parse_strict_json_body(&instance, body) {
        Ok(request) => request,
        Err(response) => return response,
    };

    let command = match build_archive_command(room_id, actor, request, state.now_utc_string()) {
        Ok(command) => command,
        Err(errors) => return ProblemDetails::validation(&instance, errors).into_response(),
    };

    match state.store.archive_room(command).await {
        Ok(result) => routes::json_response(StatusCode::OK, result),
        Err(error) => lifecycle_error_response(&instance, error, true),
    }
}

async fn renew_room(
    State(state): State<RoomsLifecycleState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth, &headers, "/api/v1/rooms/_/renew") {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, Some("renew")) {
        Ok(parsed) => parsed,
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
    let request: RoomRenewRequest = match parse_strict_json_body(&instance, body) {
        Ok(request) => request,
        Err(response) => return response,
    };

    let command = match build_renew_command(room_id, actor, request, state.now_utc_string()) {
        Ok(command) => command,
        Err(errors) => return ProblemDetails::validation(&instance, errors).into_response(),
    };

    match state.store.renew_room(command).await {
        Ok(detail) => routes::json_response(StatusCode::OK, detail),
        Err(error) => lifecycle_error_response(&instance, error, true),
    }
}

async fn promote_room(
    State(state): State<RoomsLifecycleState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth, &headers, "/api/v1/rooms/_/promote") {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, Some("promote")) {
        Ok(parsed) => parsed,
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
    let request: RoomPromoteRequest = match parse_strict_json_body(&instance, body) {
        Ok(request) => request,
        Err(response) => return response,
    };

    let command = match build_promote_command(room_id, actor, request, state.now_utc_string()) {
        Ok(command) => command,
        Err(errors) => return ProblemDetails::validation(&instance, errors).into_response(),
    };

    if let Some(hook) = state.promotion_privacy_hook.as_ref() {
        let actor_is_bot = routes::authenticated_session(&state.auth, &headers)
            .is_some_and(|session| session.principal.kind == "bot");
        let ctx = RoomPromotionHookContext {
            room_id: command.room_id.clone(),
            actor_principal_id: command.actor_principal_id.clone(),
            actor_is_bot,
            confirm_promotion: command.confirm_promotion,
            enable_durable_memory: command.enable_durable_memory,
            retained_content_ids: command.retained_content_ids.clone(),
            retained_memory_scope: command.retained_memory_scope.clone(),
            audience_scope: command.audience_scope.clone(),
            retention_policy: command.retention_policy.clone(),
            expected_revision: command.expected_revision,
            idempotency_key: command
                .idempotency_key
                .as_ref()
                .map(|k| k.as_str().to_owned()),
            now: command.now.clone(),
            instance: instance.clone(),
        };
        return match hook.promote_room(&ctx, &state.store).await {
            Ok(detail) => routes::json_response(StatusCode::OK, detail),
            Err(response) => response,
        };
    }

    match state.store.promote_room(command).await {
        Ok(detail) => routes::json_response(StatusCode::OK, detail),
        Err(error) => lifecycle_error_response(&instance, error, true),
    }
}

async fn get_room_tombstone(
    State(state): State<RoomsLifecycleState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth, &headers, "/api/v1/rooms/_/tombstone") {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, Some("tombstone")) {
        Ok(parsed) => parsed,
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
    match state.store.get_room_tombstone(&actor, &room_id).await {
        Ok(tombstone) => routes::json_response(StatusCode::OK, tombstone),
        Err(error) => lifecycle_error_response(&instance, error, false),
    }
}

// ============================================================================
// Validation & command builders
// ============================================================================

fn build_create_command(
    actor: PrincipalId,
    request: RoomCreateRequest,
    now: String,
) -> Result<CreateRoomCommand, Vec<ProblemFieldError>> {
    let mut errors = Vec::new();

    let trimmed_title = request.title.trim();
    if trimmed_title.is_empty() || trimmed_title.chars().count() > 120 {
        errors.push(ProblemFieldError::sanitized(
            "title",
            "invalid_length",
            "Room title must be non-blank and between 1 and 120 characters.",
        ));
    }
    if let Some(purpose) = request.purpose.as_deref() {
        if purpose.chars().count() > 500 {
            errors.push(ProblemFieldError::sanitized(
                "purpose",
                "invalid_length",
                "Room purpose must be at most 500 characters.",
            ));
        }
    }

    let profile = match RoomProfile::parse(&request.profile) {
        Some(profile) => Some(profile),
        None => {
            errors.push(ProblemFieldError::sanitized(
                "profile",
                "invalid_enum",
                "Room profile must be night_wire or general.",
            ));
            None
        }
    };

    let room_kind = match request.room_kind.as_str() {
        "persistent" => Some(RoomKind::Persistent),
        "temporary" => Some(RoomKind::Temporary),
        _ => {
            errors.push(ProblemFieldError::sanitized(
                "room_kind",
                "invalid_enum",
                "Room kind must be persistent or temporary.",
            ));
            None
        }
    };

    if let Some(preset_id) = request.preset_id.as_deref() {
        if !is_contract_identifier(preset_id) {
            errors.push(ProblemFieldError::sanitized(
                "preset_id",
                "invalid_identifier",
                "Preset identifier must match the contract identifier format.",
            ));
        }
    }

    let mut initial_bots = Vec::new();
    if let Some(raw_bots) = request.initial_bot_principal_ids {
        let mut seen = BTreeSet::new();
        for raw_id in raw_bots {
            if !is_contract_identifier(&raw_id) {
                errors.push(ProblemFieldError::sanitized(
                    "initial_bot_principal_ids",
                    "invalid_identifier",
                    "Bot principal identifier is invalid.",
                ));
                break;
            }
            if !seen.insert(raw_id.clone()) {
                errors.push(ProblemFieldError::sanitized(
                    "initial_bot_principal_ids",
                    "duplicate_items",
                    "Initial bot principal identifiers must not contain duplicates.",
                ));
                break;
            }
            match PrincipalId::parse(raw_id) {
                Ok(parsed) => initial_bots.push(parsed),
                Err(_) => {
                    errors.push(ProblemFieldError::sanitized(
                        "initial_bot_principal_ids",
                        "invalid_identifier",
                        "Bot principal identifier is invalid.",
                    ));
                    break;
                }
            }
        }
    }

    let reply_policy = match request.reply_policy {
        Some(raw) => match raw.to_domain() {
            Ok(policy) => Some(policy),
            Err(err) => {
                errors.push(err);
                None
            }
        },
        None => None,
    };

    let execution_limits = match request.execution_limits {
        Some(raw) => match raw.to_domain() {
            Ok(limits) => Some(limits),
            Err(err) => {
                errors.push(err);
                None
            }
        },
        None => None,
    };

    match room_kind {
        Some(RoomKind::Persistent) => {
            if request.ttl_hours.is_some() {
                errors.push(ProblemFieldError::sanitized(
                    "ttl_hours",
                    "not_allowed",
                    "Persistent rooms must not specify ttl_hours.",
                ));
            }
        }
        Some(RoomKind::Temporary) => {
            if request.acknowledge_temporary_exceptions != Some(true) {
                errors.push(ProblemFieldError::sanitized(
                    "acknowledge_temporary_exceptions",
                    "confirmation_required",
                    "Temporary room expiry and retention exceptions must be acknowledged before creation.",
                ));
            }
            if let Some(ttl) = request.ttl_hours {
                if !(1..=168).contains(&ttl) {
                    errors.push(ProblemFieldError::sanitized(
                        "ttl_hours",
                        "out_of_range",
                        "Temporary room ttl_hours must be between 1 and 168.",
                    ));
                }
            }
        }
        None => {}
    }

    let idempotency_key = parse_idempotency_key(&request.idempotency_key, &mut errors);

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(CreateRoomCommand {
        actor_principal_id: actor,
        title: request.title,
        purpose: request.purpose,
        profile: profile.expect("validated profile"),
        room_kind: room_kind.expect("validated room_kind"),
        preset_id: request.preset_id,
        initial_bot_principal_ids: initial_bots,
        reply_policy,
        execution_limits,
        ttl_hours: request.ttl_hours,
        acknowledge_temporary_exceptions: request.acknowledge_temporary_exceptions.unwrap_or(false),
        idempotency_key: idempotency_key.expect("validated idempotency_key"),
        now,
    })
}

fn build_update_command(
    room_id: RoomId,
    actor: PrincipalId,
    request: RoomUpdateRequest,
    now: String,
) -> Result<UpdateRoomCommand, Vec<ProblemFieldError>> {
    let mut errors = Vec::new();

    if request.title.is_none()
        && request.purpose.is_none()
        && request.reply_policy.is_none()
        && request.execution_limits.is_none()
    {
        errors.push(ProblemFieldError::sanitized(
            "$body",
            "at_least_one_field_required",
            "At least one of title, purpose, reply_policy or execution_limits must be provided.",
        ));
    }

    if let Some(title) = request.title.as_deref() {
        let trimmed = title.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 120 {
            errors.push(ProblemFieldError::sanitized(
                "title",
                "invalid_length",
                "Room title must be non-blank and between 1 and 120 characters.",
            ));
        }
    }

    if let Some(Some(purpose)) = request.purpose.as_ref() {
        if purpose.chars().count() > 500 {
            errors.push(ProblemFieldError::sanitized(
                "purpose",
                "invalid_length",
                "Room purpose must be at most 500 characters.",
            ));
        }
    }

    let reply_policy = match request.reply_policy {
        Some(raw) => match raw.to_domain() {
            Ok(policy) => Some(policy),
            Err(err) => {
                errors.push(err);
                None
            }
        },
        None => None,
    };

    let execution_limits = match request.execution_limits {
        Some(raw) => match raw.to_domain() {
            Ok(limits) => Some(limits),
            Err(err) => {
                errors.push(err);
                None
            }
        },
        None => None,
    };

    let idempotency_key = request
        .idempotency_key
        .as_deref()
        .and_then(|raw| parse_idempotency_key(raw, &mut errors));

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(UpdateRoomCommand {
        room_id,
        actor_principal_id: actor,
        title: request.title,
        purpose: request.purpose,
        reply_policy,
        execution_limits,
        expected_revision: request.expected_revision.unmatchable_guard(),
        expected_policy_revision: request
            .expected_policy_revision
            .map(ExpectedRevision::unmatchable_guard),
        idempotency_key,
        now,
    })
}

fn build_archive_command(
    room_id: RoomId,
    actor: PrincipalId,
    request: RoomArchiveRequest,
    now: String,
) -> Result<ArchiveRoomCommand, Vec<ProblemFieldError>> {
    let mut errors = Vec::new();
    if let Some(reason) = request.reason.as_deref() {
        if reason.chars().count() > 240 {
            errors.push(ProblemFieldError::sanitized(
                "reason",
                "invalid_length",
                "Archive reason must be at most 240 characters.",
            ));
        }
    }
    let idempotency_key = request
        .idempotency_key
        .as_deref()
        .and_then(|raw| parse_idempotency_key(raw, &mut errors));

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(ArchiveRoomCommand {
        room_id,
        actor_principal_id: actor,
        reason: request.reason,
        expected_revision: request.expected_revision.unmatchable_guard(),
        idempotency_key,
        now,
    })
}

fn build_renew_command(
    room_id: RoomId,
    actor: PrincipalId,
    request: RoomRenewRequest,
    now: String,
) -> Result<RenewRoomCommand, Vec<ProblemFieldError>> {
    let mut errors = Vec::new();
    if !(1..=168).contains(&request.extend_hours) {
        errors.push(ProblemFieldError::sanitized(
            "extend_hours",
            "out_of_range",
            "Renewal extend_hours must be between 1 and 168.",
        ));
    }
    let idempotency_key = request
        .idempotency_key
        .as_deref()
        .and_then(|raw| parse_idempotency_key(raw, &mut errors));

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(RenewRoomCommand {
        room_id,
        actor_principal_id: actor,
        extend_hours: request.extend_hours,
        expected_revision: request.expected_revision.unmatchable_guard(),
        idempotency_key,
        now,
    })
}

fn build_promote_command(
    room_id: RoomId,
    actor: PrincipalId,
    request: RoomPromoteRequest,
    now: String,
) -> Result<PromoteRoomCommand, Vec<ProblemFieldError>> {
    let mut errors = Vec::new();
    if !request.confirm_promotion {
        errors.push(ProblemFieldError::sanitized(
            "confirm_promotion",
            "confirmation_required",
            "Explicit owner confirmation (confirm_promotion: true) is required.",
        ));
    }
    if let Some(ids) = request.retained_content_ids.as_ref() {
        let mut seen = BTreeSet::new();
        for id in ids {
            if !is_contract_identifier(id) {
                errors.push(ProblemFieldError::sanitized(
                    "retained_content_ids",
                    "invalid_identifier",
                    "Retained content identifier is invalid.",
                ));
                break;
            }
            if !seen.insert(id.as_str()) {
                errors.push(ProblemFieldError::sanitized(
                    "retained_content_ids",
                    "duplicate_items",
                    "Retained content identifiers must not contain duplicates.",
                ));
                break;
            }
        }
    }
    if let Some(scope) = request.retained_memory_scope.as_deref() {
        if !VALID_MEMORY_SCOPES.contains(&scope) {
            errors.push(ProblemFieldError::sanitized(
                "retained_memory_scope",
                "invalid_enum",
                "Retained memory scope is invalid.",
            ));
        }
    }
    if let Some(scope) = request.audience_scope.as_deref() {
        if !VALID_AUDIENCE_SCOPES.contains(&scope) {
            errors.push(ProblemFieldError::sanitized(
                "audience_scope",
                "invalid_enum",
                "Audience scope is invalid.",
            ));
        }
    }
    if let Some(policy) = request.retention_policy.as_deref() {
        if !VALID_RETENTION_POLICIES.contains(&policy) {
            errors.push(ProblemFieldError::sanitized(
                "retention_policy",
                "invalid_enum",
                "Retention policy is invalid.",
            ));
        }
    }

    let idempotency_key = request
        .idempotency_key
        .as_deref()
        .and_then(|raw| parse_idempotency_key(raw, &mut errors));

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(PromoteRoomCommand {
        room_id,
        actor_principal_id: actor,
        confirm_promotion: request.confirm_promotion,
        enable_durable_memory: request.enable_durable_memory,
        retained_content_ids: request.retained_content_ids,
        retained_memory_scope: request.retained_memory_scope,
        audience_scope: request.audience_scope,
        retention_policy: request.retention_policy,
        expected_revision: request.expected_revision.unmatchable_guard(),
        idempotency_key,
        now,
    })
}

fn parse_idempotency_key(raw: &str, errors: &mut Vec<ProblemFieldError>) -> Option<IdempotencyKey> {
    match IdempotencyKey::parse(raw) {
        Ok(key) => Some(key),
        Err(_) => {
            errors.push(ProblemFieldError::sanitized(
                "idempotency_key",
                "invalid_format",
                "Idempotency key must contain 8 to 128 contract-safe characters.",
            ));
            None
        }
    }
}

fn authenticate_caller(
    auth: &AuthState,
    headers: &HeaderMap,
    instance: &str,
) -> Result<PrincipalId, Response> {
    let session = authenticated_room_session(auth, headers, instance)?;
    PrincipalId::parse(session.principal.principal_id).map_err(|_| routes::unauthorized(instance))
}

#[allow(clippy::result_large_err)]
fn authenticated_room_session(
    auth: &AuthState,
    headers: &HeaderMap,
    instance: &str,
) -> Result<crate::auth::Session, Response> {
    let Some(session) = routes::authenticated_session(auth, headers) else {
        return Err(routes::unauthorized(instance));
    };
    let spoofed = extract_client_supplied_principals(headers);
    if spoofed
        .iter()
        .any(|claimed| *claimed != session.principal.principal_id)
    {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }
    Ok(session)
}

#[allow(clippy::result_large_err)]
fn parse_room_path(
    path: Result<Path<String>, PathRejection>,
    suffix: Option<&'static str>,
) -> Result<(RoomId, String), Response> {
    let fallback = match suffix {
        Some(sub) => format!("/api/v1/rooms/_/{sub}"),
        None => FALLBACK_ROOM_INSTANCE.to_owned(),
    };
    let raw_room_id = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => {
            return Err(routes::validation(
                &fallback,
                "room_id",
                "invalid_identifier",
                "Room identifier is invalid.",
            ));
        }
    };
    if raw_room_id.len() > MAX_ROOM_ID_LEN {
        return Err(routes::validation(
            &fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    }
    let Ok(room_id) = routes::parse_contract_room_id(&raw_room_id) else {
        return Err(routes::validation(
            &fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    let instance = match suffix {
        Some(sub) => format!("/api/v1/rooms/{raw_room_id}/{sub}"),
        None => format!("/api/v1/rooms/{raw_room_id}"),
    };
    Ok((room_id, instance))
}

fn safe_rooms_request_instance(path: &str) -> String {
    if matches!(path, ROOMS_COLLECTION_PATH | ROOM_LIST_EVENTS) {
        return path.to_owned();
    }
    if let Some(rest) = path.strip_prefix("/api/v1/rooms/") {
        let mut segments = rest.split('/');
        let first = segments.next().unwrap_or("");
        let second = segments.next();
        let third = segments.next();
        if third.is_none()
            && first.len() <= MAX_ROOM_ID_LEN
            && routes::parse_contract_room_id(first).is_ok()
        {
            return match second {
                None => format!("/api/v1/rooms/{first}"),
                Some(sub @ ("archive" | "renew" | "promote" | "tombstone")) => {
                    format!("/api/v1/rooms/{first}/{sub}")
                }
                _ => FALLBACK_ROOM_INSTANCE.to_owned(),
            };
        }
    }
    FALLBACK_ROOM_INSTANCE.to_owned()
}

fn lifecycle_error_response(
    instance: &str,
    error: RoomLifecycleError,
    allow_conflict_expired: bool,
) -> Response {
    match error {
        RoomLifecycleError::Validation(errors) => {
            let field_errors = errors
                .into_iter()
                .map(|err| ProblemFieldError::sanitized(err.field, err.code, err.message))
                .collect();
            ProblemDetails::validation(instance, field_errors).into_response()
        }
        RoomLifecycleError::Conflict { code } => room_conflict_response(code, instance),
        RoomLifecycleError::RoomExpired => {
            if allow_conflict_expired {
                room_conflict_response(RoomConflictCode::RoomExpired, instance)
            } else {
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
            }
        }
        RoomLifecycleError::Forbidden => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        RoomLifecycleError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
        }
        RoomLifecycleError::TombstoneNotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        RoomLifecycleError::Storage(_) => ProblemDetails::unavailable(instance).into_response(),
        RoomLifecycleError::CorruptData(_) => routes::internal_problem(instance),
    }
}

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
    serde_json::from_slice::<T>(&bytes).map_err(|error| serde_error_problem(instance, &error))
}

fn serde_error_problem(instance: &str, error: &serde_json::Error) -> Response {
    let text = error.to_string();
    if text.contains("unknown field") {
        return routes::validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    if text.contains(INVALID_REVISION_MARKER) {
        return routes::validation(
            instance,
            "expected_revision",
            "invalid_type",
            "Expected revision must be a non-negative integer.",
        );
    }
    if text.contains(INVALID_POLICY_REVISION_MARKER) {
        return routes::validation(
            instance,
            "expected_policy_revision",
            "invalid_type",
            "Expected policy revision must be a non-negative integer when present.",
        );
    }
    if text.contains(INVALID_TITLE_TYPE_MARKER) {
        return routes::validation(
            instance,
            "title",
            "invalid_type",
            "Room title must be a string when present.",
        );
    }
    if text.contains(INVALID_IDEMPOTENCY_KEY_TYPE_MARKER) {
        return routes::validation(
            instance,
            "idempotency_key",
            "invalid_type",
            "Idempotency key must be a string when present.",
        );
    }
    if text.contains(INVALID_ACK_TYPE_MARKER) {
        return routes::validation(
            instance,
            "acknowledge_temporary_exceptions",
            "invalid_type",
            "Temporary exception acknowledgement must be a boolean.",
        );
    }
    if text.contains(INVALID_ENABLE_MEMORY_TYPE_MARKER) {
        return routes::validation(
            instance,
            "enable_durable_memory",
            "invalid_type",
            "Durable memory flag must be a boolean when present.",
        );
    }
    if text.contains(INVALID_INITIAL_BOTS_TYPE_MARKER) {
        return routes::validation(
            instance,
            "initial_bot_principal_ids",
            "invalid_type",
            "Initial bot principals must be an array of identifiers.",
        );
    }
    if text.contains(INVALID_REPLY_POLICY_TYPE_MARKER) {
        return routes::validation(
            instance,
            "reply_policy",
            "invalid_type",
            "Reply policy must be an object when present.",
        );
    }
    if text.contains(INVALID_LIMITS_TYPE_MARKER) {
        return routes::validation(
            instance,
            "execution_limits",
            "invalid_type",
            "Execution limits must be an object when present.",
        );
    }
    if text.contains(INVALID_RETAINED_IDS_TYPE_MARKER) {
        return routes::validation(
            instance,
            "retained_content_ids",
            "invalid_type",
            "Retained content identifiers must be an array of strings when present.",
        );
    }
    if text.contains(INVALID_MEMORY_SCOPE_TYPE_MARKER) {
        return routes::validation(
            instance,
            "retained_memory_scope",
            "invalid_type",
            "Retained memory scope must be a string when present.",
        );
    }
    if text.contains(INVALID_AUDIENCE_SCOPE_TYPE_MARKER) {
        return routes::validation(
            instance,
            "audience_scope",
            "invalid_type",
            "Audience scope must be a string when present.",
        );
    }
    if text.contains(INVALID_RETENTION_POLICY_TYPE_MARKER) {
        return routes::validation(
            instance,
            "retention_policy",
            "invalid_type",
            "Retention policy must be a string when present.",
        );
    }
    routes::validation(
        instance,
        "$body",
        "invalid_json",
        "A valid JSON request body is required.",
    )
}

// ============================================================================
// Strict non-null deserializers
// ============================================================================

fn deserialize_required_revision<'de, D>(deserializer: D) -> Result<ExpectedRevision, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_non_null_revision(deserializer)?
        .ok_or_else(|| serde::de::Error::custom(INVALID_REVISION_MARKER))
}

fn deserialize_non_null_policy_revision<'de, D>(
    deserializer: D,
) -> Result<Option<ExpectedRevision>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_non_null_revision(deserializer)
        .map_err(|_| serde::de::Error::custom(INVALID_POLICY_REVISION_MARKER))
}

fn deserialize_non_null_title<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_TITLE_TYPE_MARKER))
}

fn deserialize_non_null_idempotency_key<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_IDEMPOTENCY_KEY_TYPE_MARKER))
}

fn deserialize_non_null_ack<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    bool::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_ACK_TYPE_MARKER))
}

fn deserialize_non_null_enable_memory<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    bool::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_ENABLE_MEMORY_TYPE_MARKER))
}

fn deserialize_non_null_string_vec<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<String>::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_INITIAL_BOTS_TYPE_MARKER))
}

fn deserialize_non_null_retained_ids<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<String>::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_RETAINED_IDS_TYPE_MARKER))
}

fn deserialize_non_null_reply_policy<'de, D>(
    deserializer: D,
) -> Result<Option<RoomReplyPolicyRequest>, D::Error>
where
    D: Deserializer<'de>,
{
    RoomReplyPolicyRequest::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_REPLY_POLICY_TYPE_MARKER))
}

fn deserialize_non_null_limits<'de, D>(
    deserializer: D,
) -> Result<Option<RoomExecutionLimitsRequest>, D::Error>
where
    D: Deserializer<'de>,
{
    RoomExecutionLimitsRequest::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_LIMITS_TYPE_MARKER))
}

fn deserialize_non_null_memory_scope<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_MEMORY_SCOPE_TYPE_MARKER))
}

fn deserialize_non_null_audience_scope<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_AUDIENCE_SCOPE_TYPE_MARKER))
}

fn deserialize_non_null_retention_policy<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_RETENTION_POLICY_TYPE_MARKER))
}

fn deserialize_optional_nullable_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}
