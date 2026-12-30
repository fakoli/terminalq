use super::{ACCOUNT_BODY_LIMIT, Api, Reply, present};
use crate::accounts::{
    mail::Delivery,
    passkeys::{Assertion, Attestation, RelyingParty},
};
use crate::auth::Session;
use crate::errors::ProblemDetails;
use crate::routes::{Input, json_response, requires_secure_cookie, session_success};
use axum::{
    Extension, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;

const BEGIN: &str = "/api/v1/session/passkey/start";
const FINISH: &str = "/api/v1/session/passkey/finish";
const REGISTER: &str = "/api/v1/session/passkeys/register";
const CONFIRM: &str = "/api/v1/session/passkeys/confirm";
const REQUEST: &str = "/api/v1/session/recovery/request";
const RECOVER: &str = "/api/v1/session/recovery/complete";

pub(super) fn signed_out_route(path: &str) -> bool {
    matches!(path, BEGIN | FINISH | REQUEST | RECOVER)
}

pub(super) fn router() -> Router<Api> {
    Router::new()
        .route("/api/v1/session/options", get(options))
        .route(BEGIN, post(begin))
        .route(FINISH, post(finish))
        .route(REQUEST, post(request_recovery))
        .route(RECOVER, post(recover))
        .route("/api/v1/session/security", get(security))
        .route(REGISTER, post(register))
        .route(CONFIRM, post(confirm))
        .route("/api/v1/session/passkeys/remove", post(remove))
        .route("/api/v1/session/elevation/start", post(elevate))
        .route("/api/v1/session/elevation/confirm", post(confirm_elevation))
        .route("/api/v1/session/email/start", post(email))
        .route("/api/v1/session/email/confirm", post(confirm_email))
        .route("/api/v1/session/email/remove", post(remove_email))
        .route("/api/v1/accounts/mail", get(directory))
        .route("/api/v1/accounts/invite", post(invite))
        .route("/api/v1/accounts/resend", post(resend))
        .route("/api/v1/invitations/email", post(room))
}

fn done() -> Response {
    json_response(StatusCode::OK, json!({"ok": true}))
}
fn sent(delivery: Delivery) -> Response {
    json_response(StatusCode::OK, json!({"delivery":delivery}))
}

fn site<'a>(
    api: &'a Api,
    headers: &HeaderMap,
    instance: &str,
) -> Result<&'a RelyingParty, ProblemDetails> {
    let origin = headers
        .get("origin")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    api.accounts
        .relying_party
        .as_ref()
        .filter(|site| site.accepts(origin))
        .ok_or_else(|| {
            let message = match api.accounts.passkey_site() {
                "localhost" => "Open the workspace at localhost to use passkeys.",
                "https" => "Open the workspace at its HTTPS address to use passkeys.",
                _ => "Passkeys are turned off for this workspace.",
            };
            ProblemDetails::validation_field(instance, "$body", "invalid_value", message)
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Register {
    #[serde(default, deserialize_with = "present")]
    password: Option<String>,
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remove {
    #[serde(default, deserialize_with = "present")]
    password: Option<String>,
    passkey_id: String,
}

type Form<T> = Input<T, ACCOUNT_BODY_LIMIT>;

async fn options(State(api): State<Api>) -> Response {
    json_response(
        StatusCode::OK,
        json!({"email_enabled":api.accounts.email_enabled(), "passkey_site":api.accounts.passkey_site()}),
    )
}

async fn security(State(api): State<Api>, Extension(session): Extension<Session>) -> Reply {
    Ok(json_response(
        StatusCode::OK,
        api.accounts.security(&session).await?,
    ))
}

async fn begin(State(api): State<Api>, headers: HeaderMap, Input(_): Form<Empty>) -> Reply {
    Ok(json_response(
        StatusCode::OK,
        api.accounts
            .start_passkey_login(site(&api, &headers, BEGIN)?)
            .await?,
    ))
}

async fn finish(
    State(api): State<Api>,
    headers: HeaderMap,
    Input(data): Input<Assertion>,
) -> Reply {
    let result = api
        .accounts
        .finish_passkey_login(&api.auth, site(&api, &headers, FINISH)?, data)
        .await?;
    Ok(session_success(
        result.session,
        &result.credential,
        requires_secure_cookie(&api.auth, &headers),
    ))
}

async fn register(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    headers: HeaderMap,
    Input(data): Form<Register>,
) -> Reply {
    let options = api
        .accounts
        .start_registration(
            &api.auth,
            &session,
            site(&api, &headers, REGISTER)?,
            data.password,
            data.label,
        )
        .await?;
    Ok(json_response(StatusCode::OK, options))
}

async fn confirm(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    headers: HeaderMap,
    Input(data): Input<Attestation>,
) -> Reply {
    api.accounts
        .finish_registration(&api.auth, &session, site(&api, &headers, CONFIRM)?, data)
        .await?;
    Ok(done())
}

async fn remove(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    Input(data): Form<Remove>,
) -> Reply {
    api.accounts
        .remove_passkey(&api.auth, &session, data.password, data.passkey_id)
        .await?;
    Ok(done())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestCode {
    username: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recover {
    username: String,
    verification_code: String,
    new_password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyEmail {
    #[serde(default, deserialize_with = "present")]
    password: Option<String>,
    email: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyCode {
    verification_code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveEmail {
    #[serde(default, deserialize_with = "present")]
    password: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invite {
    username: String,
    display_name: String,
    email: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resend {
    principal_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Room {
    invitation_id: String,
}

async fn request_recovery(State(api): State<Api>, Input(data): Form<RequestCode>) -> Response {
    api.accounts.request_recovery(data.username);
    done()
}

async fn recover(State(api): State<Api>, Input(data): Form<Recover>) -> Reply {
    api.accounts
        .complete_recovery(
            &api.auth,
            &data.username,
            &data.verification_code,
            data.new_password,
        )
        .await?;
    Ok(done())
}

async fn email(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    Input(data): Form<VerifyEmail>,
) -> Reply {
    Ok(sent(
        api.accounts
            .verify_address(&api.auth, &session, data.password, data.email)
            .await?,
    ))
}

async fn elevate(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    Input(_): Form<Empty>,
) -> Reply {
    Ok(sent(api.accounts.request_elevation(&session).await?))
}

async fn confirm_email(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    Input(data): Form<VerifyCode>,
) -> Reply {
    api.accounts
        .confirm_code(&api.auth, &session, &data.verification_code, false)
        .await?;
    Ok(done())
}

async fn confirm_elevation(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    Input(data): Form<VerifyCode>,
) -> Reply {
    api.accounts
        .confirm_code(&api.auth, &session, &data.verification_code, true)
        .await?;
    Ok(done())
}

async fn remove_email(
    State(api): State<Api>,
    Extension(session): Extension<Session>,
    Input(data): Form<RemoveEmail>,
) -> Reply {
    api.accounts
        .remove_email(&api.auth, &session, data.password)
        .await?;
    Ok(done())
}

async fn directory(State(api): State<Api>) -> Reply {
    Ok(json_response(
        StatusCode::OK,
        api.accounts.mail_directory().await?,
    ))
}

async fn invite(State(api): State<Api>, Input(data): Form<Invite>) -> Reply {
    let delivery = api
        .accounts
        .invite_account(&data.username, &data.display_name, data.email)
        .await?;
    Ok(json_response(
        StatusCode::CREATED,
        json!({"delivery":delivery}),
    ))
}

async fn resend(State(api): State<Api>, Input(data): Form<Resend>) -> Reply {
    Ok(sent(api.accounts.resend_setup(&data.principal_id).await?))
}

async fn room(State(api): State<Api>, Input(data): Form<Room>) -> Reply {
    Ok(sent(
        api.accounts.email_invitation(&data.invitation_id).await?,
    ))
}
