//! WebAuthn for enrolled workspaces. The device keeps the private key.
//! Only the random challenge and public creation options travel to the browser.
use super::{Account, Accounts, invalid, unavailable};
use crate::auth::{AuthState, EstablishedSession, Session, random_token};
use crate::errors::ProblemDetails;
use crate::health::current_utc_timestamp;
use crate::policy_guard::AllowedOrigin;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use passkey_auth::{
    AuthenticationResponse, AuthenticationState, CredentialId, PasskeyCredential,
    RegistrationResponse, RegistrationState, Webauthn,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const LOGIN: &str = "/api/v1/session/passkey/finish";
const ADD: &str = "/api/v1/session/passkeys/register";
const CONFIRM: &str = "/api/v1/session/passkeys/confirm";
const REMOVE: &str = "/api/v1/session/passkeys/remove";
const MAX_KEYS: i64 = 8;
const MAX_PENDING_LOGINS: usize = 240;
const VALID_FOR: Duration = Duration::from_secs(120);

pub(crate) struct RelyingParty {
    origin: String,
    id: String,
    verifier: Webauthn,
}

impl RelyingParty {
    pub(super) fn new(allowed: Option<&AllowedOrigin>, port: u16) -> Self {
        let (id, origin) = match allowed {
            Some(site) => (
                site.authority()
                    .split(':')
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                site.origin().to_owned(),
            ),
            None => ("localhost".to_owned(), format!("http://localhost:{port}")),
        };
        let verifier = Webauthn::new(&id, "TerminalQ", &origin)
            .require_user_verification(true)
            .require_user_handle(true)
            .strict_base64(true);
        Self {
            origin,
            id,
            verifier,
        }
    }

    pub(crate) fn site(&self) -> &'static str {
        if self.id == "localhost" {
            "localhost"
        } else {
            "https"
        }
    }

    pub(crate) fn accepts(&self, origin: &str) -> bool {
        self.origin == origin
    }
}

struct Registration {
    state: RegistrationState,
    principal: String,
    session: String,
    revision: i64,
    label: String,
}

#[derive(Default)]
pub(super) struct Ceremonies {
    // Authenticated enrollments have their own capacity, separate from anonymous requests.
    registrations: HashMap<String, (Instant, Registration)>,
    logins: HashMap<String, (Instant, AuthenticationState)>,
}

impl Ceremonies {
    fn start_login(&mut self, site: &RelyingParty, now: Instant) -> Result<Value, ProblemDetails> {
        self.logins
            .retain(|_, (started, _)| now.duration_since(*started) < VALID_FOR);
        if self.logins.len() >= MAX_PENDING_LOGINS {
            return Err(ProblemDetails::unavailable("/api/v1/session/passkey/start"));
        }
        let id = flow_id()?;
        let (options, state) = site.verifier.start_authentication(&[]);
        self.logins.insert(id.clone(), (now, state));
        Ok(json!({"flow_id":id, "challenge":options.challenge, "rp_id":options.rp_id}))
    }

    fn consume_login(&mut self, id: &str, now: Instant) -> Option<AuthenticationState> {
        let (started, state) = self.logins.remove(id)?;
        (now.duration_since(started) < VALID_FOR).then_some(state)
    }

