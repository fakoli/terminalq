//! Authenticated `/api/v1/rooms/{room_id}/search`,
//! `/api/v1/rooms/{room_id}/pins`, and `/api/v1/rooms/{room_id}/pins/{pin_id}`
//! HTTP endpoints (`terminalq-02-rooms:T209`, D009, D010).
//!
//! Enforces `cookieAuth`, loopback `Host`/`Origin`, `Cache-Control: no-store`,
//! strict duplicate-key JSON rejection (HTTP `400`, never `422`), closed RFC 9457
//! `409 RoomConflictProblem` codes (`conflicting_idempotency_key`,
//! `room_read_only`, `room_expired`), history-bounded FTS5 search without leaked
//! snippets or counts, personal pin privacy, and owner-only shared room pin
//! curation with atomic `pin.updated` events.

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
use axum::routing::{delete, get};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_store::room_lifecycle::{RoomConflictCode, is_contract_identifier};
use terminalq_store::search_pins::{
    CreatePinCommand, DeletePinCommand, ListPinsQuery, MAX_BOT_NAME_FILTER_CHARS, MAX_SEARCH_LIMIT,
    MAX_SEARCH_QUERY_CHARS, RoomPinScope, RoomPinTargetKind, RoomSearchQuery, SearchPinsError,
    SearchPinsStore,
};

const ROOM_SEARCH_PATH: &str = "/api/v1/rooms/{room_id}/search";
const ROOM_PINS_PATH: &str = "/api/v1/rooms/{room_id}/pins";
const ROOM_PIN_DELETE_PATH: &str = "/api/v1/rooms/{room_id}/pins/{pin_id}";

const FALLBACK_SEARCH_INSTANCE: &str = "/api/v1/rooms/_/search";
const FALLBACK_PINS_INSTANCE: &str = "/api/v1/rooms/_/pins";
const MAX_INSTANCE_BYTES: usize = 240;
const MAX_JSON_BODY_BYTES: usize = 64 * 1024;

const INVALID_IDEMPOTENCY_KEY_MARKER: &str = "idempotency_key must be a non-null string";

