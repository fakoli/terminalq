//! Session bootstrap routes and loopback request trust guards.

use crate::auth::{AuthError, AuthState, Session};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

const BOOTSTRAP_PATH: &str = "/api/v1/session/bootstrap";
const SESSION_PATH: &str = "/api/v1/session";
const UNKNOWN_PATH: &str = "/unknown";
const COOKIE_NAME: &str = "tq_session";
const COOKIE_SUFFIX: &str = "; HttpOnly; SameSite=Strict; Path=/api/v1";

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

/// Builds the one-time bootstrap and protected current-session routes.
pub fn router(auth: AuthState) -> Router {
    Router::new()
        .route(BOOTSTRAP_PATH, post(bootstrap))
        .route(SESSION_PATH, get(current_session))
        .with_state(auth)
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
        _ => UNKNOWN_PATH,
    }
}

async fn bootstrap(
    State(auth): State<AuthState>,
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

    match auth.exchange(&payload.secret) {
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

async fn current_session(State(auth): State<AuthState>, uri: Uri, headers: HeaderMap) -> Response {
    let Some(session) = authenticated_session(&auth, &headers) else {
        return unauthorized(uri.path());
    };
    json_response(StatusCode::OK, session)
}

pub(crate) fn authenticated_session(auth: &AuthState, headers: &HeaderMap) -> Option<Session> {
    let credential = session_cookie(headers)?;
    auth.authenticate(credential)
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

fn session_cookie(headers: &HeaderMap) -> Option<&str> {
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
