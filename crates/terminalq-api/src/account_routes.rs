//! Native sign-in and account administration. Mounted only for an enrolled workspace.
use crate::accounts::Accounts;
use crate::auth::{AuthState, Session};
use crate::errors::{ProblemDetails, safe_known_instance};
use crate::member_access::member_route_allowed;
use crate::routes::{
    self, authenticated_session, json_response, requires_secure_cookie, session_success,
};
use axum::body::Bytes;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{get, patch, post};
use axum::{Extension, Router};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use std::sync::Arc;

const LOGIN: &str = "/api/v1/session/login";
const ACCOUNTS: &str = "/api/v1/accounts";

#[derive(Clone)]
struct Api {
    auth: AuthState,
    accounts: Arc<Accounts>,
}

pub(crate) fn router(auth: AuthState, accounts: Arc<Accounts>) -> Router {
    Router::new()
        .route(LOGIN, post(login))
        .route("/api/v1/session/logout", post(logout))
        .route("/api/v1/session/password", post(change_password))
        .route(ACCOUNTS, get(list_accounts).post(create_account))
        .route("/api/v1/accounts/{principal_id}", patch(update_account))
        .route("/api/v1/invitations", get(inbox))
        .route_layer(axum::middleware::from_fn(no_query))
        .with_state(Api { auth, accounts })
}

async fn no_query(uri: Uri, request: Request, next: Next) -> Response {
    if uri.query().is_some() {
        return routes::validation(
            safe_known_instance(uri.path()),
            "$query",
            "not_allowed",
            "Remove query parameters.",
        );
    }
    next.run(request).await
}

/// Additional restriction across every router, including owner diagnostics, live data and SSE.
/// The room handlers independently authorize each resource and permitted action.
pub(crate) async fn authorize(
    State(auth): State<AuthState>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if !path.starts_with("/api/v1/") || path == "/api/v1/health" || path == LOGIN {
        return next.run(request).await;
    }
    let instance = safe_known_instance(path);
    let Some(session) = authenticated_session(&auth, request.headers()) else {
        return routes::unauthorized(instance);
    };
    if request
        .headers()
        .get("x-tq-session-id")
        .is_some_and(|value| value != session.session_id.as_str())
    {
        return routes::unauthorized(instance);
    }
    match session.principal.role {
        "owner" => {}
        "member" if member_route_allowed(request.method().as_str(), path) => {}
        _ => return routes::forbidden("forbidden", instance),
    }
    request.extensions_mut().insert(session);
    next.run(request).await
}

struct Input<T>(T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Input<T> {
    type Rejection = Response;
    async fn from_request(request: Request, state: &S) -> Result<Self, Response> {
        let instance = safe_known_instance(request.uri().path());
        let invalid = || {
            routes::validation(
                instance,
                "$body",
                "invalid_json",
                "Check the form and try again.",
            )
        };
        if !routes::is_application_json(request.headers()) {
            return Err(invalid());
        }
        let bytes = routes::extract_strict_json_bytes(
            instance,
            Bytes::from_request(request, state).await,
            4096,
        )?;
        serde_json::from_slice(&bytes)
            .map(Input)
            .map_err(|_| invalid())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    username: String,
    password: String,
    #[serde(default, deserialize_with = "present")]
    new_password: Option<String>,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PasswordChange {
    password: String,
    new_password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    username: String,
    display_name: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    expected_revision: i64,
    #[serde(default, deserialize_with = "present")]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    password: Option<String>,
}

type Reply = Result<Response, ProblemDetails>;

async fn login(State(api): State<Api>, headers: HeaderMap, Input(data): Input<Login>) -> Reply {
    if authenticated_session(&api.auth, &headers).is_some() {
        return Ok(routes::forbidden("forbidden", LOGIN));
    }
    let result = api
        .accounts
        .login(&api.auth, &data.username, data.password, data.new_password)
        .await?;
    Ok(match result {
        Some(established) => session_success(
            established.session,
            &established.credential,
            requires_secure_cookie(&api.auth, &headers),
        ),
        None => json_response(StatusCode::OK, json!({ "change_required": true })),
    })
}

fn signed_out(api: &Api, headers: &HeaderMap) -> Response {
    session_success(
        json!({ "signed_out": true }),
        "",
        requires_secure_cookie(&api.auth, headers),
    )
}

async fn logout(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    headers: HeaderMap,
) -> Reply {
    api.auth
        .revoke_sessions(&session.principal.principal_id, Some(&session.session_id))
        .map_err(|_| ProblemDetails::unavailable("/api/v1/session/logout"))?;
    Ok(signed_out(&api, &headers))
}

async fn change_password(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    headers: HeaderMap,
    Input(data): Input<PasswordChange>,
) -> Reply {
    api.accounts
        .change_password(&api.auth, &session, data.password, data.new_password)
        .await?;
    Ok(signed_out(&api, &headers))
}

async fn list_accounts(State(api): State<Api>) -> Reply {
    Ok(json_response(
        StatusCode::OK,
        json!({ "accounts": api.accounts.list().await? }),
    ))
}

async fn create_account(State(api): State<Api>, Input(data): Input<Create>) -> Reply {
    let account = api
        .accounts
        .create(&data.username, &data.display_name, data.password)
        .await?;
    Ok(json_response(StatusCode::CREATED, account))
}

async fn update_account(
    State(api): State<Api>,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    Input(data): Input<Update>,
) -> Reply {
    let Path(id) = path.map_err(|_| {
        ProblemDetails::validation_field(
            ACCOUNTS,
            "principal_id",
            "invalid_identifier",
            "Select a member account.",
        )
    })?;
    let account = api
        .accounts
        .update(
            &api.auth,
            &id,
            data.expected_revision,
            data.enabled,
            data.password,
        )
        .await?;
    Ok(json_response(StatusCode::OK, account))
}

#[derive(Serialize, sqlx::FromRow)]
struct Invitation {
    invitation_id: String,
    room_id: String,
    room_title: String,
    room_role: String,
    history_boundary_summary: String,
    expires_at: String,
}

async fn inbox(State(api): State<Api>, Extension(session): Extension<Session>) -> Reply {
    let invitations = sqlx::query_as::<_, Invitation>(
        "SELECT i.invitation_id, i.room_id, r.title AS room_title, i.room_role, i.history_boundary_summary, i.expires_at
         FROM room_invitations i JOIN rooms r ON r.id=i.room_id JOIN room_settings s ON s.room_id=i.room_id
         WHERE i.invitee_principal_id=? AND i.status='pending' AND unixepoch(i.expires_at)>unixepoch()
           AND s.profile='general' AND s.room_status='active' AND (s.expires_at IS NULL OR unixepoch(s.expires_at)>unixepoch())
         ORDER BY i.created_at DESC, i.invitation_id")
        .bind(&session.principal.principal_id).fetch_all(api.accounts.preferences.pool()).await
        .map_err(|_| ProblemDetails::unavailable("/api/v1/invitations"))?;
    Ok(json_response(
        StatusCode::OK,
        json!({ "invitations": invitations }),
    ))
}
