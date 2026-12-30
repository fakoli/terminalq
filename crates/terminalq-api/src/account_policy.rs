//! Native account validation and process-local password verification budget.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub(crate) fn normalize_username(input: &str) -> Option<String> {
    let name = input.trim();
    ((3..=32).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
    .then(|| name.to_ascii_lowercase())
}

pub(crate) fn valid_display_name(name: &str) -> bool {
    !name.is_empty()
        && name == name.trim()
        && name.chars().count() <= 80
        && !name.contains(char::is_control)
}

pub(crate) fn valid_password(password: &str) -> bool {
    (15..=128).contains(&password.chars().count())
        && !password.trim().is_empty()
        && !password.contains(char::is_control)
}

// A single capped queue covers the global and per-name windows, including unknown users.
#[derive(Default)]
pub(crate) struct LoginThrottle {
    attempts: VecDeque<(Instant, String)>,
}

impl LoginThrottle {
    pub(crate) fn allow(&mut self, username: &str, now: Instant) -> bool {
        let Some(name) = normalize_username(username) else {
            return false;
        };
        while self.attempts.front().is_some_and(|(time, _)| {
            now.saturating_duration_since(*time) >= Duration::from_secs(60)
        }) {
            self.attempts.pop_front();
        }
        if self.attempts.len() >= 120
            || self
                .attempts
                .iter()
                .filter(|(_, user)| user == &name)
                .count()
                >= 10
        {
            return false;
        }
        self.attempts.push_back((now, name));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_fields_respect_bytes_for_logins_and_scalars_for_names_and_passwords() {
        assert_eq!(normalize_username("  Ab-1_x  ").as_deref(), Some("ab-1_x"));
        assert!(normalize_username(&"A".repeat(32)).is_some());
        for input in ["ab", "_abc", "1ab", "a.b", "a三", &"a".repeat(33)] {
            assert!(normalize_username(input).is_none());
        }
        assert!(valid_display_name(&"三".repeat(80)));
        for input in ["", " a", "a ", "a\0b", &"三".repeat(81)] {
            assert!(!valid_display_name(input));
        }
        assert!(valid_password(&format!(" {} ", "三".repeat(13))));
        assert!(valid_password(&"三".repeat(128)));
        for input in [
            "三".repeat(14),
            "a".repeat(129),
            " ".repeat(20),
            "x\n".repeat(10),
        ] {
            assert!(!valid_password(&input));
        }
    }

    #[test]
    fn denials_never_extend_either_window_or_increase_memory_use() {
        let start = Instant::now();
        let mut budget = LoginThrottle::default();
        for user in 0..12 {
            let name = format!("person{user}");
            for _ in 0..10 {
                assert!(budget.allow(&name, start));
            }
            assert!(!budget.allow(&name.to_uppercase(), start));
        }
        for user in 12..200 {
            assert!(!budget.allow(&format!("person{user}"), start + Duration::from_secs(59)));
        }
        assert_eq!(budget.attempts.len(), 120);
        assert!(budget.allow("person0", start + Duration::from_secs(60)));
        assert_eq!(budget.attempts.len(), 1);
    }
}
