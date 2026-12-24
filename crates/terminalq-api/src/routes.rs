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
    let instance = request.uri().path().to_owned();
    if let Err(code) = trusted_request(request.headers(), request.method().as_str() != "GET") {
        return forbidden(code, &instance);
    }
    next.run(request).await
}

async fn bootstrap(
    State(auth): State<AuthState>,
    uri: Uri,
    payload: Result<Json<BootstrapRequest>, JsonRejection>,
) -> Response {
    if uri.query().is_some() {
        return validation(uri.path());
    }
    let Ok(Json(payload)) = payload else {
        return validation(uri.path());
    };
    if payload.secret.is_empty() || payload.secret.len() > 1024 {
        return validation(uri.path());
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
        Err(AuthError::EntropyUnavailable | AuthError::StateUnavailable) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "https://terminalq.local/problems/internal-error",
            "Internal error",
            "The request could not be completed.",
            "internal_error",
            uri.path(),
        ),
    }
}

async fn current_session(State(auth): State<AuthState>, uri: Uri, headers: HeaderMap) -> Response {
    let Some(credential) = session_cookie(&headers) else {
        return unauthorized(uri.path());
    };
    let Some(session) = auth.authenticate(credential) else {
        return unauthorized(uri.path());
    };
    json_response(StatusCode::OK, session)
}

fn bootstrap_success(session: Session, credential: &str) -> Response {
    let mut response = json_response(StatusCode::OK, session);
    let cookie = format!("{COOKIE_NAME}={credential}{COOKIE_SUFFIX}");
    let Ok(value) = HeaderValue::from_str(&cookie) else {
        return problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "https://terminalq.local/problems/internal-error",
            "Internal error",
            "The request could not be completed.",
            "internal_error",
            BOOTSTRAP_PATH,
        );
    };
    response.headers_mut().insert(SET_COOKIE, value);
    response
}

fn json_response(status: StatusCode, value: impl Serialize) -> Response {
    let mut response = (status, Json(value)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn validation(instance: &str) -> Response {
    problem(
        StatusCode::BAD_REQUEST,
        "https://terminalq.local/problems/validation-error",
        "Validation failed",
        "Request validation failed; field identifiers and safe messages are listed in errors.",
        "validation_error",
        instance,
    )
}

fn unauthorized(instance: &str) -> Response {
    problem(
        StatusCode::UNAUTHORIZED,
        "https://terminalq.local/problems/unauthorized",
        "Unauthorized",
        "A valid application session is required.",
        "unauthorized",
        instance,
    )
}

fn forbidden(code: &'static str, instance: &str) -> Response {
    problem(
        StatusCode::FORBIDDEN,
        "https://terminalq.local/problems/forbidden",
        "Forbidden",
        "Request host, origin or authorization is not permitted.",
        code,
        instance,
    )
}

fn problem(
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
    };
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
    let mut found = None;
    for header in headers.get_all(COOKIE) {
        let header = header.to_str().ok()?;
        for part in header.split(';') {
            let (name, value) = part.trim().split_once('=')?;
            if name == COOKIE_NAME {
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
