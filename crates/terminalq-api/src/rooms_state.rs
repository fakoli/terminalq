//! Authenticated `/api/v1/rooms/{room_id}/read-state`,
//! `/api/v1/rooms/{room_id}/draft`, and `/api/v1/rooms/{room_id}/presence`
//! HTTP endpoints (`terminalq-02-rooms:T210`, R018, R019).
//!
//! Enforces `cookieAuth`, loopback `Host`/`Origin`, `Cache-Control: no-store`,
//! strict duplicate-key JSON rejection (HTTP `400`, never `422`), closed RFC 9457
//! `409 RoomConflictProblem` codes (`stale_revision`, `room_read_only`,
//! `room_expired`), per-user per-room monotonic read cursors with separated
//! history-bounded unread counters, private per-user drafts, and ephemeral
//! human presence strictly separated from server-authored bot availability.

#![forbid(unsafe_code)]

use crate::auth::AuthState;
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails, ProblemFieldError};
use crate::policy_guard::{
    AllowedOrigin, apply_no_store_headers, extract_client_supplied_principals,
    validate_request_host_and_origin,
};
use crate::rooms_lifecycle::room_conflict_response;
use crate::routes;
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::sync::Arc;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_store::room_lifecycle::{RoomConflictCode, is_contract_identifier};
use terminalq_store::user_room_state::{
    AddressingSelectionRecord, DeleteDraftCommand, GetDraftQuery, GetPresenceQuery,
    GetReadStateQuery, HumanPresenceStatus, MAX_DRAFT_BODY_CHARS, ReadingPositionPatch,
    UpdatePresenceCommand, UpdateReadStateCommand, UpsertDraftCommand, UserRoomStateError,
    UserRoomStateStore, is_valid_mention_handle,
};

const ROOM_READ_STATE_PATH: &str = "/api/v1/rooms/{room_id}/read-state";
const ROOM_DRAFT_PATH: &str = "/api/v1/rooms/{room_id}/draft";
const ROOM_PRESENCE_PATH: &str = "/api/v1/rooms/{room_id}/presence";

const FALLBACK_READ_STATE_INSTANCE: &str = "/api/v1/rooms/_/read-state";
const FALLBACK_DRAFT_INSTANCE: &str = "/api/v1/rooms/_/draft";
const FALLBACK_PRESENCE_INSTANCE: &str = "/api/v1/rooms/_/presence";
const MAX_INSTANCE_BYTES: usize = 240;
const MAX_JSON_BODY_BYTES: usize = 64 * 1024;

const INVALID_MARK_ALL_READ_MARKER: &str = "mark_all_read must be a non-null boolean";
const INVALID_EXPECTED_REVISION_MARKER: &str = "expected_revision must be a non-negative integer";
const INVALID_SELECTED_IDS_MARKER: &str = "selected_principal_ids must be a non-null array";
const INVALID_MENTION_HANDLES_MARKER: &str = "mention_handles must be a non-null array";
const INVALID_BROADCAST_CONFIRMED_MARKER: &str = "broadcast_confirmed must be a non-null boolean";
const INVALID_DESK_CONVENED_MARKER: &str = "desk_convened must be a non-null boolean";
const INVALID_HUMANS_ONLY_MARKER: &str = "humans_only must be a non-null boolean";

