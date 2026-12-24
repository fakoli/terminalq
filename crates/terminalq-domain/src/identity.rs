//! Stable principal identities with explicit human and bot kinds.
//!
//! Human and bot principals are distinguishable by construction; identifiers
//! are validated, deterministic strings suitable for durable storage.

use std::fmt;

/// Stable identifier of a principal (human user or specialist bot).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PrincipalId(String);

/// Error returned when a principal identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidPrincipalId;

impl fmt::Display for InvalidPrincipalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("principal identifiers must be lowercase alphanumeric with . _ - separators")
    }
}

impl std::error::Error for InvalidPrincipalId {}

impl PrincipalId {
    /// Parses a principal identifier such as `prn_human_owner` or `prn_bot_wire`.
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidPrincipalId> {
        let value = value.as_ref();
        let mut chars = value.chars();
        let first = chars.next().ok_or(InvalidPrincipalId)?;
        if !first.is_ascii_lowercase() {
            return Err(InvalidPrincipalId);
        }
        if !value.chars().all(|ch| {
            ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-')
        }) {
            return Err(InvalidPrincipalId);
        }
        Ok(Self(value.to_owned()))
    }

    /// Returns the identifier as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PrincipalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether a principal is a human owner/reader or a specialist bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrincipalKind {
    Human,
    Bot,
}

/// An identified workspace participant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    id: PrincipalId,
    kind: PrincipalKind,
    display_name: String,
}

impl Principal {
    /// Creates a principal with a non-empty display name.
    pub fn new(
        id: PrincipalId,
        kind: PrincipalKind,
        display_name: impl Into<String>,
    ) -> Result<Self, PrincipalError> {
        let display_name = display_name.into();
        if display_name
            .chars()
            .all(|ch| ch.is_ascii_whitespace() || ch == '\u{000B}')
        {
            return Err(PrincipalError::EmptyDisplayName);
        }
        Ok(Self {
            id,
            kind,
            display_name,
        })
    }

    /// Returns the stable principal identifier.
    pub fn id(&self) -> &PrincipalId {
        &self.id
    }

    /// Returns the immutable human or bot kind.
    pub fn kind(&self) -> PrincipalKind {
        self.kind
    }

    /// Returns the validated display name.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// True only for human principals.
    pub fn is_human(&self) -> bool {
        self.kind == PrincipalKind::Human
    }

    /// True only for bot principals.
    pub fn is_bot(&self) -> bool {
        self.kind == PrincipalKind::Bot
    }
}

/// Validation errors for principal construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrincipalError {
    EmptyDisplayName,
}

impl fmt::Display for PrincipalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrincipalError::EmptyDisplayName => {
                f.write_str("principal display name must not be blank")
            }
        }
    }
}

impl std::error::Error for PrincipalError {}
