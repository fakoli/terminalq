//! One-time local browser bootstrap and opaque server-side sessions.

use crate::config::Mode;
use crate::policy_guard::AllowedOrigin;
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

/// Lifetime shared by the server-side bootstrap capability and launcher handoff.
pub const BOOTSTRAP_LIFETIME: std::time::Duration = std::time::Duration::from_secs(60);
/// Lifetime shared by opt-in remote-origin bootstrap codes and private handoff files.
pub const REMOTE_BOOTSTRAP_LIFETIME: std::time::Duration = std::time::Duration::from_secs(600);
const SESSION_LIFETIME_HOURS: i64 = 8;
const TOKEN_BYTES: usize = 32;
const SESSION_ID_BYTES: usize = 16;
/// Stable local owner identity shared by authentication and durable provisioning.
pub const LOCAL_OWNER_PRINCIPAL_ID: &str = "prn_owner_human";
/// Display name reconciled for the authenticated local owner at startup.
/// Matches the deterministic synthetic owner seed and contract examples.
pub const LOCAL_OWNER_DISPLAY_NAME: &str = terminalq_store::startup::SEED_OWNER_DISPLAY_NAME;

/// Safe authentication failure. No variant carries submitted credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    EntropyUnavailable,
    StateUnavailable,
    InvalidBootstrapSecret,
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EntropyUnavailable => formatter.write_str("secure local entropy is unavailable"),
            Self::StateUnavailable => formatter.write_str("authentication state is unavailable"),
            Self::InvalidBootstrapSecret => formatter.write_str("bootstrap exchange failed"),
        }
    }
}

impl std::error::Error for AuthError {}

/// Public, non-secret principal representation returned by the session API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionPrincipal<T = &'static str> {
    pub principal_id: T,
    pub kind: &'static str,
    pub display_name: T,
    pub role: &'static str,
    pub owner_principal_id: Option<&'static str>,
}

/// Public session metadata. It never contains the cookie credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Session {
    pub session_id: String,
    pub principal: SessionPrincipal<String>,
    pub mode: Mode,
    pub issued_at: String,
    pub expires_at: String,
}

struct SessionRecord {
    session: Session,
    expires_at: DateTime<Utc>,
}

struct BootstrapCapability {
    digest: [u8; TOKEN_BYTES],
    expires_at: Instant,
}

struct AuthInner {
    bootstrap: Option<BootstrapCapability>,
    sessions: HashMap<[u8; TOKEN_BYTES], SessionRecord>,
}

impl AuthInner {
    fn clear_expired_bootstrap(&mut self, now: Instant) {
        if self
            .bootstrap
            .as_ref()
            .is_some_and(|bootstrap| bootstrap.expires_at <= now)
        {
            self.bootstrap = None;
        }
    }
}

/// Shared authentication state for one local server process.
#[derive(Clone)]
pub struct AuthState {
    inner: Arc<Mutex<AuthInner>>,
    mode: Mode,
    principal: SessionPrincipal,
    allowed_origin: Option<AllowedOrigin>,
    pub(crate) accounts: Option<Arc<crate::accounts::Accounts>>,
}

/// Non-debuggable one-time value handed directly from `tq start` to its browser launcher.
pub struct BootstrapSecret(Vec<u8>);

impl BootstrapSecret {
    /// Borrows the value only while constructing the private launcher handoff.
    pub fn expose_for_launcher(&self) -> &str {
        std::str::from_utf8(&self.0).expect("generated hexadecimal bootstrap is UTF-8")
    }
}

impl Drop for BootstrapSecret {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

/// Successful exchange result. The credential is kept separate from the JSON
/// session representation and is consumed only by the Set-Cookie response.
pub(crate) struct EstablishedSession {
    pub(crate) credential: String,
    pub(crate) session: Session,
}

impl AuthState {
    /// Creates state and returns its one-time value to the process launcher only.
    pub fn generate_for_launcher(mode: Mode) -> Result<(Self, BootstrapSecret), AuthError> {
        let secret = BootstrapSecret(random_token(TOKEN_BYTES)?.into_bytes());
        let state = Self::from_bootstrap_digest(
            digest(&secret.0),
            mode,
            BOOTSTRAP_LIFETIME,
            default_principal(),
        );
        Ok((state, secret))
    }

    /// Creates state for an opt-in HTTPS remote origin with a 10-minute one-time bootstrap secret.
    pub fn generate_for_remote_origin(
        mode: Mode,
        allowed_origin: AllowedOrigin,
    ) -> Result<(Self, BootstrapSecret), AuthError> {
        let secret = BootstrapSecret(random_token(TOKEN_BYTES)?.into_bytes());
        let state = Self::from_bootstrap_digest(
            digest(&secret.0),
            mode,
            REMOTE_BOOTSTRAP_LIFETIME,
            default_principal(),
        )
        .with_allowed_origin(Some(allowed_origin));
        Ok((state, secret))
    }

