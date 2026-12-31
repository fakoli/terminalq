//! Email provides delivery and possession checks, never an account or a room grant.
mod challenges;
#[cfg(test)]
mod tests;
mod transport;

use super::{
    Account, Accounts, Directory, PASSWORD_GUIDE, invalid, new_hash, normalize_username, passkeys,
    unavailable, valid_password,
};
use crate::auth::{AuthState, LOCAL_OWNER_PRINCIPAL_ID, Session, random_token};
use crate::errors::ProblemDetails;
use crate::policy_guard::AllowedOrigin;
pub(super) use challenges::Challenges;
use challenges::{Purpose, Target};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{Connection, Row};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Semaphore;
pub(super) use transport::Mailer;
use transport::Message;

const SETUP: &str = "/api/v1/accounts/invite";
const RESEND: &str = "/api/v1/accounts/resend";
const RECOVERY: &str = "/api/v1/session/recovery/complete";
const VERIFY: &str = "/api/v1/session/email/start";
const ELEVATE: &str = "/api/v1/session/elevation/start";
const ROOM: &str = "/api/v1/invitations/email";

#[derive(Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Delivery {
    Accepted,
    Limited,
    Failed,
}

pub(super) fn valid_email(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    address.len() <= 254
        && (1..=64).contains(&local.len())
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
        && !domain.contains(':')
        && AllowedOrigin::parse(&format!("https://{domain}")).is_ok()
}

fn check_address(address: &str, path: &str) -> Result<(), ProblemDetails> {
    if valid_email(address) {
        Ok(())
    } else {
        Err(invalid(
            path,
            "Enter a single email address, without a name.",
        ))
    }
}

fn wrong_code() -> ProblemDetails {
    invalid(RECOVERY, "Check the latest code or request a new one.")
}

impl Directory {
    async fn verified_email(&mut self, principal: &str) -> Result<Option<String>, ProblemDetails> {
        sqlx::query_scalar("SELECT address FROM account_email WHERE principal_id=? AND verified")
            .bind(principal)
            .fetch_optional(&mut self.db)
            .await
            .map_err(unavailable)
    }
}

impl Accounts {
    pub(crate) fn email_enabled(&self) -> bool {
        self.mailer.is_some()
    }

