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
    id: ResourceId,
    scope: ResourceScope,
}

impl Resource {
    /// Creates a resource with a stable identity and explicit scope.
    pub fn new(id: ResourceId, scope: ResourceScope) -> Self {
        Self { id, scope }
    }

    /// Returns the stable resource identifier.
    pub fn id(&self) -> &ResourceId {
        &self.id
    }

    /// Returns the immutable resource scope.
    pub fn scope(&self) -> &ResourceScope {
        &self.scope
    }
}

use crate::identity::{Principal, PrincipalKind};

/// Error returned when a room cannot be constructed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomError {
    BotOwnerNotAllowed,
}

impl fmt::Display for RoomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RoomError::BotOwnerNotAllowed => f.write_str("room owners must be human principals"),
        }
    }
}

impl std::error::Error for RoomError {}

/// A room with an owning principal and explicit membership.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    id: RoomId,
    owner: PrincipalId,
    members: Vec<PrincipalId>,
}

impl Room {
    /// Creates a room owned by a human principal; the owner is always an authorized member.
    pub fn new(
        id: RoomId,
        owner: &Principal,
        mut members: Vec<PrincipalId>,
    ) -> Result<Self, RoomError> {
        if owner.kind() != PrincipalKind::Human {
            return Err(RoomError::BotOwnerNotAllowed);
        }
        let owner_id = owner.id().clone();
        if !members.contains(&owner_id) {
            members.push(owner_id.clone());
        }
        members.sort();
        members.dedup();
        Ok(Self {
            id,
            owner: owner_id,
            members,
        })
    }

    /// Returns the stable room identifier.
    pub fn id(&self) -> &RoomId {
        &self.id
    }

    /// Returns the immutable human owner identifier.
    pub fn owner(&self) -> &PrincipalId {
        &self.owner
    }

    /// Returns the explicit member identifiers, including the owner.
    pub fn members(&self) -> &[PrincipalId] {
        &self.members
    }

    /// Reports whether a principal is allowed into this room.
    pub fn has_member(&self, principal: &PrincipalId) -> bool {
        self.members.contains(principal)
    }
}
