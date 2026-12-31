use super::{ACCOUNT_BODY_LIMIT, Api, Reply, present};
use crate::accounts::test_bed::{PATH, Scope};
use crate::auth::Session;
use crate::routes::{Input, json_response};
use axum::{Extension, Router, extract::State, http::StatusCode, routing::get};
use serde::Deserialize;
use serde_json::json;

pub(super) fn router(enabled: bool) -> Router<Api> {
    if enabled {
        Router::new().route(PATH, get(preview).post(reset))
    } else {
        Router::new()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reset {
    scope: Scope,
    revision: String,
    confirmation: String,
    #[serde(default, deserialize_with = "present")]
    password: Option<String>,
}

async fn preview(State(api): State<Api>, Extension(session): Extension<Session>) -> Reply {
    let preview = api.accounts.preview_reset(&api.auth, &session).await?;
    Ok(json_response(StatusCode::OK, json!(preview)))
}

async fn reset(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    Input(body): Input<Reset, ACCOUNT_BODY_LIMIT>,
) -> Reply {
    api.accounts
        .schedule_reset(
            &api.auth,
            &session,
            body.scope,
            &body.revision,
            &body.confirmation,
            body.password,
        )
        .await?;
    Ok(json_response(StatusCode::ACCEPTED, json!({"ok":true})))
}