    pub(crate) fn passkey_site(&self) -> &'static str {
        self.relying_party
            .as_ref()
            .map_or("disabled", passkeys::RelyingParty::site)
    }

    fn delivery(&self, path: &str) -> Result<&Mailer, ProblemDetails> {
        self.mailer
            .as_ref()
            .ok_or_else(|| invalid(path, "This workspace has email turned off."))
    }

    pub(crate) async fn security(&self, session: &Session) -> Result<Value, ProblemDetails> {
        let id = &session.principal.principal_id;
        let mut directory = self.directory.lock().await;
        let email = directory.verified_email(id).await?;
        let verification = if self.email_enabled() && email.is_some() {
            if directory.mail.elevated(session) {
                "confirmed"
            } else {
                "email"
            }
        } else {
            "password"
        };
        let keys = sqlx::query_as::<_, passkeys::Summary>(
            "SELECT passkey_id, label, rp_id, created_at
            FROM account_passkeys WHERE principal_id=? ORDER BY created_at, passkey_id",
        )
        .bind(id)
        .fetch_all(&mut directory.db)
        .await
        .map_err(unavailable)?;
        let mut security = json!({
            "email_enabled":self.email_enabled(), "passkey_site":self.passkey_site(),
            "email":email, "verification":verification, "passkeys":keys
        });
        if self.test_bed.is_some() && self.is_test_bed_owner(session) {
            security["test_bed"] = json!(true);
        }
        Ok(security)
    }

    pub(crate) async fn mail_directory(&self) -> Result<Value, ProblemDetails> {
        let mut directory = self.directory.lock().await;
        let rows: Vec<(String, bool)> = sqlx::query_as(
            "SELECT principal_id, verified FROM account_email JOIN accounts USING (principal_id)
             WHERE enabled AND verified<>must_change AND principal_id<>? ORDER BY principal_id",
        )
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .fetch_all(&mut directory.db)
        .await
        .map_err(unavailable)?;
        let mut setup = Vec::new();
        let mut verified = Vec::new();
        for (id, ready) in rows {
            if ready {
                verified.push(id);
            } else {
                setup.push(id);
            }
        }
        Ok(json!({"email_enabled":self.email_enabled(), "setup":setup, "verified":verified}))
    }

    // A verified inbox can confirm a sensitive change for ten minutes within one
    // authenticated session. Offline accounts must supply the current password.
    pub(super) async fn confirm_security_change(
        &self,
        directory: &mut Directory,
        auth: &AuthState,
        session: &Session,
        password: Option<String>,
        path: &str,
    ) -> Result<Account, ProblemDetails> {
        let id = &session.principal.principal_id;
        if self.email_enabled() && directory.verified_email(id).await?.is_some() {
            if !directory.mail.elevated(session) || !auth.session_active(session) {
                return Err(invalid(path, "Confirm your identity again in My account."));
            }
            let row = sqlx::query(
                "SELECT * FROM accounts WHERE principal_id=? AND enabled AND NOT must_change",
            )
            .bind(id)
            .fetch_optional(&mut directory.db)
            .await
            .map_err(unavailable)?
            .ok_or_else(|| ProblemDetails::unauthorized(path))?;
            Account::read(&row).map_err(unavailable)
        } else {
            directory
                .confirm_password(auth, session, password.unwrap_or_default(), path)
                .await
        }
    }

    pub(crate) async fn invite_account(
        &self,
        username: &str,
        name: &str,
        email: String,
    ) -> Result<Delivery, ProblemDetails> {
        self.delivery(SETUP)?;
        check_address(&email, SETUP)?;
        let account = self
            .create_member(
                username,
                name,
                random_token(32).map_err(unavailable)?,
                Some(&email),
            )
            .await?;
        // Delivery is separate from creation. A failed provider never requires a second account.
        Ok(self
            .resend_setup(&account.principal_id)
            .await
            .unwrap_or(Delivery::Failed))
    }

    pub(crate) async fn resend_setup(&self, principal: &str) -> Result<Delivery, ProblemDetails> {
        let mailer = self.delivery(RESEND)?;
        let mut directory = self.directory.lock().await;
        let row = sqlx::query(
            "SELECT principal_id, username, address, revision, must_change
            FROM accounts JOIN account_email USING(principal_id)
            WHERE principal_id=? AND enabled AND must_change AND NOT verified",
        )
        .bind(principal)
        .fetch_optional(&mut directory.db)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| {
            invalid(
                RESEND,
                "Choose a member who still needs to set up their account.",
            )
        })?;
        let target = existing_target(row, Purpose::Setup)?;
        let message = directory
            .mail
            .prepare(&mailer.origin, target, Instant::now())?;
        drop(directory);
        Ok(deliver(mailer, message).await)
    }

    /// Return before even looking up an account. Known, unknown, disabled, limited
    /// and unconfigured names all receive the same public acknowledgement.
    pub(crate) fn request_recovery(self: &Arc<Self>, username: String) {
        static WORK: Semaphore = Semaphore::const_new(16);
        let Ok(permit) = WORK.try_acquire() else {
            return;
        };
        let accounts = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = accounts.send_recovery(&username).await;
        });
    }

    async fn send_recovery(&self, username: &str) -> Result<Delivery, ProblemDetails> {
        let mailer = self.delivery(RECOVERY)?;
        let name = normalize_username(username).ok_or_else(wrong_code)?;
        let mut directory = self.directory.lock().await;
        let row = sqlx::query("SELECT principal_id,username,address,revision,must_change FROM accounts
            JOIN account_email USING(principal_id) WHERE username=? AND enabled AND verified<>must_change")
            .bind(name).fetch_optional(&mut directory.db).await.map_err(unavailable)?.ok_or_else(wrong_code)?;
        let setup: bool = row.try_get("must_change").map_err(unavailable)?;
        let target = existing_target(
            row,
            if setup {
                Purpose::Setup
            } else {
                Purpose::Recovery
            },
        )?;
        let message = directory
            .mail
            .prepare(&mailer.origin, target, Instant::now())?;
        drop(directory);
        Ok(deliver(mailer, message).await)
    }

    pub(crate) async fn complete_recovery(
        &self,
        auth: &AuthState,
        username: &str,
        code: &str,
        password: String,
    ) -> Result<(), ProblemDetails> {
        if !valid_password(&password) {
            return Err(invalid(RECOVERY, PASSWORD_GUIDE));
        }
        let name = normalize_username(username).ok_or_else(wrong_code)?;
        let mut directory = self.directory.lock().await;
        let row: Option<(String, i64, bool, String)> = sqlx::query_as(
            "SELECT principal_id, revision, must_change, address FROM accounts JOIN account_email USING(principal_id)
             WHERE username=? AND enabled AND verified<>must_change",
        ).bind(name).fetch_optional(&mut directory.db).await.map_err(unavailable)?;
        let (id, revision, setup, address) = row.ok_or_else(wrong_code)?;
        let purpose = if setup {
            Purpose::Setup
        } else {
            Purpose::Recovery
        };
        let target = directory.mail.take(&id, purpose, None, code, RECOVERY)?;
        if target.revision != revision || target.address != address {
            return Err(wrong_code());
        }
        let hash = new_hash(password, RECOVERY).await?;
        let mut tx = directory.db.begin().await.map_err(unavailable)?;
        let changed = sqlx::query(
            "UPDATE accounts SET password_phc=?,must_change=0,revision=revision+1
            WHERE principal_id=? AND enabled AND revision=?",
        )
        .bind(hash)
        .bind(&id)
        .bind(revision)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        if changed.rows_affected() != 1 {
            return Err(wrong_code());
        }
        sqlx::query("UPDATE account_email SET verified=1 WHERE principal_id=?")
            .bind(&id)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        auth.revoke_sessions(&id, None).map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        directory.forget_pending(&id);
        Ok(())
    }

    pub(crate) async fn verify_address(
        &self,
        auth: &AuthState,
        session: &Session,
        password: Option<String>,
        address: String,
    ) -> Result<Delivery, ProblemDetails> {
        let mailer = self.delivery(VERIFY)?;
        check_address(&address, VERIFY)?;
        let mut directory = self.directory.lock().await;
        let account = self
            .confirm_security_change(&mut directory, auth, session, password, VERIFY)
            .await?;
        let target = Target {
            principal: account.principal_id,
            revision: account.revision,
            username: account.username,
            address,
            session: Some(session.session_id.clone()),
            purpose: Purpose::Verify,
        };
        let message = directory
            .mail
            .prepare(&mailer.origin, target, Instant::now())?;
        drop(directory);
        Ok(deliver(mailer, message).await)
    }

    pub(crate) async fn request_elevation(
        &self,
        session: &Session,
    ) -> Result<Delivery, ProblemDetails> {
        let mailer = self.delivery(ELEVATE)?;
        let mut directory = self.directory.lock().await;
        let row = sqlx::query("SELECT principal_id,username,address,revision FROM accounts JOIN account_email USING(principal_id)
            WHERE principal_id=? AND enabled AND verified AND NOT must_change")
            .bind(&session.principal.principal_id).fetch_optional(&mut directory.db).await.map_err(unavailable)?
            .ok_or_else(|| invalid(ELEVATE, "Add a verified email in My account first."))?;
        let mut target = existing_target(row, Purpose::Elevate)?;
        target.session = Some(session.session_id.clone());
        let message = directory
            .mail
            .prepare(&mailer.origin, target, Instant::now())?;
        drop(directory);
        Ok(deliver(mailer, message).await)
    }

    pub(crate) async fn confirm_code(
        &self,
        auth: &AuthState,
        session: &Session,
        code: &str,
        elevation: bool,
    ) -> Result<(), ProblemDetails> {
        let (purpose, path) = if elevation {
            (Purpose::Elevate, "/api/v1/session/elevation/confirm")
        } else {
            (Purpose::Verify, "/api/v1/session/email/confirm")
        };
        let id = &session.principal.principal_id;
        let mut directory = self.directory.lock().await;
        let target = directory
            .mail
            .take(id, purpose, Some(&session.session_id), code, path)?;
        let current: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM accounts
            WHERE principal_id=? AND revision=? AND enabled AND NOT must_change)",
        )
        .bind(id)
        .bind(target.revision)
        .fetch_one(&mut directory.db)
        .await
        .map_err(unavailable)?;
        if !current || !auth.session_active(session) {
            return Err(ProblemDetails::unauthorized(path));
        }
        if !elevation {
            sqlx::query(
                "INSERT INTO account_email(principal_id,address,verified) VALUES(?,?,1)
                ON CONFLICT(principal_id) DO UPDATE SET address=excluded.address, verified=1",
            )
            .bind(id)
            .bind(target.address)
            .execute(&mut directory.db)
            .await
            .map_err(unavailable)?;
            directory.forget_pending(id);
        }
        directory.mail.elevate(session);
        Ok(())
    }

    pub(crate) async fn remove_email(
        &self,
        auth: &AuthState,
        session: &Session,
        password: Option<String>,
    ) -> Result<(), ProblemDetails> {
        let mut directory = self.directory.lock().await;
        let account = self
            .confirm_security_change(
                &mut directory,
                auth,
                session,
                password,
                "/api/v1/session/email/remove",
            )
            .await?;
        sqlx::query("DELETE FROM account_email WHERE principal_id=?")
            .bind(&account.principal_id)
            .execute(&mut directory.db)
            .await
            .map_err(unavailable)?;
        directory.forget_pending(&account.principal_id);
        Ok(())
    }

    pub(crate) async fn email_invitation(
        &self,
        invitation: &str,
    ) -> Result<Delivery, ProblemDetails> {
        let mailer = self.delivery(ROOM)?;
        let denied = || {
            invalid(
                ROOM,
                "Select a pending invitation for a member with a verified email.",
            )
        };
        let principal: String = sqlx::query_scalar("SELECT i.invitee_principal_id FROM room_invitations i
            JOIN room_settings s ON s.room_id=i.room_id WHERE i.invitation_id=? AND i.invited_by_principal_id=?
            AND i.status='pending' AND unixepoch(i.expires_at)>unixepoch()
            AND s.profile='general' AND s.room_status='active'
            AND (s.expires_at IS NULL OR unixepoch(s.expires_at)>unixepoch())")
            .bind(invitation).bind(LOCAL_OWNER_PRINCIPAL_ID)
            .fetch_optional(self.preferences.pool()).await.map_err(unavailable)?.ok_or_else(denied)?;
        let mut directory = self.directory.lock().await;
        let row = sqlx::query("SELECT principal_id,username,address,revision FROM accounts JOIN account_email USING(principal_id)
            WHERE principal_id=? AND principal_id<>? AND enabled AND verified AND NOT must_change")
            .bind(principal).bind(LOCAL_OWNER_PRINCIPAL_ID)
            .fetch_optional(&mut directory.db).await.map_err(unavailable)?.ok_or_else(denied)?;
        let target = existing_target(row, Purpose::Room)?;
        let message = directory
            .mail
            .prepare(&mailer.origin, target, Instant::now())?;
        drop(directory);
        Ok(deliver(mailer, message).await)
    }
}

fn existing_target(
    row: sqlx::sqlite::SqliteRow,
    purpose: Purpose,
) -> Result<Target, ProblemDetails> {
    Ok(Target {
        principal: row.try_get("principal_id").map_err(unavailable)?,
        revision: row.try_get("revision").map_err(unavailable)?,
        username: row.try_get("username").map_err(unavailable)?,
        address: row.try_get("address").map_err(unavailable)?,
        session: None,
        purpose,
    })
}

async fn deliver(mailer: &Mailer, message: Option<Message>) -> Delivery {
    match message {
        Some(message) => mailer.send(message).await,
        None => Delivery::Limited,
    }
}
