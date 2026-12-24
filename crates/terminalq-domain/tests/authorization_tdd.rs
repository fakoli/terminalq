use terminalq_domain::authorization::{
    AccessAction, AuthorizationError, authorize_resource_in_room, authorize_room, read_snapshot,
};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::room::{Resource, ResourceId, ResourceScope, Room, RoomError, RoomId};

fn principal(id: &str, kind: PrincipalKind, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).expect("valid id"), kind, name).expect("valid principal")
}

fn room(owner: &str, members: &[&str]) -> Room {
    let owner = principal(owner, PrincipalKind::Human, owner);
    Room::new(
        RoomId::parse("room_night_wire").expect("room id"),
        &owner,
        members
            .iter()
            .map(|member| PrincipalId::parse(member).expect("member id"))
            .collect(),
    )
    .expect("human owner room")
}

fn private_resource(owner: &str) -> Resource {
    Resource::new(
        ResourceId::parse("res_briefing_01").expect("resource id"),
        ResourceScope::Private {
            owner: PrincipalId::parse(owner).expect("owner id"),
        },
    )
}

fn room_resource() -> Resource {
    Resource::new(
        ResourceId::parse("res_contribution_01").expect("resource id"),
        ResourceScope::Room {
            room_id: RoomId::parse("room_night_wire").expect("room id"),
        },
    )
}

#[test]
fn stable_identifiers_and_human_bot_kinds_are_distinguishable() {
    let owner = principal("prn_owner", PrincipalKind::Human, "Desk Owner");
    let bot = principal("prn_bot_wire", PrincipalKind::Bot, "Wire Bot");
    assert!(owner.is_human());
    assert!(!owner.is_bot());
    assert!(bot.is_bot());
    assert!(!bot.is_human());
    assert_eq!(owner.kind(), PrincipalKind::Human);
    assert_eq!(bot.kind(), PrincipalKind::Bot);
    let vertical_tab = Principal::new(
        PrincipalId::parse("prn_vtab").expect("valid id"),
        PrincipalKind::Human,
        "\u{000B}",
    );
    assert!(vertical_tab.is_err(), "vertical tab display name is blank");
    assert!(PrincipalId::parse("Bad Upper").is_err());
    assert!(PrincipalId::parse("").is_err());
    assert!(RoomId::parse("room_night_wire").is_ok());
    assert!(ResourceId::parse("res_01").is_ok());
    let owner = principal("prn_owner", PrincipalKind::Human, "Desk Owner");
    let bot_owner = principal("prn_bot_wire", PrincipalKind::Bot, "Wire Bot");
    assert!(
        Room::new(
            RoomId::parse("r1").unwrap(),
            &owner,
            vec![PrincipalId::parse("prn_bot").unwrap()]
        )
        .expect("human owner room")
        .has_member(&PrincipalId::parse("prn_owner").unwrap())
    );
    assert!(matches!(
        Room::new(RoomId::parse("r1").unwrap(), &bot_owner, vec![]),
        Err(RoomError::BotOwnerNotAllowed)
    ));
}

#[test]
fn foreign_principal_is_refused_private_read_mutation_snapshot_and_event_history() {
    let intruder = principal("prn_other", PrincipalKind::Human, "Other Reader");
    let resource = private_resource("prn_owner");
    for action in [
        AccessAction::Read,
        AccessAction::Mutate,
        AccessAction::Snapshot,
        AccessAction::EventHistory,
    ] {
        let result = authorize_resource_in_room(&intruder, &resource, None, action);
        assert!(result.is_err(), "foreign action {action:?} must be refused");
        assert!(matches!(
            result,
            Err(AuthorizationError::PrivateResourceDenied { .. })
        ));
    }
    let snapshot = read_snapshot(&intruder, &resource, None);
    assert!(
        snapshot.is_err(),
        "unauthorized snapshot must not return data"
    );
    assert!(matches!(
        snapshot,
        Err(AuthorizationError::PrivateResourceDenied { .. })
    ));
}

#[test]
fn owner_can_read_and_snapshot_private_resource_and_bot_mutation_is_limited() {
    let owner = principal("prn_owner", PrincipalKind::Human, "Desk Owner");
    let bot = principal("prn_bot_wire", PrincipalKind::Bot, "Wire Bot");
    let resource = private_resource("prn_owner");
    for action in [
        AccessAction::Read,
        AccessAction::Mutate,
        AccessAction::Snapshot,
        AccessAction::EventHistory,
    ] {
        assert!(authorize_resource_in_room(&owner, &resource, None, action).is_ok());
    }
    let snapshot = read_snapshot(&owner, &resource, None).expect("owner snapshot");
    assert_eq!(snapshot.principal().as_str(), "prn_owner");
    assert_eq!(snapshot.resource().id().as_str(), "res_briefing_01");
    assert!(matches!(
        authorize_resource_in_room(&bot, &resource, None, AccessAction::Mutate),
        Err(AuthorizationError::PrivateResourceDenied { .. })
    ));
    let bot_owned = private_resource("prn_bot_wire");
    assert!(matches!(
        authorize_resource_in_room(&bot, &bot_owned, None, AccessAction::Mutate),
        Err(AuthorizationError::BotMutationDenied { .. })
    ));
    assert!(authorize_resource_in_room(&bot, &bot_owned, None, AccessAction::Read).is_ok());
}

#[test]
fn room_membership_authorizes_room_scope_and_refuses_non_members() {
    let owner = principal("prn_owner", PrincipalKind::Human, "Desk Owner");
    let bot = principal("prn_bot_wire", PrincipalKind::Bot, "Wire Bot");
    let outsider = principal("prn_outsider", PrincipalKind::Human, "Outsider");
    let night_wire = room("prn_owner", &["prn_bot_wire"]);
    let resource = room_resource();
    for action in [
        AccessAction::Read,
        AccessAction::Mutate,
        AccessAction::Snapshot,
        AccessAction::EventHistory,
    ] {
        assert!(authorize_resource_in_room(&owner, &resource, Some(&night_wire), action).is_ok());
        assert!(authorize_resource_in_room(&bot, &resource, Some(&night_wire), action).is_ok());
        assert!(authorize_room(&bot, &night_wire, action).is_ok());
        assert!(matches!(
            authorize_resource_in_room(&outsider, &resource, Some(&night_wire), action),
            Err(AuthorizationError::RoomScopeDenied { .. })
        ));
        assert!(matches!(
            authorize_room(&outsider, &night_wire, action),
            Err(AuthorizationError::RoomScopeDenied { .. })
        ));
    }
    assert!(read_snapshot(&outsider, &resource, Some(&night_wire)).is_err());
    let denied = read_snapshot(&outsider, &resource, Some(&night_wire))
        .expect_err("outsider snapshot denied");
    assert!(!denied.to_string().contains("room_night_wire"));
    assert_eq!(
        denied,
        AuthorizationError::RoomScopeDenied {
            principal: outsider.id().clone(),
        }
    );
    let bot_snapshot = read_snapshot(&bot, &resource, Some(&night_wire)).expect("member snapshot");
    assert_eq!(bot_snapshot.principal().as_str(), "prn_bot_wire");
    assert!(matches!(
        authorize_resource_in_room(&bot, &resource, None, AccessAction::Read),
        Err(AuthorizationError::RoomScopeDenied { .. })
    ));
}
