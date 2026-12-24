//! Server-side authorization for resources, snapshots, mutations and events.

use crate::identity::{Principal, PrincipalId};
use crate::room::{Resource, ResourceScope, Room};
use std::fmt;

/// Operations that require server-side authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessAction {
    Read,
    Mutate,
    Snapshot,
    EventHistory,
}

/// Result of an authorization decision; never carries resource data on refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorizationError {
    PrivateResourceDenied {
        principal: PrincipalId,
    },
    BotMutationDenied {
        principal: PrincipalId,
    },
    RoomScopeDenied {
        principal: PrincipalId,
        room_id: crate::room::RoomId,
    },
}

impl fmt::Display for AuthorizationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthorizationError::PrivateResourceDenied { principal } => {
                write!(
                    f,
                    "principal {principal} is not authorized for this private resource"
                )
            }
            AuthorizationError::BotMutationDenied { principal } => {
                write!(
                    f,
                    "bot principal {principal} cannot mutate a private resource"
                )
            }
            AuthorizationError::RoomScopeDenied { principal, room_id } => {
                write!(
                    f,
                    "principal {principal} is not authorized for room {room_id}"
                )
            }
        }
    }
}

impl std::error::Error for AuthorizationError {}

/// Authorizes an action scoped to a room for an authenticated principal.
pub fn authorize_room(
    principal: &Principal,
    room: &Room,
    _action: AccessAction,
) -> Result<(), AuthorizationError> {
    if room.has_member(principal.id()) {
        Ok(())
    } else {
        Err(AuthorizationError::RoomScopeDenied {
            principal: principal.id().clone(),
            room_id: room.id().clone(),
        })
    }
}
/// Authorizes a resource in the context of an explicit room (room-scoped
/// resources) or private owner scope. Unauthorized calls return an error and
/// never produce data.
pub fn authorize_resource_in_room(
    principal: &Principal,
    resource: &Resource,
    room: Option<&Room>,
    action: AccessAction,
) -> Result<(), AuthorizationError> {
    match &resource.scope {
        ResourceScope::Private { owner } => {
            if owner != principal.id() {
                return Err(AuthorizationError::PrivateResourceDenied {
                    principal: principal.id().clone(),
                });
            }
            if principal.is_bot() && action == AccessAction::Mutate {
                return Err(AuthorizationError::BotMutationDenied {
                    principal: principal.id().clone(),
                });
            }
            Ok(())
        }
        ResourceScope::Room { room_id } => {
            let Some(room) = room else {
                return Err(AuthorizationError::RoomScopeDenied {
                    principal: principal.id().clone(),
                    room_id: room_id.clone(),
                });
            };
            if room.id() != room_id || !room.has_member(principal.id()) {
                return Err(AuthorizationError::RoomScopeDenied {
                    principal: principal.id().clone(),
                    room_id: room_id.clone(),
                });
            }
            Ok(())
        }
    }
}

/// A snapshot handle produced only after authorization succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedSnapshot {
    principal: PrincipalId,
    resource: Resource,
}

impl AuthorizedSnapshot {
    /// Returns the authorized principal identifier.
    pub fn principal(&self) -> &PrincipalId {
        &self.principal
    }

    /// Returns the authorized resource.
    pub fn resource(&self) -> &Resource {
        &self.resource
    }
}

/// Returns an authorized snapshot handle or an error with no data.
pub fn read_snapshot(
    principal: &Principal,
    resource: &Resource,
    room: Option<&Room>,
) -> Result<AuthorizedSnapshot, AuthorizationError> {
    authorize_resource_in_room(principal, resource, room, AccessAction::Snapshot)?;
    Ok(AuthorizedSnapshot {
        principal: principal.id().clone(),
        resource: resource.clone(),
    })
}
