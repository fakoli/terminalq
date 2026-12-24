//! One-time local browser bootstrap and opaque server-side sessions.

use crate::config::Mode;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const SESSION_LIFETIME_HOURS: i64 = 8;
const TOKEN_BYTES: usize = 32;
const SESSION_ID_BYTES: usize = 16;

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
pub struct SessionPrincipal {
    pub principal_id: &'static str,
    pub kind: &'static str,
    pub display_name: &'static str,
    pub role: &'static str,
    pub owner_principal_id: Option<&'static str>,
}

/// Public session metadata. It never contains the cookie credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Session {
    pub session_id: String,
    pub principal: SessionPrincipal,
    pub mode: Mode,
    pub issued_at: String,
    pub expires_at: String,
}

struct SessionRecord {
    session: Session,
    expires_at: DateTime<Utc>,
}

struct AuthInner {
    bootstrap_digest: Option<[u8; TOKEN_BYTES]>,
    sessions: HashMap<[u8; TOKEN_BYTES], SessionRecord>,
}

/// Shared authentication state for one local server process.
#[derive(Clone)]
pub struct AuthState {
    inner: Arc<Mutex<AuthInner>>,
    mode: Mode,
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
        let state = Self {
            inner: Arc::new(Mutex::new(AuthInner {
                bootstrap_digest: Some(digest(&secret.0)),
                sessions: HashMap::new(),
            })),
            mode,
        };
        Ok((state, secret))
    }

    /// Creates state from a caller-supplied bootstrap value.
    ///
    /// This constructor exists for deterministic tests; production startup uses
    /// [`Self::generate_for_launcher`]. Only a digest is kept.
    pub fn from_bootstrap_secret(secret: &str, mode: Mode) -> Self {
        Self {
            inner: Arc::new(Mutex::new(AuthInner {
                bootstrap_digest: Some(digest(secret.as_bytes())),
                sessions: HashMap::new(),
            })),
            mode,
        }
    }

    /// Creates fail-closed state when secure startup entropy is unavailable.
    pub(crate) fn disabled(mode: Mode) -> Self {
        Self {
            inner: Arc::new(Mutex::new(AuthInner {
                bootstrap_digest: None,
                sessions: HashMap::new(),
            })),
            mode,
        }
    }

    /// Reports whether the private launcher handoff is still redeemable.
    pub fn bootstrap_pending(&self) -> bool {
        self.inner
            .lock()
            .is_ok_and(|inner| inner.bootstrap_digest.is_some())
    }

    /// Atomically consumes the bootstrap value and creates one opaque session.
    pub(crate) fn exchange(&self, submitted: &str) -> Result<EstablishedSession, AuthError> {
        let submitted_digest = digest(submitted.as_bytes());
        let mut inner = self.inner.lock().map_err(|_| AuthError::StateUnavailable)?;
        let Some(expected) = inner.bootstrap_digest.as_ref() else {
            return Err(AuthError::InvalidBootstrapSecret);
        };
        if !constant_time_eq(expected, &submitted_digest) {
            return Err(AuthError::InvalidBootstrapSecret);
        }

        let credential = random_token(TOKEN_BYTES)?;
        let session_id = format!("ses_{}", random_token(SESSION_ID_BYTES)?);
        let issued_at = utc_now();
        let expires_at = issued_at + Duration::hours(SESSION_LIFETIME_HOURS);
        let session = Session {
            session_id,
            principal: SessionPrincipal {
                principal_id: "prn_owner_human",
                kind: "human",
                display_name: "Local Owner",
                role: "owner",
                owner_principal_id: None,
            },
            mode: self.mode,
            issued_at: issued_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            expires_at: expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        };
        inner.bootstrap_digest = None;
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

fn utc_now() -> DateTime<Utc> {
    SystemTime::now().into()
}

fn random_token(bytes: usize) -> Result<String, AuthError> {
    let mut random = vec![0_u8; bytes];
    getrandom::getrandom(&mut random).map_err(|_| AuthError::EntropyUnavailable)?;
    Ok(hex(&random))
}

fn digest(value: &[u8]) -> [u8; TOKEN_BYTES] {
    Sha256::digest(value).into()
}

fn constant_time_eq(left: &[u8; TOKEN_BYTES], right: &[u8; TOKEN_BYTES]) -> bool {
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