    pub(super) fn cancel_registration(&mut self, principal: &str) {
        self.registrations
            .retain(|_, (_, start)| start.principal != principal);
    }
}

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct Summary {
    passkey_id: String,
    label: String,
    rp_id: String,
    created_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Assertion {
    flow_id: String,
    id: String,
    user_handle: String,
    client_data: String,
    authenticator_data: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attestation {
    flow_id: String,
    id: String,
    client_data: String,
    attestation_object: String,
}

fn flow_id() -> Result<String, ProblemDetails> {
    Ok(format!("flow_{}", random_token(16).map_err(unavailable)?))
}

fn encoded(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

// Require a first-party context in addition to the library's RP, signed origin,
// challenge, signature, user presence, verification and counter checks.
fn first_party(client_data: &str) -> bool {
    #[derive(Deserialize)]
    struct Context {
        #[serde(default, rename = "crossOrigin")]
        cross_origin: bool,
        #[serde(rename = "topOrigin")]
        top_origin: Option<String>,
    }
    encoded(client_data, 8192)
        && URL_SAFE_NO_PAD
            .decode(client_data)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Context>(&bytes).ok())
            .is_some_and(|context| !context.cross_origin && context.top_origin.is_none())
}

impl Accounts {
    pub(crate) async fn start_passkey_login(
        &self,
        site: &RelyingParty,
    ) -> Result<Value, ProblemDetails> {
        let mut directory = self.directory.lock().await;
        directory.passkeys.start_login(site, Instant::now())
    }

    pub(crate) async fn finish_passkey_login(
        &self,
        auth: &AuthState,
        site: &RelyingParty,
        data: Assertion,
    ) -> Result<EstablishedSession, ProblemDetails> {
        let denied = || ProblemDetails::unauthorized(LOGIN);
        let mut directory = self.directory.lock().await;
        let mut state = directory
            .passkeys
            .consume_login(&data.flow_id, Instant::now())
            .ok_or_else(denied)?;
        if !encoded(&data.id, 1400)
            || !encoded(&data.user_handle, 86)
            || !encoded(&data.signature, 2048)
            || !encoded(&data.authenticator_data, 8192)
            || !first_party(&data.client_data)
        {
            return Err(denied());
        }
        // Neither the asserted handle nor the ID is authority on its own.
        let row = sqlx::query("SELECT a.*, p.public_record, p.user_handle
            FROM account_passkeys p JOIN accounts a USING(principal_id)
            WHERE p.rp_id=? AND p.public_id=? AND p.user_handle=? AND a.enabled AND NOT a.must_change")
            .bind(&site.id).bind(&data.id).bind(&data.user_handle)
            .fetch_optional(&mut directory.db).await.map_err(unavailable)?.ok_or_else(denied)?;
        let account = Account::read(&row).map_err(unavailable)?;
        if !directory.throttle.allow(&account.username, Instant::now()) {
            return Err(denied());
        }
        let handle: String = row.try_get("user_handle").map_err(unavailable)?;
        state.user_handle = Some(URL_SAFE_NO_PAD.decode(handle).map_err(unavailable)?);
        let record: &str = row.try_get("public_record").map_err(unavailable)?;
        let mut key: PasskeyCredential = serde_json::from_str(record).map_err(unavailable)?;
        let response = AuthenticationResponse {
            id: data.id,
            authenticator_data: data.authenticator_data,
            signature: data.signature,
            client_data_json: data.client_data,
            user_handle: Some(data.user_handle),
        };
        let result = site
            .verifier
            .finish_authentication(&state, &response, &key)
            .map_err(|_| denied())?;
        if !result.user_verified {
            return Err(denied());
        }
        key.counter = result.new_counter;
        sqlx::query("UPDATE account_passkeys SET public_record=? WHERE public_id=?")
            .bind(serde_json::to_string(&key).map_err(unavailable)?)
            .bind(response.id)
            .execute(&mut directory.db)
            .await
            .map_err(unavailable)?;
        account.sign_in(auth)
    }

    pub(crate) async fn start_registration(
        &self,
        auth: &AuthState,
        session: &Session,
        site: &RelyingParty,
        password: Option<String>,
        label: String,
    ) -> Result<Value, ProblemDetails> {
        if label.is_empty()
            || label.trim() != label
            || label.chars().count() > 48
            || label.contains(char::is_control)
        {
            return Err(invalid(ADD, "Use a device name of 1 to 48 characters."));
        }
        let mut directory = self.directory.lock().await;
        let account = self
            .confirm_security_change(&mut directory, auth, session, password, ADD)
            .await?;
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT rp_id, user_handle, public_id FROM account_passkeys WHERE principal_id=?",
        )
        .bind(&account.principal_id)
        .fetch_all(&mut directory.db)
        .await
        .map_err(unavailable)?;
        if rows.len() >= MAX_KEYS as usize {
            return Err(invalid(
                ADD,
                "Remove a passkey before adding another. You can keep eight.",
            ));
        }
        let mut handle = None;
        let mut existing = Vec::new();
        for (rp, user_handle, public_id) in rows {
            if rp == site.id {
                handle = Some(URL_SAFE_NO_PAD.decode(user_handle).map_err(unavailable)?);
                existing.push(CredentialId::from_b64url(&public_id).map_err(unavailable)?);
            }
        }
        let handle = match handle {
            Some(bytes) => bytes,
            None => {
                let mut bytes = vec![0u8; 32];
                getrandom::getrandom(&mut bytes).map_err(unavailable)?;
                bytes
            }
        };
        let (options, state) = site.verifier.start_registration(
            &handle,
            &account.username,
            &account.display_name,
            &existing,
        );
        let id = flow_id()?;
        let pending = &mut directory.passkeys.registrations;
        pending.retain(|_, (time, registration)| {
            time.elapsed() < VALID_FOR && registration.principal != account.principal_id
        });
        if pending.len() >= 120 {
            return Err(ProblemDetails::unavailable(ADD));
        }
        pending.insert(
            id.clone(),
            (
                Instant::now(),
                Registration {
                    state,
                    label,
                    revision: account.revision,
                    session: session.session_id.clone(),
                    principal: account.principal_id,
                },
            ),
        );
        Ok(json!({
            "flow_id":id, "challenge":options.challenge, "rp_id":options.rp.id,
            "user_handle":options.user.id, "username":options.user.name, "display_name":options.user.display_name,
            "algorithms":options.pub_key_cred_params.iter().map(|item|item.alg).collect::<Vec<_>>(),
            "exclude_ids":options.exclude_credentials.iter().map(|item| &item.id).collect::<Vec<_>>(),
        }))
    }

    pub(crate) async fn finish_registration(
        &self,
        auth: &AuthState,
        session: &Session,
        site: &RelyingParty,
        data: Attestation,
    ) -> Result<(), ProblemDetails> {
        let denied = || {
            invalid(
                CONFIRM,
                "Couldn’t add this passkey. Try again or choose another device.",
            )
        };
        let mut directory = self.directory.lock().await;
        let (started, request) = directory
            .passkeys
            .registrations
            .remove(&data.flow_id)
            .ok_or_else(denied)?;
        if started.elapsed() >= VALID_FOR
            || request.session != session.session_id
            || request.principal != session.principal.principal_id
            || !auth.session_active(session)
            || !first_party(&data.client_data)
            || !encoded(&data.id, 1400)
            || !encoded(&data.attestation_object, 48000)
        {
            return Err(denied());
        }
        let response = RegistrationResponse {
            id: data.id,
            transports: Vec::new(),
            client_data_json: data.client_data,
            attestation_object: data.attestation_object,
        };
        let key = site
            .verifier
            .finish_registration(&request.state, &response)
            .map_err(|_| denied())?;
        if key.id.to_b64url() != response.id || key.id.as_bytes().len() > 1023 {
            return Err(denied());
        }
        let saved = sqlx::query("INSERT INTO account_passkeys
            (passkey_id, principal_id, rp_id, user_handle, public_id, public_record, label, created_at)
            SELECT ?,principal_id,?,?,?,?,?,? FROM accounts WHERE principal_id=? AND revision=? AND enabled AND NOT must_change
            AND (SELECT count(*) FROM account_passkeys WHERE principal_id=accounts.principal_id) < ?
            ON CONFLICT(public_id) DO NOTHING")
            .bind(format!("psk_{}", random_token(16).map_err(unavailable)?))
            .bind(&site.id).bind(URL_SAFE_NO_PAD.encode(request.state.user_id))
            .bind(response.id).bind(serde_json::to_string(&key).map_err(unavailable)?)
            .bind(request.label).bind(current_utc_timestamp()).bind(request.principal)
            .bind(request.revision).bind(MAX_KEYS)
            .execute(&mut directory.db).await.map_err(unavailable)?;
        if saved.rows_affected() != 1 {
            return Err(denied());
        }
        Ok(())
    }

    pub(crate) async fn remove_passkey(
        &self,
        auth: &AuthState,
        session: &Session,
        password: Option<String>,
        id: String,
    ) -> Result<(), ProblemDetails> {
        let mut directory = self.directory.lock().await;
        let account = self
            .confirm_security_change(&mut directory, auth, session, password, REMOVE)
            .await?;
        let removed =
            sqlx::query("DELETE FROM account_passkeys WHERE principal_id=? AND passkey_id=?")
                .bind(&account.principal_id)
                .bind(id)
                .execute(&mut directory.db)
                .await
                .map_err(unavailable)?;
        if removed.rows_affected() != 1 {
            return Err(invalid(REMOVE, "This passkey is no longer available."));
        }
        directory
            .passkeys
            .cancel_registration(&account.principal_id);
        auth.revoke_other_sessions(session).map_err(unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_challenges_are_single_use_and_expired_entries_release_capacity() {
        let site = RelyingParty::new(None, 7313);
        let mut pending = Ceremonies::default();
        let now = Instant::now();
        let login = pending.start_login(&site, now).unwrap();
        let id = login["flow_id"].as_str().unwrap();
        assert!(pending.consume_login(id, now).is_some());
        assert!(pending.consume_login(id, now).is_none());
        let another = pending.start_login(&site, now).unwrap();
        assert!(another["challenge"] != login["challenge"]);
        let id = another["flow_id"].as_str().unwrap();
        assert!(pending.consume_login(id, now + VALID_FOR).is_none());
        for _ in 0..MAX_PENDING_LOGINS {
            pending.start_login(&site, now).unwrap();
        }
        assert!(pending.start_login(&site, now).is_err());
        assert!(pending.start_login(&site, now + VALID_FOR).is_ok());
        assert_eq!(pending.logins.len(), 1);
    }

    #[test]
    fn relying_party_requires_the_exact_local_listener_or_configured_site() {
        let local = RelyingParty::new(None, 7313);
        assert_eq!(local.id, "localhost");
        assert!(local.accepts("http://localhost:7313"));
        assert!(!local.accepts("http://localhost:7314"));
        assert!(!local.accepts("http://127.0.0.1:7313"));
        let origin = AllowedOrigin::parse("https://workspace.example.test:8443").unwrap();
        let remote = RelyingParty::new(Some(&origin), 7313);
        assert_eq!(remote.id, "workspace.example.test");
        assert!(remote.accepts("https://workspace.example.test:8443"));
        for wrong in [
            "https://workspace.example.test",
            "https://example.test:8443",
            "https://sub.workspace.example.test:8443",
            "http://localhost:7313",
        ] {
            assert!(!remote.accepts(wrong));
        }
    }

    #[test]
    fn device_proofs_must_be_first_party_and_bounded() {
        let context = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
        assert!(first_party(&context(json!({"crossOrigin":false}))));
        assert!(!first_party(&context(json!({"crossOrigin":true}))));
        assert!(!first_party(&context(
            json!({"topOrigin":"https://other.example.test"})
        )));
        assert!(!first_party(&context(json!({"crossOrigin":"false"}))));
        assert!(!first_party("invalid"));
        assert!(!first_party(&context(json!({"extra":"x".repeat(8192)}))));
    }
}
