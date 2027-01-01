//! Authenticated `/api/v1/rooms/{room_id}/messages` and
//! `/api/v1/rooms/{room_id}/messages/preview` HTTP endpoints
//! (`terminalq-02-rooms:T206`).
//!
//! Enforces `cookieAuth`, loopback `Host`/`Origin`, `Cache-Control: no-store`,
//! strict duplicate-key JSON rejection (HTTP `400`, never `422`), closed RFC 9457
//! `409 RoomConflictProblem` codes (`conflicting_idempotency_key`,
//! `stale_roster_revision`, `stale_policy_revision`, `budget_exceeded`,
//! `room_read_only`, `room_expired`), separate audience/responder previews,
//! display-filter invariance, one-level root/parent threading, and history
//! boundary enforcement.

#![forbid(unsafe_code)]

use crate::auth::AuthState;
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails, ProblemFieldError};
use crate::policy_guard::{
    AllowedOrigin, apply_no_store_headers, extract_client_supplied_principals,
    validate_request_host_and_origin,
};
use crate::rooms_lifecycle::room_conflict_response;
use crate::routes;
use crate::submission::{ExpectedRevision, deserialize_non_null_revision};
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::sync::Arc;
use terminalq_domain::addressing::{AddressingMode, AddressingSelection, ContributionId};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_store::messages::{
    CreateMessageCommand, ListMessagesQuery, MAX_MESSAGE_LIST_LIMIT, MessageStore,
    MessageStoreError, PreviewMessageCommand, is_valid_mention_handle,
};
use terminalq_store::room_lifecycle::{RoomConflictCode, is_contract_identifier};
use tokio::sync::Notify;

const ROOM_MESSAGES_PREVIEW_PATH: &str = "/api/v1/rooms/{room_id}/messages/preview";
const ROOM_MESSAGES_PATH: &str = "/api/v1/rooms/{room_id}/messages";

const FALLBACK_MESSAGES_INSTANCE: &str = "/api/v1/rooms/_/messages";
const FALLBACK_PREVIEW_INSTANCE: &str = "/api/v1/rooms/_/messages/preview";
const MAX_INSTANCE_BYTES: usize = 240;
const MAX_JSON_BODY_BYTES: usize = 64 * 1024;

const INVALID_ROSTER_REVISION_MARKER: &str =
    "expected_roster_revision must be a non-negative integer";
const INVALID_POLICY_REVISION_MARKER: &str =
    "expected_policy_revision must be a non-negative integer";
const INVALID_SELECTED_IDS_MARKER: &str = "selected_principal_ids must be an array of strings";
const INVALID_MENTION_HANDLES_MARKER: &str = "mention_handles must be an array of strings";
const INVALID_BROADCAST_CONFIRMED_MARKER: &str = "broadcast_confirmed must be a boolean";
const INVALID_DESK_CONVENED_MARKER: &str = "desk_convened must be a boolean";
const INVALID_HUMANS_ONLY_MARKER: &str = "humans_only must be a boolean";
const INVALID_DISPLAY_FILTER_MARKER: &str =
    "active_display_filter_principal_ids must be an array of strings";

