//! Intake is opt-in. Only an owner decision can turn a request into a member.
use super::{
    Accounts, Directory, invalid,
    mail::{Delivery, valid_email},
    new_hash, random_token, valid_display_name, valid_fields,
};
use crate::{
    auth::{AuthState, Session},
    errors::ProblemDetails,
    health::current_utc_timestamp,
    policy_guard::AllowedOrigin,
};
use serde::{Deserialize, Serialize};
use sqlx::Connection;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

pub(crate) const INTAKE: &str = "/api/v1/access-requests";
pub(crate) const LIST: &str = "/api/v1/accounts/requests";
pub(crate) const APPROVE: &str = "/api/v1/accounts/requests/approve";
pub(crate) const DECLINE: &str = "/api/v1/accounts/requests/decline";
const CONFIG_ERROR: &str =
    "Access requests need email and a comma-separated list of exact HTTPS website origins.";

pub(crate) struct RequestSite {
    pub(crate) authority: String,
    pub(crate) origins: Vec<String>,
    attempts: Mutex<VecDeque<Instant>>,
}

impl RequestSite {
    pub(super) fn from_env(
        site: Option<&AllowedOrigin>,
        mail: bool,
    ) -> Result<Option<Self>, &'static str> {
        let Some(input) = std::env::var_os("TERMINALQ_ACCESS_REQUEST_ORIGINS") else {
            return Ok(None);
        };
        let site = site.filter(|_| mail).ok_or(CONFIG_ERROR)?;
        let value = input.to_str().ok_or(CONFIG_ERROR)?;
        Self::parse(site, value).map(Some)
    }

    fn parse(site: &AllowedOrigin, value: &str) -> Result<Self, &'static str> {
        let mut origins = Vec::new();
        for entry in value.split(',') {
            let parsed = AllowedOrigin::parse(entry).map_err(|_| CONFIG_ERROR)?;
            if parsed.origin() != entry
                || &parsed == site
                || origins.len() == 4
                || origins.contains(&entry.to_string())
            {
                return Err(CONFIG_ERROR);
            }
            origins.push(entry.to_owned());
        }
        Ok(Self::new(site.authority().to_owned(), origins))
    }

    pub(super) fn new(authority: String, origins: Vec<String>) -> Self {
        Self {
            authority,
            origins,
            attempts: Mutex::default(),
        }
    }

    // Do not retain visitor IPs or share a budget with account login or email.
    fn allow(&self, now: Instant) -> bool {
        let Ok(mut attempts) = self.attempts.lock() else {
            return false;
        };
        while attempts
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= Duration::from_secs(60))
        {
            attempts.pop_front();
        }
        if attempts.len() >= 12 {
            return false;
        }
        attempts.push_back(now);
        true
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inquiry {
    display_name: String,
    email: String,
    reason: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub(crate) struct Pending {
    pub(crate) request_id: String,
    display_name: String,
    email: String,
    reason: String,
    created_at: String,
}

// Match the form's String.trim(): U+FEFF is a boundary space, U+0085
// is a control. Preserve interior characters and line breaks verbatim.
fn trim_request_text(value: &str) -> &str {
    value.trim_matches(|c: char| c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace()))
}

fn invalid_id(id: &str) -> bool {
    !id.strip_prefix("req_").is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}

fn unavailable(path: &str) -> ProblemDetails {
    ProblemDetails::unavailable(path)
}

fn stale(path: &str) -> ProblemDetails {
    invalid(
        path,
        "This request is no longer pending. Return to People to review other requests.",
    )
}

