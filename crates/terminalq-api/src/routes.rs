//! Session bootstrap routes and loopback request trust guards.

use crate::auth::{AuthError, AuthState, Session};
use crate::errors::{
    BootstrapUnauthorizedCode, ForbiddenCode, NotFoundCode, ProblemDetails, safe_known_instance,
    sanitize_problem_instance,
};
use crate::policy_guard::{AllowedOrigin, validate_request_host_and_origin};
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, ORIGIN, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::time::SystemTime;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_store::preferences::{Preference, PreferenceError, PreferenceStore};

const BOOTSTRAP_PATH: &str = "/api/v1/session/bootstrap";
const SESSION_PATH: &str = "/api/v1/session";
const PREFERENCES_PATH: &str = "/api/v1/preferences";
const ROOM_SNAPSHOT_PATH: &str = "/api/v1/rooms/{room_id}/snapshot";
const UNKNOWN_PATH: &str = "/unknown";
const COOKIE_NAME: &str = "tq_session";
const COOKIE_SUFFIX: &str = "; HttpOnly; SameSite=Strict; Path=/api/v1";
const SECURE_COOKIE_SUFFIX: &str = "; HttpOnly; Secure; SameSite=Strict; Path=/api/v1";

/// Default maximum HTTP JSON request body size enforced across standard `/api/v1` endpoints.
pub(crate) const DEFAULT_JSON_BODY_LIMIT_BYTES: usize = 64 * 1024;

/// Strict JSON bodies use the same duplicate-key, size and Problem policy.
pub(crate) struct Input<T, const LIMIT: usize = DEFAULT_JSON_BODY_LIMIT_BYTES>(pub T);

impl<T: DeserializeOwned, const LIMIT: usize> Input<T, LIMIT> {
    pub(crate) fn parse(
        instance: &str,
        json_content: bool,
        body: Result<Bytes, BytesRejection>,
    ) -> Result<Self, Response> {
        let invalid = || {
            validation(
                instance,
                "$body",
                "invalid_json",
                "Check the form and try again.",
            )
        };
        if !json_content {
            return Err(invalid());
        }
        let bytes = extract_strict_json_bytes(instance, body, LIMIT)?;
        if !bytes.trim_ascii_start().starts_with(b"{") {
            return Err(invalid());
        }
        serde_json::from_slice(&bytes)
            .map(Input)
            .map_err(|_| invalid())
    }
}

impl<T: DeserializeOwned, S: Send + Sync, const LIMIT: usize> FromRequest<S> for Input<T, LIMIT> {
    type Rejection = Response;
    async fn from_request(request: Request, state: &S) -> Result<Self, Response> {
        let instance = safe_known_instance(request.uri().path());
        let json_content = is_application_json(request.headers());
        Self::parse(
            instance,
            json_content,
            Bytes::from_request(request, state).await,
        )
    }
}

