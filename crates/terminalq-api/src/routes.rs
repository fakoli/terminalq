//! Session bootstrap routes and loopback request trust guards.

use crate::auth::{AuthError, AuthState, Session};
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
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

#[derive(Serialize)]
struct Problem<'a> {
    r#type: &'static str,
    title: &'static str,
    status: u16,
    detail: &'static str,
    code: &'static str,
    instance: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    errors: Option<Vec<ProblemFieldError>>,
}

#[derive(Serialize)]
struct ProblemFieldError {
    field: &'static str,
    code: &'static str,
    message: &'static str,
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
    let instance = safe_problem_instance(request.uri().path());
    if let Err(code) = trusted_request(request.headers(), request.method().as_str() != "GET") {
        return forbidden(code, instance);
    }
    next.run(request).await
}

fn safe_problem_instance(path: &str) -> &'static str {
    match path {
        "/" => "/",
        "/api/v1/health" => "/api/v1/health",
        "/api/v1/diagnostics" => "/api/v1/diagnostics",
        "/api/v1/mode" => "/api/v1/mode",
        BOOTSTRAP_PATH => BOOTSTRAP_PATH,
        SESSION_PATH => SESSION_PATH,
        PREFERENCES_PATH => PREFERENCES_PATH,
        _ => UNKNOWN_PATH,
    }
}

async fn bootstrap(
    State(state): State<RouteState>,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<BootstrapRequest>, JsonRejection>,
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
    let Ok(Json(payload)) = payload else {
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

    match state.auth.exchange(&payload.secret) {
        Ok(established) => bootstrap_success(established.session, &established.credential),
        Err(AuthError::InvalidBootstrapSecret) => problem(
            StatusCode::UNAUTHORIZED,
            "https://terminalq.local/problems/bootstrap-unauthorized",
            "Unauthorized",
            "Bootstrap exchange failed; no credential was issued.",
            "invalid_bootstrap_secret",
            uri.path(),
        ),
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
    payload: Result<Json<PreferencesUpdate>, JsonRejection>,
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
    let Ok(Json(payload)) = payload else {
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

fn bootstrap_success(session: Session, credential: &str) -> Response {
    let mut response = json_response(StatusCode::OK, session);
    let cookie = format!("{COOKIE_NAME}={credential}{COOKIE_SUFFIX}");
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
}

pub(crate) fn validation(
    instance: &str,
    field: &'static str,
    code: &'static str,
    message: &'static str,
) -> Response {
    let body = Problem {
        r#type: "https://terminalq.local/problems/validation-error",
        title: "Validation failed",
        status: StatusCode::BAD_REQUEST.as_u16(),
        detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
        code: "validation_error",
        instance,
        errors: Some(vec![ProblemFieldError {
            field,
            code,
            message,
        }]),
    };
    problem_response(StatusCode::BAD_REQUEST, body)
}

pub(crate) fn internal_problem(instance: &str) -> Response {
    problem(
        StatusCode::INTERNAL_SERVER_ERROR,
        "https://terminalq.local/problems/internal-error",
        "Internal error",
        "An internal error occurred.",
        "internal_error",
        instance,
    )
}

pub(crate) fn unauthorized(instance: &str) -> Response {
    problem(
        StatusCode::UNAUTHORIZED,
        "https://terminalq.local/problems/unauthorized",
        "Unauthorized",
        "A valid application session is required.",
        "unauthorized",
        instance,
    )
}

fn not_found(instance: &str) -> Response {
    problem(
        StatusCode::NOT_FOUND,
        "https://terminalq.local/problems/not-found",
        "Not found",
        "The requested resource is not available.",
        "room_not_found",
        instance,
    )
}

fn stale_revision(instance: &str) -> Response {
    problem(
        StatusCode::CONFLICT,
        "https://terminalq.local/problems/stale-revision-conflict",
        "Conflict",
        "The preferences revision is stale.",
        "stale_revision",
        instance,
    )
}

fn unavailable(instance: &str) -> Response {
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "https://terminalq.local/problems/unavailable",
        "Service unavailable",
        "The store is temporarily unavailable.",
        "store_unavailable",
        instance,
    )
}

pub(crate) fn forbidden(code: &'static str, instance: &str) -> Response {
    problem(
        StatusCode::FORBIDDEN,
        "https://terminalq.local/problems/forbidden",
        "Forbidden",
        "Request host, origin or authorization is not permitted.",
        code,
        instance,
    )
}

pub(crate) fn problem(
    status: StatusCode,
    problem_type: &'static str,
    title: &'static str,
    detail: &'static str,
    code: &'static str,
    instance: &str,
) -> Response {
    let body = Problem {
        r#type: problem_type,
        title,
        status: status.as_u16(),
        detail,
        code,
        instance,
        errors: None,
    };
    problem_response(status, body)
}

fn problem_response(status: StatusCode, body: Problem<'_>) -> Response {
    let mut response = (status, Json(body)).into_response();
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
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

fn trusted_request(headers: &HeaderMap, require_origin: bool) -> Result<(), &'static str> {
    let mut hosts = headers.get_all(HOST).iter();
    let host = hosts
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(normalize_authority)
        .ok_or("forbidden_host")?;
    if hosts.next().is_some() {
        return Err("forbidden_host");
    }

    let mut origins = headers.get_all(ORIGIN).iter();
    let origin = origins.next();
    if origins.next().is_some() {
        return Err("forbidden_origin");
    }
    match origin {
        Some(value) => {
            let value = value.to_str().map_err(|_| "forbidden_origin")?;
            let authority = value
                .strip_prefix("http://")
                .and_then(normalize_authority)
                .ok_or("forbidden_origin")?;
            if authority != host {
                return Err("forbidden_origin");
            }
        }
        None if require_origin => return Err("forbidden_origin"),
        None => {}
    }
    Ok(())
}

fn normalize_authority(value: &str) -> Option<String> {
    if value.is_empty()
        || value.bytes().any(|byte| byte.is_ascii_whitespace())
        || value.contains(['/', '?', '#', '@'])
    {
        return None;
    }
    let (host, port) = match value.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            if port.is_empty()
                || !port.bytes().all(|byte| byte.is_ascii_digit())
                || port.parse::<u16>().ok()? == 0
            {
                return None;
            }
            (host, Some(port))
        }
        Some(_) => return None,
        None => (value, None),
    };
    let host = host.to_ascii_lowercase();
    if host != "127.0.0.1" && host != "localhost" {
        return None;
    }
    Some(match port {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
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
        assert_eq!(
            normalize_authority("127.0.0.1:7313").as_deref(),
            Some("127.0.0.1:7313")
        );
        assert_eq!(
            normalize_authority("LOCALHOST:7313").as_deref(),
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
                normalize_authority(rejected).is_none(),
                "accepted {rejected}"
            );
        }
    }
}