/// Shared state for room search and pin handlers.
#[derive(Clone)]
pub struct RoomsSearchPinsState {
    auth_states: Vec<AuthState>,
    store: SearchPinsStore,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl RoomsSearchPinsState {
    pub fn new(auth: AuthState, store: SearchPinsStore) -> Self {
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

    /// Overrides the wall clock for deterministic expiry and timestamp tests.
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn store(&self) -> &SearchPinsStore {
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

/// Builds the authenticated, loopback-guarded room search and pins router.
pub fn router(auth: AuthState, store: SearchPinsStore) -> Router {
    router_with_state(RoomsSearchPinsState::new(auth, store))
}

/// Builds the room search and pins router from an explicit state handle.
pub fn router_with_state(state: RoomsSearchPinsState) -> Router {
    Router::new()
        .route(ROOM_SEARCH_PATH, get(search_room))
        .route(ROOM_PINS_PATH, get(list_pins).post(create_pin))
        .route(ROOM_PIN_DELETE_PATH, delete(delete_pin))
        .layer(middleware::from_fn(enforce_search_pins_request_safety))
        .with_state(state)
}

// ============================================================================
// Wire request schemas (closed: `deny_unknown_fields`, strict non-null types)
// ============================================================================

/// Wire request matching `components.schemas.RoomPinCreateRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomPinCreateRequest {
    pub scope: String,
    pub target_kind: String,
    pub target_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_idempotency_key")]
    pub idempotency_key: Option<String>,
}

// ============================================================================
// Middleware & handlers
// ============================================================================

async fn enforce_search_pins_request_safety(request: Request, next: Next) -> Response {
    let instance = safe_search_pins_request_instance(request.uri().path());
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

async fn search_room(
    State(state): State<RoomsSearchPinsState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_SEARCH_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, "search", FALLBACK_SEARCH_INSTANCE) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let ParsedSearchQuery {
        q,
        bot_name,
        from_utc,
        to_utc,
        cursor,
        limit,
    } = match parse_search_query(uri.query(), &instance) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };

    let now = state.now_utc_string();
    match state
        .store
        .search_room(RoomSearchQuery {
            room_id,
            actor_principal_id: actor,
            query: q,
            bot_name,
            from_utc,
            to_utc,
            cursor,
            limit,
            now,
        })
        .await
    {
        Ok(result) => routes::json_response(StatusCode::OK, result),
        Err(error) => search_pins_error_response(&instance, error, false),
    }
}

async fn list_pins(
    State(state): State<RoomsSearchPinsState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_PINS_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, "pins", FALLBACK_PINS_INSTANCE) {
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
        .list_pins(ListPinsQuery {
            room_id,
            actor_principal_id: actor,
            now,
        })
        .await
    {
        Ok(list) => routes::json_response(StatusCode::OK, list),
        Err(error) => search_pins_error_response(&instance, error, false),
    }
}

async fn create_pin(
    State(state): State<RoomsSearchPinsState>,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_PINS_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, instance) = match parse_room_path(path, "pins", FALLBACK_PINS_INSTANCE) {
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
    let payload: RoomPinCreateRequest = match parse_strict_json_body(&instance, body) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };

    let Some(scope) = RoomPinScope::parse(&payload.scope) else {
        return routes::validation(
            &instance,
            "scope",
            "invalid_enum",
            "Pin scope must be personal or room.",
        );
    };
    let Some(target_kind) = RoomPinTargetKind::parse(&payload.target_kind) else {
        return routes::validation(
            &instance,
            "target_kind",
            "invalid_enum",
            "Pin target_kind must be contribution or artifact.",
        );
    };
    if !is_contract_identifier(&payload.target_id) {
        return routes::validation(
            &instance,
            "target_id",
            "invalid_identifier",
            "Target identifier must match the contract identifier pattern.",
        );
    }
    let idempotency_key = match payload.idempotency_key {
        Some(raw_key) => match IdempotencyKey::parse(&raw_key) {
            Ok(key) => Some(key),
            Err(_) => {
                return routes::validation(
                    &instance,
                    "idempotency_key",
                    "invalid_idempotency_key",
                    "Idempotency key must be 8 to 128 allowed ASCII characters.",
                );
            }
        },
        None => None,
    };

    let now = state.now_utc_string();
    match state
        .store
        .create_pin(CreatePinCommand {
            room_id,
            actor_principal_id: actor,
            scope,
            target_kind,
            target_id: payload.target_id,
            label: payload.label,
            idempotency_key,
            now,
        })
        .await
    {
        Ok(pin) => routes::json_response(StatusCode::CREATED, pin),
        Err(error) => search_pins_error_response(&instance, error, true),
    }
}

async fn delete_pin(
    State(state): State<RoomsSearchPinsState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let actor = match authenticate_caller(&state.auth_states, &headers, FALLBACK_PINS_INSTANCE) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let (room_id, pin_id, instance) = match parse_room_pin_delete_path(path) {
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
        .delete_pin(DeletePinCommand {
            room_id,
            actor_principal_id: actor,
            pin_id,
            now,
        })
        .await
    {
        Ok(deleted) => routes::json_response(StatusCode::OK, deleted),
        Err(error) => search_pins_error_response(&instance, error, true),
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
fn parse_room_pin_delete_path(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(RoomId, String, String), Response> {
    let Ok(Path((raw_room_id, raw_pin_id))) = path else {
        return Err(routes::validation(
            FALLBACK_PINS_INSTANCE,
            "room_id",
            "invalid_identifier",
            "Room or pin identifier is invalid.",
        ));
    };
    let Ok(room_id) = routes::parse_contract_room_id(&raw_room_id) else {
        return Err(routes::validation(
            FALLBACK_PINS_INSTANCE,
            "room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ));
    };
    let room_pins_instance = safe_truncated_instance(
        format!("/api/v1/rooms/{raw_room_id}/pins"),
        FALLBACK_PINS_INSTANCE,
    );
    if !is_contract_identifier(&raw_pin_id) {
        return Err(routes::validation(
            &room_pins_instance,
            "pin_id",
            "invalid_identifier",
            "Pin identifier must match the contract identifier pattern.",
        ));
    }
    let instance = safe_truncated_instance(
        format!("/api/v1/rooms/{raw_room_id}/pins/{raw_pin_id}"),
        &room_pins_instance,
    );
    Ok((room_id, raw_pin_id, instance))
}

struct ParsedSearchQuery {
    q: String,
    bot_name: Option<String>,
    from_utc: Option<String>,
    to_utc: Option<String>,
    cursor: Option<String>,
    limit: Option<u32>,
}

#[allow(clippy::result_large_err)]
fn parse_search_query(query: Option<&str>, instance: &str) -> Result<ParsedSearchQuery, Response> {
    let Some(raw_query) = query.filter(|q| !q.is_empty()) else {
        return Err(routes::validation(
            instance,
            "q",
            "required",
            "Search query parameter q is required.",
        ));
    };

    let mut q: Option<String> = None;
    let mut bot_name: Option<String> = None;
    let mut from_utc: Option<String> = None;
    let mut to_utc: Option<String> = None;
    let mut cursor: Option<String> = None;
    let mut limit: Option<u32> = None;

    for pair in raw_query.split('&') {
        let Some((key, raw_value)) = pair.split_once('=') else {
            return Err(routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameter syntax is invalid.",
            ));
        };
        let value = percent_decode_query_value(raw_value).ok_or_else(|| {
            routes::validation(
                instance,
                "$query",
                "invalid_query",
                "Query parameter percent-encoding is invalid.",
            )
        })?;
        match key {
            "q" => {
                if q.is_some() {
                    return Err(routes::validation(
                        instance,
                        "q",
                        "duplicate_query_parameter",
                        "q query parameter must not be repeated.",
                    ));
                }
                let chars = value.trim().chars().count();
                if chars == 0 || chars > MAX_SEARCH_QUERY_CHARS {
                    return Err(routes::validation(
                        instance,
                        "q",
                        "invalid_length",
                        "Search query must be non-blank and at most 200 characters.",
                    ));
                }
                q = Some(value);
            }
            "bot_name" => {
                if bot_name.is_some() {
                    return Err(routes::validation(
                        instance,
                        "bot_name",
                        "duplicate_query_parameter",
                        "bot_name query parameter must not be repeated.",
                    ));
                }
                let chars = value.trim().chars().count();
                if chars == 0 || chars > MAX_BOT_NAME_FILTER_CHARS {
                    return Err(routes::validation(
                        instance,
                        "bot_name",
                        "invalid_length",
                        "Bot name filter must be non-blank and at most 120 characters.",
                    ));
                }
                bot_name = Some(value);
            }
            "from_utc" => {
                if from_utc.is_some() {
                    return Err(routes::validation(
                        instance,
                        "from_utc",
                        "duplicate_query_parameter",
                        "from_utc query parameter must not be repeated.",
                    ));
                }
                from_utc = Some(value);
            }
            "to_utc" => {
                if to_utc.is_some() {
                    return Err(routes::validation(
                        instance,
                        "to_utc",
                        "duplicate_query_parameter",
                        "to_utc query parameter must not be repeated.",
                    ));
                }
                to_utc = Some(value);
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
                        "Search pagination cursor format is invalid.",
                    ));
                }
                cursor = Some(value);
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
                        "Search limit must be an integer between 1 and 100.",
                    ));
                }
                let parsed = value
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| (1..=MAX_SEARCH_LIMIT).contains(&n));
                let Some(valid_limit) = parsed else {
                    return Err(routes::validation(
                        instance,
                        "limit",
                        "out_of_range",
                        "Search limit must be between 1 and 100.",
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

    let Some(q) = q else {
        return Err(routes::validation(
            instance,
            "q",
            "required",
            "Search query parameter q is required.",
        ));
    };

    Ok(ParsedSearchQuery {
        q,
        bot_name,
        from_utc,
        to_utc,
        cursor,
        limit,
    })
}

fn percent_decode_query_value(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'+' => {
                out.push(b' ');
                idx += 1;
            }
            b'%' => {
                if idx + 2 >= bytes.len() {
                    return None;
                }
                let hi = from_hex_digit(bytes[idx + 1])?;
                let lo = from_hex_digit(bytes[idx + 2])?;
                out.push((hi << 4) | lo);
                idx += 3;
            }
            b => {
                out.push(b);
                idx += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

const fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn safe_truncated_instance(candidate: String, fallback: &str) -> String {
    if candidate.len() <= MAX_INSTANCE_BYTES {
        candidate
    } else {
        fallback.to_owned()
    }
}

fn safe_search_pins_request_instance(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/api/v1/rooms/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() >= 2 && routes::parse_contract_room_id(parts[0]).is_ok() {
            match parts.as_slice() {
                [room, "search"] => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{room}/search"),
                        FALLBACK_SEARCH_INSTANCE,
                    );
                }
                [room, "pins"] => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{room}/pins"),
                        FALLBACK_PINS_INSTANCE,
                    );
                }
                [room, "pins", pin] if is_contract_identifier(pin) => {
                    return safe_truncated_instance(
                        format!("/api/v1/rooms/{room}/pins/{pin}"),
                        FALLBACK_PINS_INSTANCE,
                    );
                }
                _ => {}
            }
        }
    }
    FALLBACK_SEARCH_INSTANCE.to_owned()
}

fn search_pins_error_response(
    instance: &str,
    error: SearchPinsError,
    allow_conflict_expired: bool,
) -> Response {
    match error {
        SearchPinsError::Validation(errors) => {
            let field_errors = errors
                .into_iter()
                .map(|err| ProblemFieldError::sanitized(err.field, err.code, err.message))
                .collect();
            ProblemDetails::validation(instance, field_errors).into_response()
        }
        SearchPinsError::Conflict { code } => room_conflict_response(code, instance),
        SearchPinsError::RoomExpired => {
            if allow_conflict_expired {
                room_conflict_response(RoomConflictCode::RoomExpired, instance)
            } else {
                ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
            }
        }
        SearchPinsError::Forbidden => {
            ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response()
        }
        SearchPinsError::RoomNotFound => {
            ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
        }
        SearchPinsError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        SearchPinsError::Storage(_) => ProblemDetails::unavailable(instance).into_response(),
        SearchPinsError::CorruptData(_) => routes::internal_problem(instance),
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
    if text.contains(INVALID_IDEMPOTENCY_KEY_MARKER) {
        return routes::validation(
            instance,
            "idempotency_key",
            "invalid_type",
            "Idempotency key must be a non-null string when provided.",
        );
    }
    routes::validation(
        instance,
        "$body",
        "invalid_json",
        "A valid JSON request body is required.",
    )
}

fn deserialize_non_null_idempotency_key<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .map(Some)
        .map_err(|_| serde::de::Error::custom(INVALID_IDEMPOTENCY_KEY_MARKER))
}