#[derive(Clone)]
struct RouteState {
    auth: AuthState,
    preferences: Option<PreferenceStore>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BootstrapRequest {
    secret: String,
}

#[derive(Default)]
enum OptionalJsonField {
    #[default]
    Missing,
    Present(serde_json::Value),
}

impl<'de> Deserialize<'de> for OptionalJsonField {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        serde_json::Value::deserialize(deserializer).map(Self::Present)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreferencesUpdate {
    last_selected_room_id: serde_json::Value,
    #[serde(default)]
    expected_revision: OptionalJsonField,
}

#[derive(Serialize)]
struct PreferencesResponse {
    principal_id: String,
    last_selected_room_id: Option<String>,
    last_selected_status: &'static str,
    unavailable_notice: Option<&'static str>,
    revision: i64,
    updated_at: String,
}

impl From<Preference> for PreferencesResponse {
    fn from(preference: Preference) -> Self {
        Self {
            principal_id: preference.principal_id().as_str().to_owned(),
            last_selected_room_id: preference
                .last_selected_room_id()
                .map(|room_id| room_id.as_str().to_owned()),
            last_selected_status: preference.last_selected_status().as_str(),
            unavailable_notice: preference.unavailable_notice(),
            revision: preference.revision(),
            updated_at: preference.updated_at().to_owned(),
        }
    }
}

/// Builds the one-time bootstrap and protected current-session routes.
pub fn router(auth: AuthState) -> Router {
    build_router(
        RouteState {
            auth,
            preferences: None,
        },
        true,
    )
}

/// Builds session, preference and authorized room-reopen routes.
pub fn router_with_preferences(auth: AuthState, preferences: PreferenceStore) -> Router {
    build_router(
        RouteState {
            auth,
            preferences: Some(preferences),
        },
        true,
    )
}

pub(crate) fn router_without_snapshot(
    auth: AuthState,
    preferences: Option<PreferenceStore>,
) -> Router {
    build_router(RouteState { auth, preferences }, false)
}

fn build_router(state: RouteState, include_snapshot: bool) -> Router {
    let router = Router::new()
        .route(BOOTSTRAP_PATH, post(bootstrap))
        .route(SESSION_PATH, get(current_session))
        .route(
            PREFERENCES_PATH,
            get(get_preferences).put(update_preferences),
        );
    let router = if include_snapshot {
        router.route(ROOM_SNAPSHOT_PATH, get(room_snapshot))
    } else {
        router
    };
    router.with_state(state)
}

/// Rejects DNS-rebinding and cross-origin requests before any route reads a body.
pub async fn enforce_local_request(request: Request, next: Next) -> Response {
    let instance = safe_known_instance(request.uri().path());
    let allowed_origin = request.extensions().get::<AllowedOrigin>();
    if let Err(code) =
        validate_request_host_and_origin(request.headers(), request.method(), allowed_origin)
    {
        return ProblemDetails::forbidden(code, instance).into_response();
    }
    next.run(request).await
}

async fn bootstrap(
    State(state): State<RouteState>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if uri.query().is_some() {
        return validation(
            uri.path(),
            "$query",
            "not_allowed",
            "Query parameters are not allowed for this operation.",
        );
    }

    if !is_application_json(&headers) {
        return validation(
            uri.path(),
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let bytes = match extract_strict_json_bytes(uri.path(), body, DEFAULT_JSON_BODY_LIMIT_BYTES) {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let Ok(payload) = serde_json::from_slice::<BootstrapRequest>(&bytes) else {
        return validation(
            uri.path(),
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    };
    if payload.secret.is_empty() || payload.secret.len() > 1024 {
        return validation(
            uri.path(),
            "secret",
            "invalid_length",
            "Required value is missing or outside accepted bounds.",
        );
    }

    let secure_cookie = requires_secure_cookie(&state.auth, &headers);
    match state.auth.exchange(&payload.secret) {
        Ok(established) => {
            session_success(established.session, &established.credential, secure_cookie)
        }
        Err(AuthError::InvalidBootstrapSecret) => ProblemDetails::bootstrap_unauthorized(
            BootstrapUnauthorizedCode::InvalidBootstrapSecret,
            uri.path(),
        )
        .into_response(),
        Err(AuthError::EntropyUnavailable | AuthError::StateUnavailable) => {
            internal_problem(uri.path())
        }
    }
}

async fn current_session(
    State(state): State<RouteState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(session) = authenticated_session(&state.auth, &headers) else {
        return unauthorized(uri.path());
    };
    json_response(StatusCode::OK, session)
}

async fn get_preferences(State(state): State<RouteState>, headers: HeaderMap) -> Response {
    let Some(principal) = authenticated_principal(&state.auth, &headers) else {
        return unauthorized(PREFERENCES_PATH);
    };
    let Some(store) = state.preferences.as_ref() else {
        return unavailable(PREFERENCES_PATH);
    };
    match store.read(&principal).await {
        Ok(preference) => json_response(StatusCode::OK, PreferencesResponse::from(preference)),
        Err(error) => preference_error(error, PREFERENCES_PATH),
    }
}

async fn update_preferences(
    State(state): State<RouteState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Some(principal) = authenticated_principal(&state.auth, &headers) else {
        return unauthorized(PREFERENCES_PATH);
    };
    if !is_application_json(&headers) {
        return validation(
            PREFERENCES_PATH,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    }
    let bytes =
        match extract_strict_json_bytes(PREFERENCES_PATH, body, DEFAULT_JSON_BODY_LIMIT_BYTES) {
            Ok(bytes) => bytes,
            Err(response) => return response,
        };
    let Ok(payload) = serde_json::from_slice::<PreferencesUpdate>(&bytes) else {
        return validation(
            PREFERENCES_PATH,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        );
    };
    let expected_revision = match payload.expected_revision {
        OptionalJsonField::Missing => None,
        OptionalJsonField::Present(serde_json::Value::Number(revision)) => {
            match revision.as_i64() {
                Some(revision) if revision >= 0 => Some(revision),
                Some(_) => {
                    return validation(
                        PREFERENCES_PATH,
                        "expected_revision",
                        "out_of_range",
                        "Expected revision must not be negative.",
                    );
                }
                None => {
                    return validation(
                        PREFERENCES_PATH,
                        "expected_revision",
                        "out_of_range",
                        "Expected revision is outside the supported integer range.",
                    );
                }
            }
        }
        OptionalJsonField::Present(_) => {
            return validation(
                PREFERENCES_PATH,
                "expected_revision",
                "invalid_type",
                "Expected revision must be an integer when provided.",
            );
        }
    };
    let room_id = match payload.last_selected_room_id {
        serde_json::Value::String(room_id) => match parse_contract_room_id(&room_id) {
            Ok(room_id) => Some(room_id),
            Err(_) => {
                return validation(
                    PREFERENCES_PATH,
                    "last_selected_room_id",
                    "invalid_identifier",
                    "Room identifier is invalid.",
                );
            }
        },
        serde_json::Value::Null => None,
        _ => {
            return validation(
                PREFERENCES_PATH,
                "last_selected_room_id",
                "invalid_type",
                "Room identifier must be a string or null.",
            );
        }
    };
    let Some(store) = state.preferences.as_ref() else {
        return unavailable(PREFERENCES_PATH);
    };
    let now: DateTime<Utc> = SystemTime::now().into();
    let updated_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    match store
        .update(&principal, room_id.as_ref(), expected_revision, &updated_at)
        .await
    {
        Ok(preference) => json_response(StatusCode::OK, PreferencesResponse::from(preference)),
        Err(error) => preference_error(error, PREFERENCES_PATH),
    }
}

async fn room_snapshot(
    State(state): State<RouteState>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let Some(principal) = authenticated_principal(&state.auth, &headers) else {
        return unauthorized(UNKNOWN_PATH);
    };
    let room_id = match path {
        Ok(Path(room_id)) => room_id,
        Err(_) => {
            return validation(
                UNKNOWN_PATH,
                "room_id",
                "invalid_identifier",
                "Room identifier is invalid.",
            );
        }
    };
    let room_id = match parse_contract_room_id(&room_id) {
        Ok(room_id) => room_id,
        Err(_) => {
            return validation(
                UNKNOWN_PATH,
                "room_id",
                "invalid_identifier",
                "Room identifier is invalid.",
            );
        }
    };
    let Some(store) = state.preferences.as_ref() else {
        return unavailable(UNKNOWN_PATH);
    };
    match store.authorized_room_snapshot(&principal, &room_id).await {
        Ok(Some(snapshot)) => json_response(StatusCode::OK, snapshot),
        Ok(None) => not_found(UNKNOWN_PATH),
        Err(error) => preference_error(error, UNKNOWN_PATH),
    }
}

pub(crate) fn parse_contract_room_id(value: &str) -> Result<RoomId, ()> {
    let Some((prefix, suffix)) = value.split_once('_') else {
        return Err(());
    };
    let valid_prefix = prefix
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && prefix
            .chars()
            .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit());
    let valid_suffix = suffix
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && suffix.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '.' | '_' | '-')
        });
    if !valid_prefix || !valid_suffix {
        return Err(());
    }
    RoomId::parse(value).map_err(|_| ())
}

pub(crate) fn authenticated_session(auth: &AuthState, headers: &HeaderMap) -> Option<Session> {
    session_cookie(headers).and_then(|credential| auth.authenticate(credential))
}

fn authenticated_principal(auth: &AuthState, headers: &HeaderMap) -> Option<PrincipalId> {
    let session = authenticated_session(auth, headers)?;
    PrincipalId::parse(session.principal.principal_id).ok()
}

fn preference_error(error: PreferenceError, instance: &'static str) -> Response {
    match error {
        PreferenceError::RoomNotFound => not_found(instance),
        PreferenceError::RoomForbidden => forbidden("forbidden", instance),
        PreferenceError::InvalidRoomIdentifier => validation(
            instance,
            "last_selected_room_id",
            "invalid_identifier",
            "Room identifier is invalid.",
        ),
        PreferenceError::StaleRevision { .. } => stale_revision(instance),
        PreferenceError::Storage(_)
        | PreferenceError::SchemaValidation(_)
        | PreferenceError::PrivateState(_)
        | PreferenceError::InvalidTimestamp
        | PreferenceError::PrincipalNotFound
        | PreferenceError::RevisionExhausted
        | PreferenceError::CorruptData(_) => unavailable(instance),
    }
}

pub(crate) fn requires_secure_cookie(auth: &AuthState, headers: &HeaderMap) -> bool {
    auth.allowed_origin().is_some_and(|allowed| {
        headers
            .get(ORIGIN)
            .and_then(|value| value.to_str().ok())
            .and_then(|origin| AllowedOrigin::parse(origin).ok())
            .is_some_and(|origin| &origin == allowed)
    })
}

pub(crate) fn session_success(
    session: impl Serialize,
    credential: &str,
    secure_cookie: bool,
) -> Response {
    let mut response = json_response(StatusCode::OK, session);
    let suffix = if secure_cookie {
        SECURE_COOKIE_SUFFIX
    } else {
        COOKIE_SUFFIX
    };
    let expiry = if credential.is_empty() {
        "; Max-Age=0"
    } else {
        ""
    };
    let cookie = format!("{COOKIE_NAME}={credential}{suffix}{expiry}");
    let Ok(value) = HeaderValue::from_str(&cookie) else {
        return internal_problem(BOOTSTRAP_PATH);
    };
    response.headers_mut().insert(SET_COOKIE, value);
    response
}

pub(crate) fn json_response(status: StatusCode, value: impl Serialize) -> Response {
    let mut response = (status, Json(value)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

pub(crate) struct StrictNoDuplicateKeys;

impl<'de> Deserialize<'de> for StrictNoDuplicateKeys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct NoDupVisitor;

        impl<'de> Visitor<'de> for NoDupVisitor {
            type Value = StrictNoDuplicateKeys;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("valid JSON without duplicate object keys")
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

            fn visit_string<E>(self, _: String) -> Result<Self::Value, E> {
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

        deserializer.deserialize_any(NoDupVisitor)
    }
}

/// Validates bounded JSON request bytes, rejecting oversized payloads, empty
/// bodies, invalid syntax, and duplicate object keys at any nesting depth as
/// HTTP `400 ValidationProblem` (never HTTP `422`).
pub(crate) fn extract_strict_json_bytes(
    instance: &str,
    body: Result<Bytes, BytesRejection>,
    max_bytes: usize,
) -> Result<Bytes, Response> {
    let bytes = match body {
        Ok(bytes) => bytes,
        Err(rejection) => {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                return Err(validation(
                    instance,
                    "$body",
                    "payload_too_large",
                    "Request body exceeds the maximum permitted byte limit.",
                ));
            }
            return Err(validation(
                instance,
                "$body",
                "invalid_json",
                "A valid JSON request body is required.",
            ));
        }
    };
    if bytes.is_empty() {
        return Err(validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        ));
    }
    if bytes.len() > max_bytes {
        return Err(validation(
            instance,
            "$body",
            "payload_too_large",
            "Request body exceeds the maximum permitted byte limit.",
        ));
    }
    if let Err(error) = serde_json::from_slice::<StrictNoDuplicateKeys>(&bytes) {
        if error.to_string().contains("duplicate_json_key") {
            return Err(validation(
                instance,
                "$body",
                "duplicate_key",
                "Request JSON must not contain duplicate object keys.",
            ));
        }
        return Err(validation(
            instance,
            "$body",
            "invalid_json",
            "A valid JSON request body is required.",
        ));
    }
    Ok(bytes)
}

pub(crate) fn validation(
    instance: &str,
    field: &'static str,
    code: &'static str,
    message: &'static str,
) -> Response {
    ProblemDetails::validation_field(instance, field, code, message).into_response()
}

pub(crate) fn internal_problem(instance: &str) -> Response {
    ProblemDetails::internal(instance).into_response()
}

pub(crate) fn unauthorized(instance: &str) -> Response {
    ProblemDetails::unauthorized(instance).into_response()
}

fn not_found(instance: &str) -> Response {
    ProblemDetails::not_found(NotFoundCode::RoomNotFound, instance).into_response()
}

fn stale_revision(instance: &str) -> Response {
    ProblemDetails::stale_revision_conflict(instance).into_response()
}

fn unavailable(instance: &str) -> Response {
    ProblemDetails::unavailable(instance).into_response()
}

pub(crate) fn forbidden(code: &'static str, instance: &str) -> Response {
    let code = ForbiddenCode::parse(code).unwrap_or(ForbiddenCode::Forbidden);
    ProblemDetails::forbidden(code, instance).into_response()
}

pub(crate) fn problem(
    status: StatusCode,
    problem_type: &'static str,
    title: &'static str,
    detail: &'static str,
    code: &'static str,
    instance: &str,
) -> Response {
    let instance = sanitize_problem_instance(instance);
    ProblemDetails::from_non_validation_parts(status, problem_type, title, detail, code, &instance)
        .unwrap_or_else(|_| ProblemDetails::internal(&instance))
        .into_response()
}

pub(crate) fn is_application_json(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(CONTENT_TYPE).iter();
    let Some(value) = values.next().and_then(|value| value.to_str().ok()) else {
        return false;
    };
    values.next().is_none()
        && value
            .split_once(';')
            .map_or(value, |(media_type, _)| media_type)
            .trim()
            .eq_ignore_ascii_case("application/json")
}

pub(crate) fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    named_cookie(headers, COOKIE_NAME)
}

fn named_cookie<'a>(headers: &'a HeaderMap, cookie_name: &str) -> Option<&'a str> {
    let mut found = None;
    for header in headers.get_all(COOKIE) {
        let header = header.to_str().ok()?;
        for part in header.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let Some((name, value)) = part.split_once('=') else {
                if part == cookie_name {
                    return None;
                }
                continue;
            };
            if name == cookie_name {
                if found.is_some() || value.is_empty() {
                    return None;
                }
                found = Some(value);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn internal_problem_matches_frozen_contract_detail() {
        let response = internal_problem(BOOTSTRAP_PATH);
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .expect("problem body");
        let problem: serde_json::Value = serde_json::from_slice(&body).expect("problem JSON");
        assert_eq!(problem["detail"], "An internal error occurred.");
        assert_eq!(problem["code"], "internal_error");
        assert!(problem.get("errors").is_none());
    }

    #[test]
    fn authority_parser_accepts_only_explicit_loopback_names() {
        use crate::policy_guard::normalize_loopback_authority;
        assert_eq!(
            normalize_loopback_authority("127.0.0.1:7313").as_deref(),
            Some("127.0.0.1:7313")
        );
        assert_eq!(
            normalize_loopback_authority("LOCALHOST:7313").as_deref(),
            Some("localhost:7313")
        );
        for rejected in [
            "127.0.0.1.example.invalid:7313",
            "0.0.0.0:7313",
            "localhost:0",
            "localhost:bad",
            "localhost:7313/path",
            "user@localhost:7313",
        ] {
            assert!(
                normalize_loopback_authority(rejected).is_none(),
                "accepted {rejected}"
            );
        }
    }
}