    /// Attaches or clears the opt-in HTTPS origin permitted alongside loopback.
    pub fn with_allowed_origin(mut self, allowed_origin: Option<AllowedOrigin>) -> Self {
        self.allowed_origin = allowed_origin;
        self
    }

    /// Returns the configured opt-in HTTPS origin, if any.
    pub fn allowed_origin(&self) -> Option<&AllowedOrigin> {
        self.allowed_origin.as_ref()
    }

    /// Creates state from a caller-supplied bootstrap value.
    ///
    /// This constructor exists for deterministic tests; production startup uses
    /// [`Self::generate_for_launcher`]. Only a digest is kept.
    pub fn from_bootstrap_secret(secret: &str, mode: Mode) -> Self {
        Self::from_bootstrap_secret_with_lifetime(secret, mode, BOOTSTRAP_LIFETIME)
    }

    /// Creates deterministic bootstrap state for a specific test principal.
    pub fn from_bootstrap_secret_for_principal(
        secret: &str,
        mode: Mode,
        principal: SessionPrincipal,
    ) -> Self {
        Self::from_bootstrap_digest(
            digest(secret.as_bytes()),
            mode,
            BOOTSTRAP_LIFETIME,
            principal,
        )
    }

    fn from_bootstrap_secret_with_lifetime(
        secret: &str,
        mode: Mode,
        lifetime: std::time::Duration,
    ) -> Self {
        Self::from_bootstrap_digest(
            digest(secret.as_bytes()),
            mode,
            lifetime,
            default_principal(),
        )
    }

    fn from_bootstrap_digest(
        digest: [u8; TOKEN_BYTES],
        mode: Mode,
        lifetime: std::time::Duration,
        principal: SessionPrincipal,
    ) -> Self {
        let now = Instant::now();
        let expires_at = now.checked_add(lifetime).unwrap_or(now);
        Self {
            inner: Arc::new(Mutex::new(AuthInner {
                bootstrap: Some(BootstrapCapability { digest, expires_at }),
                sessions: HashMap::new(),
            })),
            mode,
            principal,
            allowed_origin: None,
            accounts: None,
        }
    }

    /// Creates fail-closed state when secure startup entropy is unavailable.
    pub(crate) fn disabled(mode: Mode) -> Self {
        Self {
            inner: Arc::new(Mutex::new(AuthInner {
                bootstrap: None,
                sessions: HashMap::new(),
            })),
            mode,
            principal: default_principal(),
            allowed_origin: None,
            accounts: None,
        }
    }

    /// Native workspaces never have a redeemable launcher capability.
    pub fn for_accounts(mode: Mode, accounts: crate::accounts::Accounts) -> Self {
        Self {
            accounts: Some(Arc::new(accounts)),
            ..Self::disabled(mode)
        }
    }

    /// Reports whether the private launcher handoff is still redeemable.
    pub fn bootstrap_pending(&self) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        inner.clear_expired_bootstrap(Instant::now());
        inner.bootstrap.is_some()
    }

