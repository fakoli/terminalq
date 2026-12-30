//! Short-lived codes never go to disk. Replacement, expiry, a fifth wrong guess,
//! successful use or process restart ends a challenge.
use super::{Message, ProblemDetails, invalid, unavailable};
use crate::auth::{constant_time_eq, random_token};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Purpose {
    Setup,
    Recovery,
    Verify,
    Elevate,
    Room,
}

impl Purpose {
    fn lifetime(self) -> Duration {
        match self {
            Self::Setup | Self::Recovery => Duration::from_secs(3600),
            Self::Verify | Self::Elevate | Self::Room => Duration::from_secs(300),
        }
    }
}

pub(super) struct Target {
    pub(super) principal: String,
    pub(super) revision: i64,
    pub(super) username: String,
    pub(super) address: String,
    pub(super) purpose: Purpose,
    pub(super) session: Option<String>,
}

struct Challenge {
    digest: [u8; 32],
    created: Instant,
    remaining: u8,
    target: Target,
}

struct Attempt {
    at: Instant,
    principal: String,
    recipient: String,
    purpose: Purpose,
}

#[derive(Default)]
pub(in crate::accounts) struct Challenges {
    pending: HashMap<(String, Purpose), Challenge>,
    sent: VecDeque<Attempt>,
    // Confirming on another device must not shorten a session’s ten-minute window.
    elevated_by_session: HashMap<String, (String, Instant)>,
}

impl Challenges {
    fn allow(&mut self, target: &Target, now: Instant) -> bool {
        while self
            .sent
            .front()
            .is_some_and(|entry| now.duration_since(entry.at) >= Duration::from_secs(3600))
        {
            self.sent.pop_front();
        }
        let recipient = target.address.to_ascii_lowercase();
        let mut related = self
            .sent
            .iter()
            .filter(|entry| entry.principal == target.principal || entry.recipient == recipient);
        if self.sent.len() >= 100
            || related.clone().count() >= 8
            || related.any(|entry| {
                entry.purpose == target.purpose
                    && now.duration_since(entry.at) < Duration::from_secs(60)
            })
        {
            return false;
        }
        self.sent.push_back(Attempt {
            at: now,
            principal: target.principal.clone(),
            recipient,
            purpose: target.purpose,
        });
        true
    }

    pub(super) fn prepare(
        &mut self,
        origin: &str,
        target: Target,
        now: Instant,
    ) -> Result<Option<Message>, ProblemDetails> {
        self.pending
            .retain(|_, code| now.duration_since(code.created) < code.target.purpose.lifetime());
        if !self.allow(&target, now) {
            return Ok(None);
        }
        let to = [target.address.clone()];
        let username = &target.username;
        let (subject, action) = match target.purpose {
            Purpose::Setup => (
                "Set up your TerminalQ account",
                format!(
                    "Your workspace owner created an account for @{username}. Open {origin}, choose “Set up account” and enter your username and this code."
                ),
            ),
            Purpose::Recovery => (
                "Reset your TerminalQ password",
                format!(
                    "Enter this code to reset your password for @{username}. If you closed the form, open {origin}, choose “Forgot password?”, enter your username and choose “I have a code”."
                ),
            ),
            Purpose::Verify => (
                "Confirm your TerminalQ email",
                format!(
                    "Enter this code in My account at {origin} to verify your email for @{username}."
                ),
            ),
            Purpose::Elevate => (
                "Confirm your identity in TerminalQ",
                format!(
                    "Enter this code in My account at {origin} to make security changes for @{username}."
                ),
            ),
            Purpose::Room => {
                return Ok(Some(Message {
                    to,
                    subject: "You have a TerminalQ room invitation",
                    text: format!(
                        "Sign in at {origin} to review your invitation. You’ll see the room, your access and what history is shared before you decide whether to join."
                    ),
                }));
            }
        };
        let code = random_token(5).map_err(unavailable)?;
        let minutes = target.purpose.lifetime().as_secs() / 60;
        self.pending.insert(
            (target.principal.clone(), target.purpose),
            Challenge {
                digest: Sha256::digest(code.as_bytes()).into(),
                created: now,
                remaining: 5,
                target,
            },
        );
        let text = format!(
            "{action}\n\n{code}\n\nThis code expires in {minutes} minutes. Use only the newest code. Never share it. If you weren’t expecting this email, you can ignore it."
        );
        Ok(Some(Message { to, subject, text }))
    }

    pub(in crate::accounts) fn forget(&mut self, principal: &str) {
        self.pending.retain(|(id, _), _| id != principal);
        self.elevated_by_session
            .retain(|_, (id, _)| id != principal);
    }

    pub(super) fn elevate(&mut self, session: &crate::auth::Session) {
        self.elevated_by_session
            .retain(|_, (_, at)| at.elapsed() < Duration::from_secs(600));
        self.elevated_by_session.insert(
            session.session_id.clone(),
            (session.principal.principal_id.clone(), Instant::now()),
        );
    }

    pub(super) fn elevated(&self, session: &crate::auth::Session) -> bool {
        self.elevated_by_session
            .get(&session.session_id)
            .is_some_and(|(id, at)| {
                id == &session.principal.principal_id && at.elapsed() < Duration::from_secs(600)
            })
    }

    pub(super) fn take(
        &mut self,
        principal: &str,
        purpose: Purpose,
        session: Option<&str>,
        input: &str,
        path: &str,
    ) -> Result<Target, ProblemDetails> {
        let denied = || invalid(path, "Check the latest code or request a new one.");
        let key = (principal.to_owned(), purpose);
        let challenge = self.pending.get_mut(&key).ok_or_else(denied)?;
        let digest = Sha256::digest(input.to_ascii_lowercase().as_bytes()).into();
        if challenge.created.elapsed() >= purpose.lifetime()
            || challenge.target.session.as_deref() != session
            || !constant_time_eq(&challenge.digest, &digest)
        {
            challenge.remaining -= 1;
            if challenge.remaining == 0 || challenge.created.elapsed() >= purpose.lifetime() {
                self.pending.remove(&key);
            }
            return Err(denied());
        }
        self.pending
            .remove(&key)
            .map(|entry| entry.target)
            .ok_or_else(denied)
    }
}
