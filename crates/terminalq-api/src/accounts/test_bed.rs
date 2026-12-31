//! Only the managed test installation opts in. The API cannot choose a
//! destination, run a command, open a database for maintenance or seed content.
use super::{Accounts, AuthState, LOCAL_OWNER_PRINCIPAL_ID, ProblemDetails, Session, invalid};
use crate::config::{AppConfig, Mode};
use crate::errors::ForbiddenCode;
use crate::policy_guard::AllowedOrigin;
use serde::{Deserialize, Serialize};

pub(crate) const PATH: &str = "/api/v1/accounts/test-bed";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Preview {
    revision: String,
    rooms: u32,
    messages: u32,
    drafts: u32,
    invitations: u32,
    members: u32,
    busy: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Scope {
    Desk,
    OwnerOnly,
}

fn valid_revision(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn unavailable() -> ProblemDetails {
    ProblemDetails::unavailable(PATH)
}

impl Accounts {
    /// No ambient opt-in in synthetic mode or on an unconfigured listener.
    pub fn with_test_bed(
        mut self,
        config: &AppConfig,
        live_opt_in: bool,
        origin: Option<&AllowedOrigin>,
    ) -> Result<Self, &'static str> {
        if config.mode != Mode::Live || !live_opt_in {
            return Ok(self);
        }
        if let Some(enabled) = std::env::var_os("TERMINALQ_TEST_BED") {
            if enabled != "1" || origin.is_none() || !cfg!(unix) {
                return Err(
                    "Test bed controls require an explicit HTTPS origin and a local Unix controller.",
                );
            }
            self.test_bed = Some(config.home.join("test-bed.sock"));
        }
        Ok(self)
    }

    pub(super) fn is_test_bed_owner(&self, session: &Session) -> bool {
        session.principal.principal_id == LOCAL_OWNER_PRINCIPAL_ID
            && session.principal.role == "owner"
    }

    fn check_owner(&self, auth: &AuthState, session: &Session) -> Result<(), ProblemDetails> {
        if !auth.session_active(session) {
            return Err(ProblemDetails::unauthorized(PATH));
        }
        if !self.is_test_bed_owner(session) || self.test_bed.is_none() {
            return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, PATH));
        }
        Ok(())
    }

    pub(crate) async fn preview_reset(
        &self,
        auth: &AuthState,
        session: &Session,
    ) -> Result<Preview, ProblemDetails> {
        self.check_owner(auth, session)?;
        let result = self.controller("preview\n").await?;
        let preview: Preview = serde_json::from_slice(&result).map_err(|_| unavailable())?;
        if !valid_revision(&preview.revision) {
            return Err(unavailable());
        }
        Ok(preview)
    }

    pub(crate) async fn schedule_reset(
        &self,
        auth: &AuthState,
        session: &Session,
        scope: Scope,
        revision: &str,
        confirmation: &str,
        password: Option<String>,
    ) -> Result<(), ProblemDetails> {
        self.check_owner(auth, session)?;
        if confirmation != "RESET"
            || !valid_revision(revision)
            || password
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.chars().count() > 128)
        {
            return Err(invalid(PATH, "Check the reset preview and type RESET."));
        }
        let scope = match scope {
            Scope::Desk => "desk",
            Scope::OwnerOnly => "owner_only",
        };
        let mut directory = self.directory.lock().await;
        self.confirm_security_change(&mut directory, auth, session, password, PATH)
            .await?;
        self.check_owner(auth, session)?;
        let receipt = self
            .controller(&format!("reset {scope} {revision}\n"))
            .await?;
        match receipt.as_slice() {
            b"scheduled\n" => Ok(()),
            b"changed\n" => Err(ProblemDetails::stale_revision_conflict(PATH)),
            _ => Err(unavailable()),
        }
    }

    #[cfg(unix)]
    async fn controller(&self, command: &str) -> Result<Vec<u8>, ProblemDetails> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::UnixStream;
        let path = self.test_bed.as_deref().ok_or_else(unavailable)?;
        tokio::time::timeout(Duration::from_secs(3), async {
            let parent = path
                .parent()
                .ok_or_else(unavailable)?
                .symlink_metadata()
                .map_err(|_| unavailable())?;
            let socket = path.symlink_metadata().map_err(|_| unavailable())?;
            if !parent.is_dir()
                || parent.mode() & 0o077 != 0
                || !socket.file_type().is_socket()
                || socket.mode() & 0o077 != 0
                || socket.uid() != parent.uid()
            {
                return Err(unavailable());
            }
            let mut stream = UnixStream::connect(path).await.map_err(|_| unavailable())?;
            if stream.peer_cred().map_err(|_| unavailable())?.uid() != parent.uid() {
                return Err(unavailable());
            }
            stream
                .write_all(command.as_bytes())
                .await
                .map_err(|_| unavailable())?;
            stream.shutdown().await.map_err(|_| unavailable())?;
            let mut receipt = Vec::new();
            stream
                .take(513)
                .read_to_end(&mut receipt)
                .await
                .map_err(|_| unavailable())?;
            if receipt.len() > 512 {
                return Err(unavailable());
            }
            Ok(receipt)
        })
        .await
        .map_err(|_| unavailable())?
    }

    #[cfg(not(unix))]
    async fn controller(&self, _command: &str) -> Result<Vec<u8>, ProblemDetails> {
        Err(unavailable())
    }
}