/// Shared state for per-user room read-state, draft and ephemeral presence handlers.
#[derive(Clone)]
pub struct RoomsStateRouterState {
    auth_states: Vec<AuthState>,
    store: UserRoomStateStore,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl RoomsStateRouterState {
    pub fn new(auth: AuthState, store: UserRoomStateStore) -> Self {
        Self {
            auth_states: vec![auth],
            store,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
        }
    }

    /// Registers an additional cookie-auth principal state for multi-principal tests.
    pub fn with_additional_auth(mut self, auth: AuthState) -> Self {
        self.auth_states.push(auth);
        self
    }

    /// Overrides the wall clock for deterministic expiry, TTL and timestamp tests.
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn store(&self) -> &UserRoomStateStore {
        &self.store
    }

    pub fn now_utc_string(&self) -> String {
        (self.clock)().to_rfc3339_opts(SecondsFormat::Secs, true)
    }

    /// Authenticates an incoming request's `tq_session` cookie and rejects
    /// client-supplied principal spoofing headers with HTTP `403`.
    #[allow(clippy::result_large_err)]
    pub fn authenticate_headers(
        &self,
        headers: &HeaderMap,
        instance: &str,
    ) -> Result<PrincipalId, Response> {
        authenticate_caller(&self.auth_states, headers, instance)
    }
}

/// Builds the authenticated, loopback-guarded room read-state, draft and presence router.
pub fn router(auth: AuthState, store: UserRoomStateStore) -> Router {
    router_with_state(RoomsStateRouterState::new(auth, store))
}

/// Builds the room read-state, draft and presence router from an explicit state handle.
pub fn router_with_state(state: RoomsStateRouterState) -> Router {
    Router::new()
        .route(
            ROOM_READ_STATE_PATH,
            get(get_read_state).put(update_read_state),
        )
        .route(
            ROOM_DRAFT_PATH,
            get(get_draft).put(upsert_draft).delete(delete_draft),
        )
        .route(ROOM_PRESENCE_PATH, get(get_presence).put(update_presence))
        .layer(middleware::from_fn(enforce_rooms_state_request_safety))
        .with_state(state)
}

// ============================================================================
// Wire request schemas (closed: `deny_unknown_fields`, strict non-null types)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum OptionalNullableString {
    #[default]
    Missing,
    Null,
    Value(String),
}

impl<'de> Deserialize<'de> for OptionalNullableString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::<String>::deserialize(deserializer).map(|opt| match opt {
            Some(value) => Self::Value(value),
            None => Self::Null,
        })
    }
}

/// Wire request matching `components.schemas.RoomReadStateUpdateRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomReadStateUpdateRequest {
    pub last_read_seq: u64,
    #[serde(default)]
    reading_position_contribution_id: OptionalNullableString,
    #[serde(default, deserialize_with = "deserialize_non_null_bool")]
    pub mark_all_read: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_u64")]
    pub expected_revision: Option<u64>,
}

/// Wire request matching `components.schemas.AddressingSelection`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftAddressingRequest {
    pub mode: String,
    #[serde(default, deserialize_with = "deserialize_non_null_selected_ids")]
    pub selected_principal_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_mention_handles")]
    pub mention_handles: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_broadcast_confirmed")]
    pub broadcast_confirmed: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_desk_convened")]
    pub desk_convened: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_humans_only")]
    pub humans_only: Option<bool>,
}

/// Wire request matching `components.schemas.RoomDraftUpsertRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomDraftUpsertRequest {
    pub body: String,
    #[serde(default)]
    pub parent_contribution_id: Option<String>,
    pub addressing: DraftAddressingRequest,
    #[serde(default)]
    pub starter_id: Option<String>,
}

/// Wire request matching `components.schemas.RoomPresenceUpdateRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomPresenceUpdateRequest {
    pub status: String,
    pub typing: bool,
}

// ============================================================================
// Middleware & handlers
// ============================================================================

async fn enforce_rooms_state_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_rooms_state_request_instance(request.uri().path());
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

