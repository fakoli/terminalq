//! Durable mutation identifiers and monotonic revisions.

use std::fmt;

/// Principal-scoped key used to replay an equivalent creation result.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IdempotencyKey(String);

/// Error returned when an idempotency key does not match the REST contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidIdempotencyKey;

impl fmt::Display for InvalidIdempotencyKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "idempotency keys must be 8-128 ASCII characters and use alphanumeric, . _ : -",
        )
    }
}

impl std::error::Error for InvalidIdempotencyKey {}

impl IdempotencyKey {
    /// Parses the contract form `^[A-Za-z0-9][A-Za-z0-9_.:-]{7,127}$`.
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidIdempotencyKey> {
        let value = value.as_ref();
        if !(8..=128).contains(&value.len()) {
            return Err(InvalidIdempotencyKey);
        }
        let mut characters = value.chars();
        let first = characters.next().ok_or(InvalidIdempotencyKey)?;
        if !first.is_ascii_alphanumeric()
            || !characters.all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | ':' | '-')
            })
        {
            return Err(InvalidIdempotencyKey);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for IdempotencyKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Stable identity of a committed durable event.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventId(String);

/// Error returned when an event identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidEventId;

impl fmt::Display for InvalidEventId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("event identifiers must match evt_[a-z0-9][a-z0-9_.-]*")
    }
}

impl std::error::Error for InvalidEventId {}

impl EventId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidEventId> {
        let value = value.as_ref();
        let suffix = value.strip_prefix("evt_").ok_or(InvalidEventId)?;
        let mut characters = suffix.chars();
        let first = characters.next().ok_or(InvalidEventId)?;
        if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
            return Err(InvalidEventId);
        }
        if !characters.all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '.' | '_' | '-')
        }) {
            return Err(InvalidEventId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EventId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Non-negative SQLite-compatible resource or room revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision(u64);

/// Error returned when a revision is negative or exceeds SQLite's integer range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidRevision;

impl fmt::Display for InvalidRevision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("revisions must fit a non-negative SQLite integer")
    }
}

impl std::error::Error for InvalidRevision {}

impl Revision {
    pub const fn zero() -> Self {
        Self(0)
    }

    pub fn new(value: u64) -> Result<Self, InvalidRevision> {
        if value > i64::MAX as u64 {
            return Err(InvalidRevision);
        }
        Ok(Self(value))
    }

    pub fn from_i64(value: i64) -> Result<Self, InvalidRevision> {
        let value = u64::try_from(value).map_err(|_| InvalidRevision)?;
        Self::new(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn as_i64(self) -> i64 {
        self.0 as i64
    }

    pub fn checked_next(self) -> Result<Self, InvalidRevision> {
        self.0
            .checked_add(1)
            .ok_or(InvalidRevision)
            .and_then(Self::new)
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