impl Directory {
    async fn prune_requests(&mut self, path: &str) -> Result<(), ProblemDetails> {
        sqlx::query("DELETE FROM access_requests WHERE unixepoch(created_at) <= unixepoch('now', '-30 days')
            OR email IN (SELECT address FROM account_email)")
            .execute(&mut self.db).await.map_err(|_| unavailable(path))?;
        Ok(())
    }
}

impl Accounts {
    pub(crate) async fn request_access(&self, input: Inquiry) -> Result<(), ProblemDetails> {
        let site = self
            .request_site
            .as_ref()
            .ok_or_else(|| unavailable(INTAKE))?;
        if !self.email_enabled() || !site.allow(Instant::now()) {
            return Err(unavailable(INTAKE));
        }
        let invalid_request = || {
            invalid(
                INTAKE,
                "Check your name, email address and reason for requesting access.",
            )
        };
        // OpenAPI maxLength counts the original JSON string in Unicode code points.
        if input.display_name.chars().count() > 80
            || input.email.chars().count() > 254
            || input.reason.chars().count() > 360
        {
            return Err(invalid_request());
        }
        let name = trim_request_text(&input.display_name);
        let reason = trim_request_text(&input.reason);
        let email = input.email.trim();
        if !valid_email(email)
            || !valid_display_name(name)
            || reason.is_empty()
            || reason.chars().any(|c| c.is_control() && c != '\n')
            || name
                .chars()
                .chain(reason.chars())
                .any(|c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        {
            return Err(invalid_request());
        }
        let mut directory = self.directory.lock().await;
        directory.prune_requests(INTAKE).await?;
        let full: bool = sqlx::query_scalar("SELECT count(*) >= 100 FROM access_requests")
            .fetch_one(&mut directory.db)
            .await
            .map_err(|_| unavailable(INTAKE))?;
        if full {
            return Err(unavailable(INTAKE));
        }
        let id = format!("req_{}", random_token(16).map_err(|_| unavailable(INTAKE))?);
        // Repeats never change the name, address, reason or expiry under review.
        sqlx::query("INSERT INTO access_requests (request_id,display_name,email,reason,created_at)
            SELECT ?,?,?,?,? WHERE NOT EXISTS (SELECT 1 FROM account_email WHERE address=? COLLATE NOCASE)
            ON CONFLICT(email) DO NOTHING")
            .bind(id).bind(name).bind(email).bind(reason).bind(current_utc_timestamp()).bind(email)
            .execute(&mut directory.db).await.map_err(|_| unavailable(INTAKE))?;
        Ok(())
    }

    pub(crate) async fn pending_requests(&self) -> Result<Vec<Pending>, ProblemDetails> {
        let mut directory = self.directory.lock().await;
        directory.prune_requests(LIST).await?;
        let mut requests = sqlx::query_as::<_, Pending>(
            "SELECT request_id,display_name,email,reason,created_at
            FROM access_requests ORDER BY created_at,request_id LIMIT 100",
        )
        .fetch_all(&mut directory.db)
        .await
        .map_err(|_| unavailable(LIST))?;
        // A legacy boundary mark must not hide the rest of the queue. Keep
        // the stored submission intact, even when only spaces would remain.
        for request in &mut requests {
            request.display_name = trim_request_text(&request.display_name).to_owned();
            request.reason = trim_request_text(&request.reason).to_owned();
        }
        Ok(requests)
    }

    pub(crate) async fn decline_request(&self, id: &str) -> Result<(), ProblemDetails> {
        if invalid_id(id) {
            return Err(stale(DECLINE));
        }
        let result = sqlx::query("DELETE FROM access_requests WHERE request_id=?")
            .bind(id)
            .execute(&mut self.directory.lock().await.db)
            .await
            .map_err(|_| unavailable(DECLINE))?;
        if result.rows_affected() != 1 {
            return Err(stale(DECLINE));
        }
        Ok(())
    }

    pub(crate) async fn approve_request(
        &self,
        auth: &AuthState,
        session: &Session,
        id: &str,
        username: &str,
        name: &str,
    ) -> Result<Delivery, ProblemDetails> {
        if self.request_site.is_none() || !self.email_enabled() {
            return Err(unavailable(APPROVE));
        }
        if invalid_id(id) {
            return Err(stale(APPROVE));
        }
        if name.chars().count() > 80 {
            return Err(invalid(APPROVE, "Enter a name of up to 80 characters."));
        }
        let name = trim_request_text(name);
        let username = valid_fields(username, name).map_err(|message| invalid(APPROVE, message))?;
        let mut directory = self.directory.lock().await;
        let mut tx = directory
            .db
            .begin()
            .await
            .map_err(|_| unavailable(APPROVE))?;
        // Bind approval to the reviewed ID and saved address. A stale decision,
        // concurrent decline or duplicate username cannot consume another request.
        let email: String = sqlx::query_scalar(
            "DELETE FROM access_requests WHERE request_id=?
            AND unixepoch(created_at)>unixepoch('now','-30 days')
            AND email NOT IN (SELECT address FROM account_email) RETURNING email",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| unavailable(APPROVE))?
        .ok_or_else(|| stale(APPROVE))?;
        let hash = new_hash(random_token(32).map_err(|_| unavailable(APPROVE))?, APPROVE).await?;
        if !auth.session_active(session) {
            return Err(ProblemDetails::unauthorized(APPROVE));
        }
        let account = self
            .insert_member(&mut tx, &username, name, hash, Some(&email), APPROVE)
            .await?;
        tx.commit().await.map_err(|_| unavailable(APPROVE))?;
        drop(directory);
        // Once persisted, only the existing setup resend action may retry delivery.
        Ok(self
            .resend_setup(&account.principal_id)
            .await
            .unwrap_or(Delivery::Failed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_origins_and_bounded_traffic() {
        let workspace = AllowedOrigin::parse("https://app.example.test").unwrap();
        for value in [
            "",
            "*",
            "http://site.example.test",
            "https://app.example.test",
            "https://site.example.test/path",
            "https://site.example.test,",
            "https://site.example.test,https://site.example.test",
        ] {
            assert!(RequestSite::parse(&workspace, value).is_err());
        }
        let site = RequestSite::parse(
            &workspace,
            "https://site.example.test,https://www.example.test",
        )
        .unwrap();
        let now = Instant::now();
        for _ in 0..12 {
            assert!(site.allow(now));
        }
        assert!(!site.allow(now + Duration::from_secs(59)));
        assert!(site.allow(now + Duration::from_secs(60)));
    }
}