async fn get_read_state(
    State(state): State<RoomsStateRouterState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor =
        match authenticate_caller(&state.auth_states, &headers, FALLBACK_READ_STATE_INSTANCE) {
            Ok(actor) => actor,
            Err(response) => return response,
        };
    let (room_id, instance) =
        match parse_room_path(path, "read-state", FALLBACK_READ_STATE_INSTANCE) {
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
    match state
        .store
        .get_read_state(GetReadStateQuery {
            room_id,
            actor_principal_id: actor,
            now,
        })
        .await
    {
        Ok(read_state) => routes::json_response(StatusCode::OK, read_state),
        Err(error) => user_room_state_error_response(&instance, error, false),
    }
}

async fn update_read_state(
    State(state): State<RoomsStateRouterState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor =
        match authenticate_caller(&state.auth_states, &headers, FALLBACK_READ_STATE_INSTANCE) {
            Ok(actor) => actor,
            Err(response) => return response,
        };
    let (room_id, instance) =
        match parse_room_path(path, "read-state", FALLBACK_READ_STATE_INSTANCE) {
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
    let payload: RoomReadStateUpdateRequest = match parse_strict_json_body(&instance, body) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };

    let reading_position = match payload.reading_position_contribution_id {
        OptionalNullableString::Missing => ReadingPositionPatch::Unchanged,
        OptionalNullableString::Null => ReadingPositionPatch::Clear,
        OptionalNullableString::Value(contrib_id) => {
            if !is_contract_identifier(&contrib_id) {
                return routes::validation(
                    &instance,
                    "reading_position_contribution_id",
                    "invalid_identifier",
                    "Reading position contribution identifier must match the contract identifier pattern.",
                );
            }
            ReadingPositionPatch::Set(contrib_id)
        }
    };

    let now = state.now_utc_string();
    match state
        .store
        .update_read_state(UpdateReadStateCommand {
            room_id,
            actor_principal_id: actor,
            last_read_seq: payload.last_read_seq,
            reading_position,
            mark_all_read: payload.mark_all_read.unwrap_or(false),
            expected_revision: payload.expected_revision,
            now,
        })
        .await
    {
        Ok(read_state) => routes::json_response(StatusCode::OK, read_state),
        Err(error) => user_room_state_error_response(&instance, error, true),
    }
}

async fn get_draft(
    State(state): State<RoomsStateRouterState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_DRAFT_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, "draft", FALLBACK_DRAFT_INSTANCE) {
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
    match state
        .store
        .get_draft(GetDraftQuery {
            room_id,
            actor_principal_id: actor,
            now,
        })
        .await
    {
        Ok(draft_response) => routes::json_response(StatusCode::OK, draft_response),
        Err(error) => user_room_state_error_response(&instance, error, false),
    }
}

async fn upsert_draft(
    State(state): State<RoomsStateRouterState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_DRAFT_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, "draft", FALLBACK_DRAFT_INSTANCE) {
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
    let payload: RoomDraftUpsertRequest = match parse_strict_json_body(&instance, body) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };

    if payload.body.chars().count() > MAX_DRAFT_BODY_CHARS || payload.body.contains('\0') {
        return routes::validation(
            &instance,
            "body",
            "invalid_length",
            "Draft body must be at most 8000 characters without NUL bytes.",
        );
    }
    if let Some(ref parent_id) = payload.parent_contribution_id {
        if !is_contract_identifier(parent_id) {
            return routes::validation(
                &instance,
                "parent_contribution_id",
                "invalid_identifier",
                "Parent contribution identifier must match the contract identifier pattern.",
            );
        }
    }
    if let Some(ref starter_id) = payload.starter_id {
        if !is_contract_identifier(starter_id) {
            return routes::validation(
                &instance,
                "starter_id",
                "invalid_identifier",
                "Starter identifier must match the contract identifier pattern.",
            );
        }
    }

    let addressing = match parse_draft_addressing(&instance, payload.addressing) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };

    let now = state.now_utc_string();
    match state
        .store
        .upsert_draft(UpsertDraftCommand {
            room_id,
            actor_principal_id: actor,
            body: payload.body,
            parent_contribution_id: payload.parent_contribution_id,
            addressing,
            starter_id: payload.starter_id,
            now,
        })
        .await
    {
        Ok(saved) => routes::json_response(StatusCode::OK, saved),
        Err(error) => user_room_state_error_response(&instance, error, true),
    }
}

async fn delete_draft(
    State(state): State<RoomsStateRouterState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_DRAFT_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, "draft", FALLBACK_DRAFT_INSTANCE) {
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
    match state
        .store
        .delete_draft(DeleteDraftCommand {
            room_id,
            actor_principal_id: actor,
            now,
        })
        .await
    {
        Ok(result) => routes::json_response(StatusCode::OK, result),
        Err(error) => user_room_state_error_response(&instance, error, true),
    }
}

async fn get_presence(
    State(state): State<RoomsStateRouterState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_PRESENCE_INSTANCE)
    {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, "presence", FALLBACK_PRESENCE_INSTANCE) {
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
    match state
        .store
        .get_presence(GetPresenceQuery {
            room_id,
            actor_principal_id: actor,
            now,
        })
        .await
    {
        Ok(snapshot) => routes::json_response(StatusCode::OK, snapshot),
        Err(error) => user_room_state_error_response(&instance, error, false),
    }
}