/// Shared state for room message preview, creation and listing handlers.
#[derive(Clone)]
pub struct RoomsMessagesState {
    auth_states: Vec<AuthState>,
    store: MessageStore,
    scheduler_wakeup: Option<Arc<Notify>>,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl RoomsMessagesState {
    pub fn new(auth: AuthState, store: MessageStore) -> Self {
        Self {
            auth_states: vec![auth],
            store,
            scheduler_wakeup: None,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
        }
    }

    /// Attaches a scheduler wakeup signal notified whenever a new turn is queued.
    pub fn with_scheduler_wakeup(mut self, wakeup: Arc<Notify>) -> Self {
        self.scheduler_wakeup = Some(wakeup);
        self
    }

    fn wake_scheduler(&self) {
        if let Some(wakeup) = self.scheduler_wakeup.as_ref() {
            wakeup.notify_one();
        }
    }

    /// Registers an additional cookie-auth principal state for multi-principal tests.
    pub fn with_additional_auth(mut self, auth: AuthState) -> Self {
        self.auth_states.push(auth);
        self
    }

    /// Overrides the wall clock for deterministic expiry and timestamp tests.
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn store(&self) -> &MessageStore {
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

/// Builds the authenticated, loopback-guarded room messages router.
pub fn router(auth: AuthState, store: MessageStore) -> Router {
    router_with_state(RoomsMessagesState::new(auth, store))
}

/// Builds the room messages router from an explicit state handle.
pub fn router_with_state(state: RoomsMessagesState) -> Router {
    Router::new()
        .route(ROOM_MESSAGES_PREVIEW_PATH, post(preview_message))
        .route(ROOM_MESSAGES_PATH, get(list_messages).post(create_message))
        .layer(middleware::from_fn(enforce_messages_request_safety))
        .with_state(state)
}

// ============================================================================
// Wire request schemas (closed: `deny_unknown_fields`, strict non-null types)
// ============================================================================

/// Wire request matching `components.schemas.AddressingSelection`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddressingSelectionRequest {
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

/// Wire request matching `components.schemas.RoomMessagePreviewRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomMessagePreviewRequest {
    pub body: String,
    #[serde(default)]
    pub parent_contribution_id: Option<String>,
    pub addressing: AddressingSelectionRequest,
    #[serde(default, deserialize_with = "deserialize_non_null_display_filter")]
    pub active_display_filter_principal_ids: Option<Vec<String>>,
}

/// Wire request matching `components.schemas.RoomMessageCreateRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomMessageCreateRequest {
    pub body: String,
    #[serde(default)]
    pub parent_contribution_id: Option<String>,
    pub addressing: AddressingSelectionRequest,
    #[serde(default)]
    pub starter_id: Option<String>,
    #[serde(deserialize_with = "deserialize_required_roster_revision")]
    pub expected_roster_revision: ExpectedRevision,
    #[serde(deserialize_with = "deserialize_required_policy_revision")]
    pub expected_policy_revision: ExpectedRevision,
    pub idempotency_key: String,
}

// ============================================================================
// Middleware & handlers
// ============================================================================

async fn enforce_messages_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_messages_request_instance(request.uri().path());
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

async fn preview_message(
    State(state): State<RoomsMessagesState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_PREVIEW_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_messages_path(path, true) {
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
    let payload: RoomMessagePreviewRequest = match parse_strict_json_body(&instance, body) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };

    let addressing = match parse_addressing_selection(&instance, payload.addressing) {
        Ok(selection) => selection,
        Err(response) => return response,
    };
    let parent_contribution_id =
        match parse_optional_contribution_id(&instance, payload.parent_contribution_id) {
            Ok(parent) => parent,
            Err(response) => return response,
        };
    let display_filter = match parse_unique_principal_ids(
        &instance,
        "active_display_filter_principal_ids",
        payload
            .active_display_filter_principal_ids
            .unwrap_or_default(),
    ) {
        Ok(ids) => ids,
        Err(response) => return response,
    };

    let now = state.now_utc_string();
    match state
        .store
        .preview_message(PreviewMessageCommand {
            room_id,
            actor_principal_id: actor,
            body: payload.body,
            parent_contribution_id,
            addressing,
            active_display_filter_principal_ids: display_filter,
            now,
        })
        .await
    {
        Ok(preview) => routes::json_response(StatusCode::OK, preview),
        Err(error) => message_error_response(&instance, error, true),
    }
}

async fn create_message(
    State(state): State<RoomsMessagesState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_MESSAGES_INSTANCE)
    {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_messages_path(path, false) {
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
    let payload: RoomMessageCreateRequest = match parse_strict_json_body(&instance, body) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };

    let addressing = match parse_addressing_selection(&instance, payload.addressing) {
        Ok(selection) => selection,
        Err(response) => return response,
    };
    let parent_contribution_id =
        match parse_optional_contribution_id(&instance, payload.parent_contribution_id) {
            Ok(parent) => parent,
            Err(response) => return response,
        };
    if let Some(starter) = payload.starter_id.as_deref() {
        if !is_contract_identifier(starter) {
            return routes::validation(
                &instance,
                "starter_id",
                "invalid_identifier",
                "Starter identifier must match the contract identifier pattern.",
            );
        }
    }
    let idempotency_key = match IdempotencyKey::parse(&payload.idempotency_key) {
        Ok(key) => key,
        Err(_) => {
            return routes::validation(
                &instance,
                "idempotency_key",
                "invalid_idempotency_key",
                "Idempotency key must be 8 to 128 allowed ASCII characters.",
            );
        }
    };

    let now = state.now_utc_string();
    match state
        .store
        .create_message(CreateMessageCommand {
            room_id,
            actor_principal_id: actor,
            body: payload.body,
            parent_contribution_id,
            addressing,
            starter_id: payload.starter_id,
            expected_roster_revision: payload.expected_roster_revision.unmatchable_guard(),
            expected_policy_revision: payload.expected_policy_revision.unmatchable_guard(),
            idempotency_key,
            now,
        })
        .await
    {
        Ok(created) => {
            if created.turn.is_some() && !created.idempotent_replay {
                state.wake_scheduler();
            }
            routes::json_response(StatusCode::CREATED, created)
        }
        Err(error) => message_error_response(&instance, error, true),
    }
}

async fn list_messages(
    State(state): State<RoomsMessagesState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_MESSAGES_INSTANCE)
    {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_messages_path(path, false) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let ParsedListMessagesQuery {
        root_contribution_id,
        cursor,
        limit,
    } = match parse_list_messages_query(uri.query(), &instance) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let now = state.now_utc_string();
    match state
        .store
        .list_messages(ListMessagesQuery {
            room_id,
            actor_principal_id: actor,
            root_contribution_id,
            cursor,
            limit,
            now,
        })
        .await
    {
        Ok(list) => routes::json_response(StatusCode::OK, list),
        Err(error) => message_error_response(&instance, error, false),
    }
}

// ============================================================================
// Authentication, path/query/field validation & error mapping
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
fn parse_room_messages_path(
    path: Result<Path<String>, PathRejection>,
    is_preview: bool,
) -> Result<(RoomId, String), Response> {
    let fallback = if is_preview {
        FALLBACK_PREVIEW_INSTANCE
    } else {
        FALLBACK_MESSAGES_INSTANCE
    };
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
    let candidate = if is_preview {
        format!("/api/v1/rooms/{raw_room_id}/messages/preview")
    } else {
        format!("/api/v1/rooms/{raw_room_id}/messages")
    };
    let instance = safe_truncated_instance(candidate, fallback);
    Ok((room_id, instance))
}

#[allow(clippy::result_large_err)]
fn parse_addressing_selection(
    instance: &str,
    raw: AddressingSelectionRequest,
) -> Result<AddressingSelection, Response> {
    let mode = match raw.mode.as_str() {
        "default_policy" => AddressingMode::DefaultPolicy,
        "explicit_selection" => AddressingMode::ExplicitSelection,
        "broadcast" => AddressingMode::Broadcast,
        _ => {
            return Err(routes::validation(
                instance,
                "addressing.mode",
                "invalid_enum",
                "Addressing mode must be default_policy, explicit_selection or broadcast.",
            ));
        }
    };
    let selected_principal_ids = parse_unique_principal_ids(
        instance,
        "addressing.selected_principal_ids",
        raw.selected_principal_ids.unwrap_or_default(),
    )?;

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

    Ok(AddressingSelection {
        mode,
        selected_principal_ids,
        mention_handles,
        broadcast_confirmed: raw.broadcast_confirmed.unwrap_or(false),
        desk_convened: raw.desk_convened.unwrap_or(false),
        humans_only: raw.humans_only.unwrap_or(false),
    })
}

#[allow(clippy::result_large_err)]
fn parse_unique_principal_ids(
    instance: &str,
    field: &'static str,
    raw_ids: Vec<String>,
) -> Result<Vec<PrincipalId>, Response> {
    let mut out = Vec::with_capacity(raw_ids.len());
    let mut seen = BTreeSet::new();
    for raw_id in raw_ids {
        if !is_contract_identifier(&raw_id) {
            return Err(routes::validation(
                instance,
                field,
                "invalid_identifier",
                "Principal identifier must match the contract identifier pattern.",
            ));
        }
        let Ok(pid) = PrincipalId::parse(&raw_id) else {
            return Err(routes::validation(
                instance,
                field,
                "invalid_identifier",
                "Principal identifier must match the contract identifier pattern.",
            ));
        };
        if !seen.insert(raw_id) {
            return Err(routes::validation(
                instance,
                field,
                "duplicate_item",
                "Principal identifier list must not contain duplicates.",
            ));
        }
        out.push(pid);
    }
    Ok(out)
}

#[allow(clippy::result_large_err)]
fn parse_optional_contribution_id(
    instance: &str,
    raw: Option<String>,
) -> Result<Option<ContributionId>, Response> {
    let Some(raw_id) = raw else {
        return Ok(None);
    };
    if !is_contract_identifier(&raw_id) {
        return Err(routes::validation(
            instance,
            "parent_contribution_id",
            "invalid_identifier",
            "Parent contribution identifier must match the contract identifier pattern.",
        ));
    }
    ContributionId::parse(&raw_id).map(Some).map_err(|_| {
        routes::validation(
            instance,
            "parent_contribution_id",
            "invalid_identifier",
            "Parent contribution identifier must match the contract identifier pattern.",
        )
    })
}

struct ParsedListMessagesQuery {
    root_contribution_id: Option<ContributionId>,
    cursor: Option<String>,
    limit: Option<u32>,
}

#[allow(clippy::result_large_err)]
fn parse_list_messages_query(
    query: Option<&str>,
    instance: &str,
) -> Result<ParsedListMessagesQuery, Response> {
    let Some(raw_query) = query else {
        return Ok(ParsedListMessagesQuery {
            root_contribution_id: None,
            cursor: None,
            limit: None,
        });
    };
    if raw_query.is_empty() {
        return Ok(ParsedListMessagesQuery {
            root_contribution_id: None,
            cursor: None,
            limit: None,
        });
    }
    let mut root_id: Option<ContributionId> = None;
    let mut cursor: Option<String> = None;
    let mut limit: Option<u32> = None;

    for pair in raw_query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameter syntax is invalid.",
            ));
        };
        match key {
            "root_contribution_id" => {
                if root_id.is_some() {
                    return Err(routes::validation(
                        instance,
                        "root_contribution_id",
                        "duplicate_query_parameter",
                        "root_contribution_id query parameter must not be repeated.",
                    ));
                }
                if !is_contract_identifier(value) {
                    return Err(routes::validation(
                        instance,
                        "root_contribution_id",
                        "invalid_identifier",
                        "Root contribution identifier must match the contract identifier pattern.",
                    ));
                }
                let parsed = ContributionId::parse(value).map_err(|_| {
                    routes::validation(
                        instance,
                        "root_contribution_id",
                        "invalid_identifier",
                        "Root contribution identifier must match the contract identifier pattern.",
                    )
                })?;
                root_id = Some(parsed);
            }
            "cursor" => {
                if cursor.is_some() {
                    return Err(routes::validation(
                        instance,
                        "cursor",
                        "duplicate_query_parameter",
                        "cursor query parameter must not be repeated.",
                    ));
                }
                let valid_cursor = !value.is_empty()
                    && value.len() <= 128
                    && value.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'=' | b'-')
                    });
                if !valid_cursor {
                    return Err(routes::validation(
                        instance,
                        "cursor",
                        "invalid_cursor",
                        "Pagination cursor format is invalid.",
                    ));
                }
                cursor = Some(value.to_owned());
            }
            "limit" => {
                if limit.is_some() {
                    return Err(routes::validation(
                        instance,
                        "limit",
                        "duplicate_query_parameter",
                        "limit query parameter must not be repeated.",
                    ));
                }
                if value.is_empty()
                    || value.starts_with('0')
                    || !value.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(routes::validation(
                        instance,
                        "limit",
                        "invalid_integer",
                        "Message list limit must be an integer between 1 and 200.",
                    ));
                }
                let parsed = value
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| (1..=MAX_MESSAGE_LIST_LIMIT).contains(&n));
                let Some(valid_limit) = parsed else {
                    return Err(routes::validation(
                        instance,
                        "limit",
                        "out_of_range",
                        "Message list limit must be between 1 and 200.",
                    ));
                };
                limit = Some(valid_limit);
            }
            _ => {
                return Err(routes::validation(
                    instance,
                    "$query",
                    "not_allowed",
                    "Unsupported query parameter for this operation.",
                ));
            }
        }
    }

    Ok(ParsedListMessagesQuery {
        root_contribution_id: root_id,
        cursor,
        limit,
    })
}

