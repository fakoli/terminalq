//! The website may only submit an anonymous inquiry. The owner endpoints
//! stay on the normal, same-origin account router behind session authorization.
use super::{ACCOUNT_BODY_LIMIT, Api, Reply, no_query};
use crate::accounts::{
    Accounts,
    access_requests::{APPROVE, DECLINE, INTAKE, Inquiry, LIST},
};
use crate::auth::Session;
use crate::errors::{ForbiddenCode, ProblemDetails};
use crate::policy_guard::{apply_no_store_headers, extract_client_supplied_principals};
use crate::routes::{Input, json_response};
use axum::{
    Extension, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header::*},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub(super) fn owner_router() -> Router<Api> {
    Router::new()
        .route(LIST, get(list))
        .route(APPROVE, post(approve))
        .route(DECLINE, post(decline))
}

pub(crate) fn public_router(accounts: Arc<Accounts>) -> Option<Router> {
    accounts.request_site.as_ref()?;
    Some(
        Router::new()
            .route(
                INTAKE,
                post(submit).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route_layer(middleware::from_fn(no_query))
            .layer(DefaultBodyLimit::max(ACCOUNT_BODY_LIMIT))
            .layer(middleware::from_fn_with_state(
                accounts.clone(),
                website_only,
            ))
            .with_state(accounts),
    )
}

fn single_header(headers: &HeaderMap, key: HeaderName) -> Option<&str> {
    let mut values = headers.get_all(key).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

async fn website_only(
    State(accounts): State<Arc<Accounts>>,
    request: Request,
    next: Next,
) -> Response {
    let denied = |code| ProblemDetails::forbidden(code, INTAKE).into_response();
    let Some(site) = accounts.request_site.as_ref() else {
        return denied(ForbiddenCode::Forbidden);
    };
    let headers = request.headers();
    if single_header(headers, HOST) != Some(site.authority.as_str()) {
        return denied(ForbiddenCode::ForbiddenHost);
    }
    let Some(origin) = single_header(headers, ORIGIN)
        .and_then(|value| site.origins.iter().find(|origin| origin.as_str() == value))
        .and_then(|origin| HeaderValue::from_str(origin).ok())
    else {
        return denied(ForbiddenCode::ForbiddenOrigin);
    };
    if headers.contains_key(COOKIE)
        || headers.contains_key(AUTHORIZATION)
        || headers.contains_key("x-tq-session-id")
        || !extract_client_supplied_principals(headers).is_empty()
        || request.uri().path() != INTAKE
        || !matches!(*request.method(), Method::OPTIONS | Method::POST)
    {
        return denied(ForbiddenCode::Forbidden);
    }
    let preflight = request.method() == Method::OPTIONS;
    if preflight
        && (single_header(headers, ACCESS_CONTROL_REQUEST_METHOD) != Some("POST")
            || !single_header(headers, ACCESS_CONTROL_REQUEST_HEADERS)
                .is_some_and(|h| h.eq_ignore_ascii_case("content-type")))
    {
        return denied(ForbiddenCode::ForbiddenOrigin);
    }
    let mut response = next.run(request).await;
    apply_no_store_headers(&mut response);
    let headers = response.headers_mut();
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    headers.append(VARY, HeaderValue::from_static("Origin"));
    if preflight {
        headers.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("POST"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type"),
        );
    }
    response
}

async fn submit(
    State(accounts): State<Arc<Accounts>>,
    Input(body): Input<Inquiry, ACCOUNT_BODY_LIMIT>,
) -> Reply {
    accounts.request_access(body).await?;
    Ok(json_response(StatusCode::OK, json!({"ok":true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    request_id: String,
    username: String,
    display_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decline {
    request_id: String,
}

async fn list(State(api): State<Api>) -> Reply {
    let pending = api.accounts.pending_requests().await?;
    Ok(json_response(
        StatusCode::OK,
        json!({
            "enabled":api.accounts.request_site.is_some(), "requests":pending
        }),
    ))
}

async fn approve(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    Input(data): Input<Approval, ACCOUNT_BODY_LIMIT>,
) -> Reply {
    let delivery = api
        .accounts
        .approve_request(
            &api.auth,
            &session,
            &data.request_id,
            &data.username,
            &data.display_name,
        )
        .await?;
    Ok(json_response(
        StatusCode::CREATED,
        json!({"delivery":delivery}),
    ))
}

async fn decline(State(api): State<Api>, Input(data): Input<Decline, ACCOUNT_BODY_LIMIT>) -> Reply {
    api.accounts.decline_request(&data.request_id).await?;
    Ok(json_response(StatusCode::OK, json!({"ok":true})))
}