    /// Revokes the one-time bootstrap capability during launcher cleanup.
    pub fn expire_bootstrap(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.bootstrap = None;
        }
    }

    /// Atomically consumes the bootstrap value and creates one opaque session.
    pub(crate) fn exchange(&self, submitted: &str) -> Result<EstablishedSession, AuthError> {
        let submitted_digest = digest(submitted.as_bytes());
        let mut inner = self.inner.lock().map_err(|_| AuthError::StateUnavailable)?;
        inner.clear_expired_bootstrap(Instant::now());
        let Some(expected) = inner.bootstrap.as_ref().map(|bootstrap| &bootstrap.digest) else {
            return Err(AuthError::InvalidBootstrapSecret);
        };
        if !constant_time_eq(expected, &submitted_digest) {
            return Err(AuthError::InvalidBootstrapSecret);
        }

        let session = self.mint(
            &mut inner,
            SessionPrincipal {
                principal_id: self.principal.principal_id.to_owned(),
                display_name: self.principal.display_name.to_owned(),
                kind: self.principal.kind,
                role: self.principal.role,
                owner_principal_id: self.principal.owner_principal_id,
            },
        )?;
        inner.bootstrap = None;
        Ok(session)
    }

    pub(crate) fn sign_in(
        &self,
        principal: SessionPrincipal<String>,
    ) -> Result<EstablishedSession, AuthError> {
        let mut inner = self.inner.lock().map_err(|_| AuthError::StateUnavailable)?;
        self.mint(&mut inner, principal)
    }

    pub(crate) fn session_active(&self, session: &Session) -> bool {
        self.inner.lock().is_ok_and(|inner| {
            inner
                .sessions
                .values()
                .any(|record| record.session == *session && record.expires_at > utc_now())
        })
    }

    pub(crate) fn revoke_other_sessions(&self, keep: &Session) -> Result<(), AuthError> {
        let mut inner = self.inner.lock().map_err(|_| AuthError::StateUnavailable)?;
        inner.sessions.retain(|_, record| {
            record.session.principal.principal_id != keep.principal.principal_id
                || record.session.session_id == keep.session_id
        });
        Ok(())
    }

    pub(crate) fn revoke_sessions(
        &self,
        principal_id: &str,
        session_id: Option<&str>,
    ) -> Result<(), AuthError> {
        let mut inner = self.inner.lock().map_err(|_| AuthError::StateUnavailable)?;
        inner.sessions.retain(|_, record| {
            record.session.principal.principal_id != principal_id
                || session_id.is_some_and(|id| record.session.session_id != id)
        });
        Ok(())
    }

    fn mint(
        &self,
        inner: &mut AuthInner,
        principal: SessionPrincipal<String>,
    ) -> Result<EstablishedSession, AuthError> {
        let credential = random_token(TOKEN_BYTES)?;
        let session_id = format!("ses_{}", random_token(SESSION_ID_BYTES)?);
        let issued_at = utc_now();
        let expires_at = issued_at + ChronoDuration::hours(SESSION_LIFETIME_HOURS);
        let session = Session {
            session_id,
            principal,
            mode: self.mode,
            issued_at: issued_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            expires_at: expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        };
        inner
            .sessions
            .retain(|_, record| record.expires_at > issued_at);
        inner.sessions.insert(
            digest(credential.as_bytes()),
            SessionRecord {
                session: session.clone(),
                expires_at,
            },
        );
        Ok(EstablishedSession {
            credential,
            session,
        })
    }

    /// Resolves an opaque cookie credential to its non-secret session metadata.
    pub(crate) fn authenticate(&self, credential: &str) -> Option<Session> {
        if credential.len() != TOKEN_BYTES * 2
            || !credential
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return None;
        }
        let key = digest(credential.as_bytes());
        let now = utc_now();
        let mut inner = self.inner.lock().ok()?;
        inner.sessions.retain(|_, record| record.expires_at > now);
        inner
            .sessions
            .get(&key)
            .map(|record| record.session.clone())
    }
}

fn default_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: LOCAL_OWNER_PRINCIPAL_ID,
        kind: "human",
        display_name: LOCAL_OWNER_DISPLAY_NAME,
        role: "owner",
        owner_principal_id: None,
    }
}

fn utc_now() -> DateTime<Utc> {
    SystemTime::now().into()
}

pub(crate) fn random_token(bytes: usize) -> Result<String, AuthError> {
    let mut random = vec![0_u8; bytes];
    getrandom::getrandom(&mut random).map_err(|_| AuthError::EntropyUnavailable)?;
    Ok(hex(&random))
}

fn digest(value: &[u8]) -> [u8; TOKEN_BYTES] {
    Sha256::digest(value).into()
}

pub(crate) fn constant_time_eq(left: &[u8; TOKEN_BYTES], right: &[u8; TOKEN_BYTES]) -> bool {
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(char::from(DIGITS[usize::from(byte >> 4)]));
        encoded.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_credentials_are_distinct_and_not_debuggable() {
        let (state, bootstrap) =
            AuthState::generate_for_launcher(Mode::Synthetic).expect("secure entropy");
        assert!(state.bootstrap_pending());
        let established = state
            .exchange(bootstrap.expose_for_launcher())
            .expect("first exchange");
        assert!(!state.bootstrap_pending());
        assert_eq!(established.credential.len(), TOKEN_BYTES * 2);
        assert!(
            !established
                .session
                .session_id
                .contains(&established.credential)
        );
        assert_eq!(
            state.authenticate(&established.credential),
            Some(established.session)
        );
    }

    #[test]
    fn expired_bootstrap_is_rejected_and_cleared() {
        let state = AuthState::from_bootstrap_secret_with_lifetime(
            "expired",
            Mode::Synthetic,
            std::time::Duration::ZERO,
        );

        assert!(matches!(
            state.exchange("expired"),
            Err(AuthError::InvalidBootstrapSecret)
        ));
        assert!(!state.bootstrap_pending());
    }

    #[test]
    fn cleanup_invalidation_is_atomic_and_idempotent() {
        let state = AuthState::from_bootstrap_secret("correct", Mode::Synthetic);

        state.expire_bootstrap();
        state.expire_bootstrap();

        assert!(!state.bootstrap_pending());
        assert!(matches!(
            state.exchange("correct"),
            Err(AuthError::InvalidBootstrapSecret)
        ));
    }

    #[test]
    fn invalid_bootstrap_does_not_consume_the_valid_value() {
        let state = AuthState::from_bootstrap_secret("correct", Mode::Synthetic);
        assert!(matches!(
            state.exchange("wrong"),
            Err(AuthError::InvalidBootstrapSecret)
        ));
        assert!(state.exchange("correct").is_ok());
        assert!(matches!(
            state.exchange("correct"),
            Err(AuthError::InvalidBootstrapSecret)
        ));
    }
}