fn safe_truncated_instance(candidate: String, fallback: &str) -> String {
    if candidate.len() <= MAX_INSTANCE_BYTES {
        candidate
    } else {
        fallback.to_owned()
    }
}

fn safe_messages_request_instance(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/api/v1/rooms/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() >= 2 && routes::parse_contract_room_id(parts[0]).is_ok() {
            match parts.as_slice() {
                [room, "messages"] => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{room}/messages"),
                        FALLBACK_MESSAGES_INSTANCE,
                    );
                }
                [room, "messages", "preview"] => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{room}/messages/preview"),
                        FALLBACK_PREVIEW_INSTANCE,
                    );
                }
                _ => {}
            }
        }
    }
    FALLBACK_MESSAGES_INSTANCE.to_owned()
}

fn message_error_response(
    instance: &str,
    error: MessageStoreError,
    allow_conflict_expired: bool,
) -> Response {
    match error {
        MessageStoreError::Validation(errors) => {
            let field_errors = errors
                .into_iter()
                .map(|err| ProblemFieldError::sanitized(err.field, err.code, err.message))
                .collect();
            ProblemDetails::validation(instance, field_errors).into_response()
        }
        MessageStoreError::Conflict { code } => room_conflict_response(code, instance),
        MessageStoreError::RoomExpired => {
            if allow_conflict_expired {
                room_conflict_response(RoomConflictCode::RoomExpired, instance)
            } else {
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
            }
        }
        MessageStoreError::Forbidden => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        MessageStoreError::RoomNotFound => {
            ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
        }
        MessageStoreError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        MessageStoreError::Storage(_) => ProblemDetails::unavailable(instance).into_response(),
        MessageStoreError::CorruptData(_) => routes::internal_problem(instance),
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
    if text.contains("unknown field") {
        return routes::validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    if text.contains(INVALID_ROSTER_REVISION_MARKER) {
        return routes::validation(
            instance,
            "expected_roster_revision",
            "invalid_type",
            "Expected roster revision must be a non-negative integer.",
        );
    }
    if text.contains(INVALID_POLICY_REVISION_MARKER) {
        return routes::validation(
            instance,
            "expected_policy_revision",
            "invalid_type",
            "Expected policy revision must be a non-negative integer.",
        );
    }
    if text.contains(INVALID_SELECTED_IDS_MARKER) {
        return routes::validation(
            instance,
            "addressing.selected_principal_ids",
            "invalid_type",
            "Selected recipients must be an array of identifiers.",
        );
    }
    if text.contains(INVALID_MENTION_HANDLES_MARKER) {
        return routes::validation(
            instance,
            "addressing.mention_handles",
            "invalid_type",
            "Mention handles must be an array of strings.",
        );
    }
    if text.contains(INVALID_BROADCAST_CONFIRMED_MARKER) {
        return routes::validation(
            instance,
            "addressing.broadcast_confirmed",
            "invalid_type",
            "Broadcast confirmation must be a boolean.",
        );
    }
    if text.contains(INVALID_DESK_CONVENED_MARKER) {
        return routes::validation(
            instance,
            "addressing.desk_convened",
            "invalid_type",
            "Desk convened flag must be a boolean.",
        );
    }
    if text.contains(INVALID_HUMANS_ONLY_MARKER) {
        return routes::validation(
            instance,
            "addressing.humans_only",
            "invalid_type",
            "Humans-only flag must be a boolean.",
        );
    }
    if text.contains(INVALID_DISPLAY_FILTER_MARKER) {
        return routes::validation(
            instance,
            "active_display_filter_principal_ids",
            "invalid_type",
            "Display filter principals must be an array of identifiers.",
        );
    }
    routes::validation(
        instance,
        "$body",
        "invalid_json",
        "A valid JSON request body is required.",
    )
}

fn deserialize_required_roster_revision<'de, D>(
    deserializer: D,
) -> Result<ExpectedRevision, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_non_null_revision(deserializer)
        .map_err(|_| serde::de::Error::custom(INVALID_ROSTER_REVISION_MARKER))?
        .ok_or_else(|| serde::de::Error::custom(INVALID_ROSTER_REVISION_MARKER))
}

fn deserialize_required_policy_revision<'de, D>(
    deserializer: D,
) -> Result<ExpectedRevision, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_non_null_revision(deserializer)
        .map_err(|_| serde::de::Error::custom(INVALID_POLICY_REVISION_MARKER))?
        .ok_or_else(|| serde::de::Error::custom(INVALID_POLICY_REVISION_MARKER))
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

fn deserialize_non_null_display_filter<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<String>::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_DISPLAY_FILTER_MARKER))
}