async fn update_presence(
    State(state): State<RoomsStateRouterState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_PRESENCE_INSTANCE)
    {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, "presence", FALLBACK_PRESENCE_INSTANCE) {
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
    let payload: RoomPresenceUpdateRequest = match parse_strict_json_body(&instance, body) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };

    let Some(status) = HumanPresenceStatus::parse(&payload.status) else {
        return routes::validation(
            &instance,
            "status",
            "invalid_enum",
            "Human presence status must be online or away.",
        );
    };

    let now = state.now_utc_string();
    match state
        .store
        .update_presence(UpdatePresenceCommand {
            room_id,
            actor_principal_id: actor,
            status,
            typing: payload.typing,
            now,
        })
        .await
    {
        Ok(snapshot) => routes::json_response(StatusCode::OK, snapshot),
        Err(error) => user_room_state_error_response(&instance, error, true),
    }
}

// ============================================================================
// Authentication, path/field validation & error mapping
// ============================================================================

#[allow(clippy::result_large_err)]
fn authenticate_caller(
    auth_states: &[AuthState],
    headers: &HeaderMap,
    instance: &str,
) -> Result<PrincipalId, Response> {
    if !extract_client_supplied_principals(headers).is_empty() {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }
    for auth in auth_states {
        if let Some(session) = routes::authenticated_session(auth, headers) {
            if let Ok(pid) = PrincipalId::parse(session.principal.principal_id) {
                return Ok(pid);
            }
        }
    }
    Err(ProblemDetails::unauthorized(instance).into_response())
}

