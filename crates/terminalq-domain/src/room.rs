//! Rooms, stable resource identities and explicit ownership or room scope.

use crate::identity::PrincipalId;
use std::fmt;

/// Stable identifier of a room.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomId(String);

/// Stable identifier of any persistent resource (submission, artifact, event).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceId(String);

/// Error returned for malformed stable identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidIdentifier;

impl fmt::Display for InvalidIdentifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("identifiers must start lowercase and use ascii lowercase, digits, . _ -")
    }
}

impl std::error::Error for InvalidIdentifier {}

fn validate_identifier(value: &str) -> Result<(), InvalidIdentifier> {
    let mut chars = value.chars();
    let first = chars.next().ok_or(InvalidIdentifier)?;
    if !first.is_ascii_lowercase() {
        return Err(InvalidIdentifier);
    }
    if !value
        .chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(InvalidIdentifier);
    }
    Ok(())
}

impl RoomId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidIdentifier> {
        let value = value.as_ref();
        validate_identifier(value)?;
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl ResourceId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidIdentifier> {
        let value = value.as_ref();
        validate_identifier(value)?;
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ResourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Explicit scope of a persistent resource: private ownership or room scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceScope {
    Private { owner: PrincipalId },
    Room { room_id: RoomId },
}

/// A durable resource carrying a stable identity and explicit scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub id: ResourceId,
    pub scope: ResourceScope,
}

/// A room with an owning principal and explicit membership.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    pub id: RoomId,
    pub owner: PrincipalId,
    pub members: Vec<PrincipalId>,
}

impl Room {
    /// Creates a room; the owner is always an authorized member.
    pub fn new(id: RoomId, owner: PrincipalId, mut members: Vec<PrincipalId>) -> Self {
        if !members.contains(&owner) {
            members.push(owner.clone());
        }
        members.sort();
        members.dedup();
        Self { id, owner, members }
    }

    /// Reports whether a principal is allowed into this room.
    pub fn has_member(&self, principal: &PrincipalId) -> bool {
        self.members.contains(principal) || &self.owner == principal
    }
}