#[allow(clippy::result_large_err)]
fn parse_room_path(
    path: Result<Path<String>, PathRejection>,
    suffix: &str,
    fallback: &str,
) -> Result<(RoomId, String), Response> {
    let Ok(Path(raw_room_id)) = path else {
        return Err(routes::validation(
            fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    let Ok(room_id) = routes::parse_contract_room_id(&raw_room_id) else {
        return Err(routes::validation(
            fallback,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    let candidate = format!("/api/v1/rooms/{raw_room_id}/{suffix}");
    let instance = safe_truncated_instance(candidate, fallback);
    Ok((room_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_draft_addressing(
    instance: &str,
    raw: DraftAddressingRequest,
) -> Result<AddressingSelectionRecord, Response> {
    if !matches!(
        raw.mode.as_str(),
        "default_policy" | "explicit_selection" | "broadcast"
    ) {
        return Err(routes::validation(
            instance,
            "addressing.mode",
            "invalid_enum",
            "Addressing mode must be default_policy, explicit_selection or broadcast.",
        ));
    }

    let selected_principal_ids = raw.selected_principal_ids.unwrap_or_default();
    let mut seen_ids = BTreeSet::new();
    for raw_id in &selected_principal_ids {
        if !is_contract_identifier(raw_id) {
            return Err(routes::validation(
                instance,
                "addressing.selected_principal_ids",
                "invalid_identifier",
                "Selected principal identifier must match the contract identifier pattern.",
            ));
        }
        if !seen_ids.insert(raw_id.as_str()) {
            return Err(routes::validation(
                instance,
                "addressing.selected_principal_ids",
                "duplicate_item",
                "Selected principal identifiers must not contain duplicates.",
            ));
        }
    }

    let mention_handles = raw.mention_handles.unwrap_or_default();
    let mut seen_handles = BTreeSet::new();
    for handle in &mention_handles {
        if !is_valid_mention_handle(handle) {
            return Err(routes::validation(
                instance,
                "addressing.mention_handles",
                "invalid_handle",
                "Mention handles must start with @ followed by valid handle characters.",
            ));
        }
        if !seen_handles.insert(handle.as_str()) {
            return Err(routes::validation(
                instance,
                "addressing.mention_handles",
                "duplicate_item",
                "Mention handles list must not contain duplicates.",
            ));
        }
    }

    Ok(AddressingSelectionRecord {
        mode: raw.mode,
        selected_principal_ids,
        mention_handles,
        broadcast_confirmed: raw.broadcast_confirmed.unwrap_or(false),
        desk_convened: raw.desk_convened.unwrap_or(false),
        humans_only: raw.humans_only.unwrap_or(false),
    })
}

fn safe_truncated_instance(candidate: String, fallback: &str) -> String {
    if candidate.len() <= MAX_INSTANCE_BYTES {
        candidate
    } else {
        fallback.to_owned()
    }
}

fn safe_rooms_state_request_instance(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/api/v1/rooms/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 2 && routes::parse_contract_room_id(parts[0]).is_ok() {
            match parts[1] {
                "read-state" => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{}/read-state", parts[0]),
                        FALLBACK_READ_STATE_INSTANCE,
                    );
                }
                "draft" => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{}/draft", parts[0]),
                        FALLBACK_DRAFT_INSTANCE,
                    );
                }
                "presence" => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{}/presence", parts[0]),
                        FALLBACK_PRESENCE_INSTANCE,
                    );
                }
                _ => {}
            }
        }
    }
    FALLBACK_READ_STATE_INSTANCE.to_owned()
}

fn user_room_state_error_response(
    instance: &str,
    error: UserRoomStateError,
    allow_conflict_expired: bool,
) -> Response {
    match error {
        UserRoomStateError::Validation(errors) => {
            let field_errors = errors
                .into_iter()
                .map(|err| ProblemFieldError::sanitized(err.field, err.code, err.message))
                .collect();
            ProblemDetails::validation(instance, field_errors).into_response()
        }
        UserRoomStateError::Conflict { code } => room_conflict_response(code, instance),
        UserRoomStateError::RoomExpired => {
            if allow_conflict_expired {
                room_conflict_response(RoomConflictCode::RoomExpired, instance)
            } else {
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
            }
        }
        UserRoomStateError::Forbidden => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        UserRoomStateError::RoomNotFound => {
            ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
        }
        UserRoomStateError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        UserRoomStateError::Storage(_) => ProblemDetails::unavailable(instance).into_response(),
        UserRoomStateError::CorruptData(_) => routes::internal_problem(instance),
    }
}

// ============================================================================
// Strict duplicate-key JSON parser & non-null deserializers (HTTP 400, never 422)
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
    serde_json::from_slice::<T>(&bytes).map_err(|error| serde_error_problem(instance, &error))
}

fn serde_error_problem(instance: &str, error: &serde_json::Error) -> Response {
    let text = error.to_string();
    if text.contains(INVALID_MARK_ALL_READ_MARKER) {
        return routes::validation(
            instance,
            "mark_all_read",
            "invalid_type",
            "mark_all_read must be a non-null boolean when provided.",
        );
    }
    if text.contains(INVALID_EXPECTED_REVISION_MARKER) {
        return routes::validation(
            instance,
            "expected_revision",
            "invalid_type",
            "expected_revision must be a non-negative integer when provided.",
        );
    }
    if text.contains(INVALID_SELECTED_IDS_MARKER) {
        return routes::validation(
            instance,
            "addressing.selected_principal_ids",
            "invalid_type",
            "selected_principal_ids must be a non-null array when provided.",
        );
    }
    if text.contains(INVALID_MENTION_HANDLES_MARKER) {
        return routes::validation(
            instance,
            "addressing.mention_handles",
            "invalid_type",
            "mention_handles must be a non-null array when provided.",
        );
    }
    if text.contains(INVALID_BROADCAST_CONFIRMED_MARKER) {
        return routes::validation(
            instance,
            "addressing.broadcast_confirmed",
            "invalid_type",
            "broadcast_confirmed must be a non-null boolean when provided.",
        );
    }
    if text.contains(INVALID_DESK_CONVENED_MARKER) {
        return routes::validation(
            instance,
            "addressing.desk_convened",
            "invalid_type",
            "desk_convened must be a non-null boolean when provided.",
        );
    }
    if text.contains(INVALID_HUMANS_ONLY_MARKER) {
        return routes::validation(
            instance,
            "addressing.humans_only",
            "invalid_type",
            "humans_only must be a non-null boolean when provided.",
        );
    }
    routes::validation(
        instance,
        "$body",
        "invalid_json",
        "A valid JSON request body is required.",
    )
}

fn deserialize_non_null_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    bool::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_MARK_ALL_READ_MARKER))
}

fn deserialize_non_null_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    u64::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_EXPECTED_REVISION_MARKER))
}

fn deserialize_non_null_selected_ids<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<String>::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_SELECTED_IDS_MARKER))
}

fn deserialize_non_null_mention_handles<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<String>::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_MENTION_HANDLES_MARKER))
}

fn deserialize_non_null_broadcast_confirmed<'de, D>(
    deserializer: D,
) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    bool::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_BROADCAST_CONFIRMED_MARKER))
}

fn deserialize_non_null_desk_convened<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    bool::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_DESK_CONVENED_MARKER))
}

fn deserialize_non_null_humans_only<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    bool::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_HUMANS_ONLY_MARKER))
}
