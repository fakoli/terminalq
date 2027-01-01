//! TDD verification suite for `terminalq-02-rooms:T203`.
//!
//! Covers room policy, execution limits, temporary retention, membership roles,
//! history boundaries, invitations, removal/archive effects, addressing preview,
//! one-level threading, and cycle-free handoff budgets.

use std::collections::BTreeSet;
use terminalq_domain::addressing::{
    AddressingError, AddressingMode, AddressingPreviewRequest, AddressingSelection, ContributionId,
    ParentContributionRef, RecipientReason, extract_body_mentions, resolve_addressing_preview,
    resolve_parent_preview, resolve_thread_link,
};
use terminalq_domain::bot_run::{BotRunId, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::membership::{
    BotCapabilityDisclosure, HistoryBoundary, HistoryBoundaryMode, InvitationId, MembershipError,
    RoomAction, RoomInvitation, RoomInvitationStatus, RoomMember, RoomMemberStatus,
    RoomMembershipRole,
};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{
    DEFAULT_MAX_ACTIVE_TURNS_PER_BOT, DEFAULT_MAX_BOT_REPLIES_PER_MESSAGE,
    DEFAULT_MAX_HANDOFF_HOPS, DEFAULT_MAX_RUNS_PER_TURN, DEFAULT_MAX_TOOL_CALLS_PER_TURN,
    DEFAULT_RUN_TIMEOUT_SECONDS, DEFAULT_TEMPORARY_TTL_HOURS, DEFAULT_TOKEN_BUDGET,
    MAX_TEMPORARY_PURGE_WITHIN_MINUTES, RoomExecutionLimits, RoomKind, RoomPolicy, RoomPolicyError,
    RoomReplyPolicy, RoomReplyPolicyMode, RoomStatus, TemporaryRoomRetention,
    TemporaryRoomTombstone,
};
use terminalq_domain::turn_rules::{
    DirectRunPlan, HandoffId, HandoffRequest, TurnBudgetTracker, TurnRuleError,
    check_bot_concurrency,
};

fn human(id: &str, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, name).unwrap()
}

fn bot(id: &str, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Bot, name).unwrap()
}

fn bot_disclosure() -> BotCapabilityDisclosure {
    BotCapabilityDisclosure::new(
        "TerminalQ Local Operator",
        "local://model-router",
        vec!["room.read".to_owned(), "market_data.read".to_owned()],
        vec!["room.read".to_owned(), "market_data.read".to_owned()],
        false,
        false,
    )
    .unwrap()
}

fn perms(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

// ---------------------------------------------------------------------------
// 1. Room policy, execution limits and temporary retention (AC1, D001, D002, D006, D007)
// ---------------------------------------------------------------------------

#[test]
fn default_room_policy_and_limits_match_d001_d002_d007() {
    let policy = RoomPolicy::new_persistent();
    assert_eq!(policy.room_kind(), RoomKind::Persistent);
    assert_eq!(policy.room_status(), RoomStatus::Active);
    assert_eq!(
        policy.reply_policy().mode(),
        RoomReplyPolicyMode::ExplicitOnly
    );
    assert_eq!(policy.reply_policy().coordinator_principal_id(), None);
    assert!(!policy.shared_human_rooms_enabled());
    assert!(policy.durable_memory_enabled());
    assert!(!policy.backup_excluded());

    let limits = policy.execution_limits();
    assert_eq!(
        limits.max_active_turns_per_bot(),
        DEFAULT_MAX_ACTIVE_TURNS_PER_BOT
    );
    assert_eq!(limits.max_active_turns_per_bot(), 1);
    assert_eq!(
        limits.max_bot_replies_per_message(),
        DEFAULT_MAX_BOT_REPLIES_PER_MESSAGE
    );
    assert_eq!(limits.max_bot_replies_per_message(), 3);
    assert_eq!(limits.max_handoff_hops(), DEFAULT_MAX_HANDOFF_HOPS);
    assert_eq!(limits.max_handoff_hops(), 2);
    assert_eq!(limits.max_runs_per_turn(), DEFAULT_MAX_RUNS_PER_TURN);
    assert_eq!(
        limits.max_tool_calls_per_turn(),
        DEFAULT_MAX_TOOL_CALLS_PER_TURN
    );
    assert_eq!(limits.token_budget(), DEFAULT_TOKEN_BUDGET);
    assert_eq!(limits.run_timeout_seconds(), DEFAULT_RUN_TIMEOUT_SECONDS);
    assert_eq!(limits.run_timeout_seconds(), 60);
}

#[test]
fn reply_policy_coordinator_opt_in_requires_bot_and_rejects_inconsistent_modes() {
    let owner = human("prn_human_owner", "Owner");
    let coord = bot("prn_bot_quill", "QUILL");

    assert_eq!(
        RoomReplyPolicy::new(RoomReplyPolicyMode::CoordinatorOptIn, None, true, true),
        Err(RoomPolicyError::CoordinatorRequiredForOptIn)
    );
    assert_eq!(
        RoomReplyPolicy::new(
            RoomReplyPolicyMode::ExplicitOnly,
            Some(coord.id().clone()),
            true,
            true
        ),
        Err(RoomPolicyError::CoordinatorForbiddenInExplicitOnly)
    );
    assert_eq!(
        RoomReplyPolicy::coordinator_opt_in(&owner, true, true),
        Err(RoomPolicyError::CoordinatorMustBeBot {
            principal_id: owner.id().clone()
        })
    );

    let opt_in = RoomReplyPolicy::coordinator_opt_in(&coord, true, true).unwrap();
    assert_eq!(opt_in.mode(), RoomReplyPolicyMode::CoordinatorOptIn);
    assert_eq!(opt_in.coordinator_principal_id(), Some(coord.id()));
}

#[test]
fn execution_limits_allow_lowering_only_and_reject_exceeding_d007_defaults() {
    let lowered = RoomExecutionLimits::new(1, 2, 1, 6, 16, 50_000, 30).unwrap();
    assert_eq!(lowered.max_bot_replies_per_message(), 2);
    assert_eq!(lowered.max_handoff_hops(), 1);
    assert_eq!(lowered.run_timeout_seconds(), 30);

    // Raising any field above D007 defaults fails closed.
    assert!(matches!(
        RoomExecutionLimits::new(2, 3, 2, 12, 64, 200_000, 60),
        Err(RoomPolicyError::ExecutionLimitOutOfBounds {
            field: "max_active_turns_per_bot",
            ..
        })
    ));
    assert!(matches!(
        RoomExecutionLimits::new(1, 4, 2, 12, 64, 200_000, 60),
        Err(RoomPolicyError::ExecutionLimitOutOfBounds {
            field: "max_bot_replies_per_message",
            ..
        })
    ));
    assert!(matches!(
        RoomExecutionLimits::new(1, 3, 3, 12, 64, 200_000, 60),
        Err(RoomPolicyError::ExecutionLimitOutOfBounds {
            field: "max_handoff_hops",
            ..
        })
    ));
    assert!(matches!(
        RoomExecutionLimits::new(1, 3, 2, 12, 64, 200_000, 61),
        Err(RoomPolicyError::ExecutionLimitOutOfBounds {
            field: "run_timeout_seconds",
            ..
        })
    ));

    // Monotonic tighten permits lowering further and rejects raising.
    let tighter = RoomExecutionLimits::new(1, 1, 0, 4, 8, 10_000, 15).unwrap();
    assert_eq!(lowered.tighten(tighter), Ok(tighter));
    assert!(matches!(
        tighter.tighten(lowered),
        Err(RoomPolicyError::ExecutionLimitCannotBeRaised { .. })
    ));
}

#[test]
fn temporary_room_enforces_24h_renewable_ttl_durable_memory_off_and_tombstone() {
    let now = 1_700_000_000;
    let temp = RoomPolicy::new_temporary_default(now).unwrap();
    assert_eq!(temp.room_kind(), RoomKind::Temporary);
    assert_eq!(temp.room_status(), RoomStatus::Active);
    assert!(!temp.durable_memory_enabled());
    assert!(temp.backup_excluded());
    assert_eq!(
        temp.expires_at_epoch_secs(),
        Some(now + u64::from(DEFAULT_TEMPORARY_TTL_HOURS) * 3_600)
    );
    let retention = temp.temporary_retention().unwrap();
    assert_eq!(retention.ttl_hours(), 24);
    assert_eq!(
        retention.purge_within_minutes(),
        MAX_TEMPORARY_PURGE_WITHIN_MINUTES
    );
    assert!(retention.tombstone_retained());

    // Tombstone cannot be disabled.
    assert_eq!(
        TemporaryRoomRetention::new(24, 60, false, true, false, "notice"),
        Err(RoomPolicyError::TombstoneMustBeRetained)
    );

    // Renewal before expiry extends the existing deadline (never shortens) and advances policy_revision.
    let original_deadline = temp.expires_at_epoch_secs().unwrap();
    let renewed = temp.renew(now + 3_600, 1).unwrap();
    assert_eq!(renewed.policy_revision(), Revision::new(1).unwrap());
    assert_eq!(
        renewed.expires_at_epoch_secs(),
        Some(original_deadline + 3_600)
    );

    // Effective status fails closed to Expired at the deadline.
    let deadline = renewed.expires_at_epoch_secs().unwrap();
    assert_eq!(
        renewed.effective_status_at(deadline - 1),
        RoomStatus::Active
    );
    assert_eq!(renewed.effective_status_at(deadline), RoomStatus::Expired);
    assert!(matches!(
        renewed.renew(deadline, 24),
        Err(RoomPolicyError::TemporaryRoomAlreadyExpired { .. })
    ));

    // Promotion before expiry transitions to persistent room.
    let promoted = temp.promote_to_persistent(now + 600, true).unwrap();
    assert_eq!(promoted.room_kind(), RoomKind::Persistent);
    assert_eq!(promoted.expires_at_epoch_secs(), None);
    assert!(promoted.temporary_retention().is_none());
    assert!(!promoted.backup_excluded());
    assert!(promoted.durable_memory_enabled());

    // Expiry emits minimal non-content tombstone, rejects re-expiry, and validates <=60m purge SLA.
    let room_id = RoomId::parse("rm_temp_research").unwrap();
    let (expired, tombstone) = temp
        .expire(room_id.clone(), deadline, "temporary_ttl_elapsed")
        .unwrap();
    assert_eq!(expired.room_status(), RoomStatus::Expired);
    assert!(!expired.room_status().allows_reads());
    assert!(!expired.room_status().allows_writes());
    assert_eq!(tombstone.room_id(), &room_id);
    assert!(!tombstone.is_within_purge_sla(60));
    assert_eq!(
        expired.expire(room_id.clone(), deadline + 60, "double_expire"),
        Err(RoomPolicyError::RoomNotActive {
            status: RoomStatus::Expired
        })
    );
    assert_eq!(
        expired.bump_roster_revision(deadline),
        Err(RoomPolicyError::RoomNotActive {
            status: RoomStatus::Expired
        })
    );
    let archived = temp.archive(now + 100).unwrap();
    assert_eq!(
        archived.bump_roster_revision(now + 200),
        Err(RoomPolicyError::RoomNotActive {
            status: RoomStatus::Archived
        })
    );

    // Timestamps beyond SQLite i64::MAX fail closed.
    assert_eq!(
        RoomPolicy::new_temporary_default(i64::MAX as u64),
        Err(RoomPolicyError::TimestampOverflow)
    );
    assert_eq!(
        TemporaryRoomTombstone::new(room_id.clone(), (i64::MAX as u64) + 1, None, "overflow"),
        Err(RoomPolicyError::TimestampOverflow)
    );

    let purged_on_time =
        TemporaryRoomTombstone::new(room_id.clone(), deadline, Some(deadline + 1_800), "ttl")
            .unwrap();
    assert!(purged_on_time.is_within_purge_sla(60));

    let purged_late =
        TemporaryRoomTombstone::new(room_id, deadline, Some(deadline + 3_601), "ttl").unwrap();
    assert!(!purged_late.is_within_purge_sla(60));
}

// ---------------------------------------------------------------------------
// 2. Membership roles, history boundaries, invitations & removal (AC2, R003-R006, D005)
// ---------------------------------------------------------------------------

#[test]
fn membership_roles_and_history_boundaries_enforce_r003_r005_r006_d005() {
    let owner_p = human("prn_human_owner", "Owner");
    let member_p = human("prn_human_member", "Analyst");
    let viewer_p = human("prn_human_viewer", "Reviewer");
    let bot_member_p = bot("prn_bot_quill", "QUILL");
    let bot_viewer_p = bot("prn_bot_vigil", "VIGIL");

    // Bots can NEVER be owners.
    assert_eq!(
        RoomMember::new(
            &bot_member_p,
            "quill",
            RoomMembershipRole::Owner,
            RoomMemberStatus::Active,
            HistoryBoundary::future_only(10).unwrap(),
            Some(bot_disclosure()),
        ),
        Err(MembershipError::BotCannotBeOwner {
            principal_id: bot_member_p.id().clone(),
        })
    );

    // Bots MUST have disclosure; disclosure MUST NOT grant personal resource or private publish rights.
    assert_eq!(
        BotCapabilityDisclosure::new("Op", "local", vec![], vec![], true, false),
        Err(MembershipError::JoiningCannotGrantPersonalResourceAccess)
    );
    assert_eq!(
        BotCapabilityDisclosure::new("Op", "local", vec![], vec![], false, true),
        Err(MembershipError::JoiningCannotGrantPrivatePublishPermission)
    );
    assert_eq!(
        RoomMember::new(
            &bot_member_p,
            "quill",
            RoomMembershipRole::Member,
            RoomMemberStatus::Active,
            HistoryBoundary::future_only(10).unwrap(),
            None,
        ),
        Err(MembershipError::BotDisclosureRequired {
            principal_id: bot_member_p.id().clone(),
        })
    );
    assert_eq!(
        RoomMember::new(
            &owner_p,
            "owner",
            RoomMembershipRole::Owner,
            RoomMemberStatus::Active,
            HistoryBoundary::explicit_range(0, None, "Room creator").unwrap(),
            Some(bot_disclosure()),
        ),
        Err(MembershipError::HumanCannotCarryBotDisclosure {
            principal_id: owner_p.id().clone(),
        })
    );

    // Handles ending in '.' or '-' fail closed so @mentions in body text always match.
    for bad_handle in ["ops.", "bot-"] {
        assert_eq!(
            RoomMember::new(
                &bot_member_p,
                bad_handle,
                RoomMembershipRole::Member,
                RoomMemberStatus::Active,
                HistoryBoundary::future_only(10).unwrap(),
                Some(bot_disclosure()),
            ),
            Err(MembershipError::InvalidHandle)
        );
    }

    let owner = RoomMember::new(
        &owner_p,
        "owner",
        RoomMembershipRole::Owner,
        RoomMemberStatus::Active,
        HistoryBoundary::explicit_range(0, None, "Owner full history").unwrap(),
        None,
    )
    .unwrap();
    let human_member = RoomMember::new(
        &member_p,
        "analyst",
        RoomMembershipRole::Member,
        RoomMemberStatus::Active,
        HistoryBoundary::future_only(10).unwrap(),
        None,
    )
    .unwrap();
    let human_viewer = RoomMember::new(
        &viewer_p,
        "reviewer",
        RoomMembershipRole::Viewer,
        RoomMemberStatus::Active,
        HistoryBoundary::future_only(10).unwrap(),
        None,
    )
    .unwrap();
    let bot_member = RoomMember::new(
        &bot_member_p,
        "quill",
        RoomMembershipRole::Member,
        RoomMemberStatus::Active,
        HistoryBoundary::future_only(10).unwrap(),
        Some(bot_disclosure()),
    )
    .unwrap();
    let bot_viewer = RoomMember::new(
        &bot_viewer_p,
        "vigil",
        RoomMembershipRole::Viewer,
        RoomMemberStatus::Active,
        HistoryBoundary::future_only(10).unwrap(),
        Some(bot_disclosure()),
    )
    .unwrap();

    // Only human owners manage membership/policy/retention/room pins.
    for action in [
        RoomAction::ManageMembership,
        RoomAction::ManagePolicy,
        RoomAction::ManageRetention,
        RoomAction::CurateRoomPins,
    ] {
        assert!(owner.authorize(action, RoomStatus::Active).is_ok());
        assert!(human_member.authorize(action, RoomStatus::Active).is_err());
        assert!(human_viewer.authorize(action, RoomStatus::Active).is_err());
        assert!(bot_member.authorize(action, RoomStatus::Active).is_err());
        assert!(bot_viewer.authorize(action, RoomStatus::Active).is_err());
    }

    // Only human owners and human members initiate turns; bots and viewers cannot.
    assert!(
        owner
            .authorize(RoomAction::InitiateTurn, RoomStatus::Active)
            .is_ok()
    );
    assert!(
        human_member
            .authorize(RoomAction::InitiateTurn, RoomStatus::Active)
            .is_ok()
    );
    assert!(
        human_viewer
            .authorize(RoomAction::InitiateTurn, RoomStatus::Active)
            .is_err()
    );
    assert_eq!(
        bot_member.authorize(RoomAction::InitiateTurn, RoomStatus::Active),
        Err(MembershipError::HumanInitiatorRequired {
            principal_id: bot_member_p.id().clone()
        })
    );
    assert!(
        bot_viewer
            .authorize(RoomAction::InitiateTurn, RoomStatus::Active)
            .is_err()
    );

    // Posting: owners and members (human or bot) can post; viewers are read-only.
    assert!(
        owner
            .authorize(RoomAction::PostMessage, RoomStatus::Active)
            .is_ok()
    );
    assert!(
        human_member
            .authorize(RoomAction::PostMessage, RoomStatus::Active)
            .is_ok()
    );
    assert!(
        bot_member
            .authorize(RoomAction::PostMessage, RoomStatus::Active)
            .is_ok()
    );
    assert!(
        human_viewer
            .authorize(RoomAction::PostMessage, RoomStatus::Active)
            .is_err()
    );
    assert!(
        bot_viewer
            .authorize(RoomAction::PostMessage, RoomStatus::Active)
            .is_err()
    );

    // Default joining visibility starts at future sequence numbers only (D005).
    assert_eq!(
        human_viewer.history_boundary().mode(),
        HistoryBoundaryMode::FutureOnly
    );
    assert_eq!(human_viewer.history_boundary().visible_from_seq(), 11);
    assert_eq!(human_viewer.can_view_seq(10, RoomStatus::Active), Ok(false));
    assert_eq!(human_viewer.can_view_seq(11, RoomStatus::Active), Ok(true));
    assert_eq!(
        human_viewer
            .history_boundary()
            .filter_visible_seqs(&[1, 10, 11, 15]),
        vec![11, 15]
    );

    // Archived rooms allow authorized reads only; expired rooms deny reads and writes (R006).
    assert_eq!(
        human_viewer.can_view_seq(11, RoomStatus::Archived),
        Ok(true)
    );
    assert_eq!(
        owner.authorize(RoomAction::PostMessage, RoomStatus::Archived),
        Err(MembershipError::RoomReadOnly)
    );
    assert_eq!(
        human_viewer.can_view_seq(11, RoomStatus::Expired),
        Err(MembershipError::RoomExpired)
    );

    // Removal blocks subsequent reads/writes, retains authorship, and signals stream/work cancellation (R006).
    let authorship = bot_member.authorship();
    let (removed, effects) = bot_member.remove();
    assert_eq!(removed.status(), RoomMemberStatus::Removed);
    assert_eq!(removed.authorship(), authorship);
    assert!(effects.close_streams);
    assert!(effects.block_subsequent_reads);
    assert!(effects.cancel_work_by_participant);
    assert!(effects.cancel_work_for_participant);
    assert!(effects.authorship_retained);
    assert!(matches!(
        removed.can_view_seq(11, RoomStatus::Active),
        Err(MembershipError::MemberNotActive {
            status: RoomMemberStatus::Removed,
            ..
        })
    ));
}

#[test]
fn invitations_enforce_identity_binding_expiry_confirmation_and_d001_flag() {
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let owner_p = human("prn_human_owner", "Owner");
    let reviewer_p = human("prn_human_reviewer", "Reviewer");
    let wrong_p = human("prn_human_other", "Other");
    let bot_p = bot("prn_bot_quill", "QUILL");

    let owner = RoomMember::new(
        &owner_p,
        "owner",
        RoomMembershipRole::Owner,
        RoomMemberStatus::Active,
        HistoryBoundary::explicit_range(0, None, "Owner").unwrap(),
        None,
    )
    .unwrap();
    let future_boundary = HistoryBoundary::future_only(25).unwrap();

    // D001: Human invitation blocked when shared_human_rooms_enabled is false.
    assert_eq!(
        RoomInvitation::issue(
            InvitationId::parse("inv_human_1").unwrap(),
            room_id.clone(),
            &owner,
            RoomStatus::Active,
            false,
            reviewer_p.id().clone(),
            PrincipalKind::Human,
            "reviewer",
            RoomMembershipRole::Viewer,
            future_boundary.clone(),
            "Future messages only",
            None,
            false,
            1_000,
            2_000,
        ),
        Err(MembershipError::SharedHumanRoomsDisabled)
    );

    // Bot invitation requires owner disclosure confirmation (R004).
    assert_eq!(
        RoomInvitation::issue(
            InvitationId::parse("inv_bot_1").unwrap(),
            room_id.clone(),
            &owner,
            RoomStatus::Active,
            false,
            bot_p.id().clone(),
            PrincipalKind::Bot,
            "quill",
            RoomMembershipRole::Member,
            future_boundary.clone(),
            "Future messages only",
            Some(bot_disclosure()),
            false,
            1_000,
            2_000,
        ),
        Err(MembershipError::OwnerConfirmationRequiredForBotDisclosure)
    );

    // Valid human invitation when shared_human_rooms_enabled is true.
    let inv = RoomInvitation::issue(
        InvitationId::parse("inv_human_2").unwrap(),
        room_id,
        &owner,
        RoomStatus::Active,
        true,
        reviewer_p.id().clone(),
        PrincipalKind::Human,
        "reviewer",
        RoomMembershipRole::Viewer,
        future_boundary.clone(),
        "Future messages only",
        None,
        false,
        1_000,
        2_000,
    )
    .unwrap();

    // Wrong principal fails closed.
    assert!(matches!(
        inv.accept(
            &wrong_p,
            RoomStatus::Active,
            true,
            RoomMembershipRole::Viewer,
            &future_boundary,
            1_500
        ),
        Err(MembershipError::InvitationIdentityMismatch { .. })
    ));

    // D001 kill-switch re-checked at accept time.
    assert_eq!(
        inv.accept(
            &reviewer_p,
            RoomStatus::Active,
            false,
            RoomMembershipRole::Viewer,
            &future_boundary,
            1_500
        ),
        Err(MembershipError::SharedHumanRoomsDisabled)
    );

    // Unconfirmed role or history boundary fails closed.
    assert_eq!(
        inv.accept(
            &reviewer_p,
            RoomStatus::Active,
            true,
            RoomMembershipRole::Member,
            &future_boundary,
            1_500
        ),
        Err(MembershipError::InvitationConfirmationMismatch)
    );

    // Expired invitation fails closed.
    assert!(matches!(
        inv.accept(
            &reviewer_p,
            RoomStatus::Active,
            true,
            RoomMembershipRole::Viewer,
            &future_boundary,
            2_000
        ),
        Err(MembershipError::InvitationExpired { .. })
    ));

    // Revoked invitation cannot be accepted.
    let revoked = inv.revoke(&owner, RoomStatus::Active).unwrap();
    assert_eq!(revoked.status(), RoomInvitationStatus::Revoked);
    assert!(matches!(
        revoked.accept(
            &reviewer_p,
            RoomStatus::Active,
            true,
            RoomMembershipRole::Viewer,
            &future_boundary,
            1_500
        ),
        Err(MembershipError::InvitationNotPending {
            status: RoomInvitationStatus::Revoked
        })
    ));

    // Exact identity + role + history boundary confirmation succeeds.
    let (accepted, member) = inv
        .accept(
            &reviewer_p,
            RoomStatus::Active,
            true,
            RoomMembershipRole::Viewer,
            &future_boundary,
            1_500,
        )
        .unwrap();
    assert_eq!(accepted.status(), RoomInvitationStatus::Accepted);
    assert_eq!(member.role(), RoomMembershipRole::Viewer);
    assert_eq!(member.history_boundary().visible_from_seq(), 26);
}

// ---------------------------------------------------------------------------
// 3. Addressing preview & one-level threading (AC3, D002, D008, R005)
// ---------------------------------------------------------------------------

fn sample_roster() -> (Principal, Vec<RoomMember>) {
    let owner_p = human("prn_human_owner", "Owner");
    let viewer_p = human("prn_human_viewer", "Reviewer");
    let quill_p = bot("prn_bot_quill", "QUILL");
    let vigil_p = bot("prn_bot_vigil", "VIGIL");
    let wire_p = bot("prn_bot_wire", "WIRE");
    let observer_bot_p = bot("prn_bot_observer", "OBSERVER");

    let roster = vec![
        RoomMember::new(
            &owner_p,
            "owner",
            RoomMembershipRole::Owner,
            RoomMemberStatus::Active,
            HistoryBoundary::explicit_range(0, None, "Owner").unwrap(),
            None,
        )
        .unwrap(),
        RoomMember::new(
            &viewer_p,
            "reviewer",
            RoomMembershipRole::Viewer,
            RoomMemberStatus::Active,
            HistoryBoundary::future_only(0).unwrap(),
            None,
        )
        .unwrap(),
        RoomMember::new(
            &quill_p,
            "quill",
            RoomMembershipRole::Member,
            RoomMemberStatus::Active,
            HistoryBoundary::future_only(0).unwrap(),
            Some(bot_disclosure()),
        )
        .unwrap(),
        RoomMember::new(
            &vigil_p,
            "vigil",
            RoomMembershipRole::Member,
            RoomMemberStatus::Active,
            HistoryBoundary::future_only(0).unwrap(),
            Some(bot_disclosure()),
        )
        .unwrap(),
        RoomMember::new(
            &wire_p,
            "wire",
            RoomMembershipRole::Member,
            RoomMemberStatus::Active,
            HistoryBoundary::future_only(0).unwrap(),
            Some(bot_disclosure()),
        )
        .unwrap(),
        RoomMember::new(
            &observer_bot_p,
            "observer",
            RoomMembershipRole::Viewer,
            RoomMemberStatus::Active,
            HistoryBoundary::future_only(0).unwrap(),
            Some(bot_disclosure()),
        )
        .unwrap(),
    ];
    (owner_p, roster)
}

#[test]
fn addressing_separates_audience_and_responders_and_ignores_display_filters() {
    let (owner_p, roster) = sample_roster();
    let policy = RoomPolicy::new_persistent();
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();

    // Default explicit-only policy: 0 responders, full active room in audience.
    let preview_unfiltered = resolve_addressing_preview(
        &policy,
        &roster,
        1_000,
        &AddressingPreviewRequest {
            room_id: room_id.clone(),
            sender_principal_id: owner_p.id().clone(),
            body: "Checking earnings notes (email ops@example.test)".to_owned(),
            addressing: AddressingSelection::default(),
            expected_roster_revision: Some(policy.roster_revision()),
            expected_policy_revision: Some(policy.policy_revision()),
            active_display_filter_principal_ids: vec![],
        },
    )
    .unwrap();
    assert_eq!(preview_unfiltered.audience.len(), 6);
    assert!(preview_unfiltered.responders.is_empty());
    assert!(preview_unfiltered.display_filter_ignored);
    assert_eq!(preview_unfiltered.estimated_bot_runs, 0);

    // Display filtering changes NEITHER audience NOR responders.
    let preview_filtered = resolve_addressing_preview(
        &policy,
        &roster,
        1_000,
        &AddressingPreviewRequest {
            room_id: room_id.clone(),
            sender_principal_id: owner_p.id().clone(),
            body: "Checking earnings notes (email ops@example.test)".to_owned(),
            addressing: AddressingSelection::default(),
            expected_roster_revision: Some(policy.roster_revision()),
            expected_policy_revision: Some(policy.policy_revision()),
            active_display_filter_principal_ids: vec![PrincipalId::parse("prn_bot_quill").unwrap()],
        },
    )
    .unwrap();
    assert_eq!(preview_filtered.audience, preview_unfiltered.audience);
    assert_eq!(preview_filtered.responders, preview_unfiltered.responders);

    assert_eq!(
        extract_body_mentions("`ignore @desk`\n```text\n@vigil\n```\n**@quill**\n~~~\n@atlas"),
        vec!["quill".to_owned()]
    );
    // Email address was not misparsed as a mention.
    assert!(
        extract_body_mentions("contact ops@example.test about @quill.")
            .eq(&vec!["quill".to_owned()])
    );
}

#[test]
fn addressing_explicit_selections_and_mentions_override_coordinator_default() {
    let (owner_p, roster) = sample_roster();
    let quill = bot("prn_bot_quill", "QUILL");
    let vigil_id = PrincipalId::parse("prn_bot_vigil").unwrap();
    let observer_id = PrincipalId::parse("prn_bot_observer").unwrap();
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();

    let policy = RoomPolicy::new_persistent()
        .update_reply_policy(
            Revision::zero(),
            RoomReplyPolicy::coordinator_opt_in(&quill, true, true).unwrap(),
            1_000,
        )
        .unwrap();

    // Unaddressed message routes to coordinator only.
    let coord_preview = resolve_addressing_preview(
        &policy,
        &roster,
        1_000,
        &AddressingPreviewRequest {
            room_id: room_id.clone(),
            sender_principal_id: owner_p.id().clone(),
            body: "Summarize Q4 exposure.".to_owned(),
            addressing: AddressingSelection::default(),
            expected_roster_revision: Some(policy.roster_revision()),
            expected_policy_revision: Some(policy.policy_revision()),
            active_display_filter_principal_ids: vec![],
        },
    )
    .unwrap();
    assert_eq!(coord_preview.responders.len(), 1);
    assert_eq!(coord_preview.responders[0].principal_id, *quill.id());
    assert_eq!(
        coord_preview.responders[0].reason,
        RecipientReason::CoordinatorPolicy
    );

    // Explicit @mention overrides coordinator default (QUILL is NOT scheduled).
    // Mentioning a viewer bot (@observer) resolves in audience but is excluded from responders.
    let mention_preview = resolve_addressing_preview(
        &policy,
        &roster,
        1_000,
        &AddressingPreviewRequest {
            room_id,
            sender_principal_id: owner_p.id().clone(),
            body: "Please check risk @vigil and note @observer.".to_owned(),
            addressing: AddressingSelection::default(),
            expected_roster_revision: Some(policy.roster_revision()),
            expected_policy_revision: Some(policy.policy_revision()),
            active_display_filter_principal_ids: vec![],
        },
    )
    .unwrap();
    assert_eq!(mention_preview.responders.len(), 1);
    assert_eq!(mention_preview.responders[0].principal_id, vigil_id);
    assert_eq!(
        mention_preview.responders[0].reason,
        RecipientReason::Mention
    );
    let observer_in_audience = mention_preview
        .audience
        .iter()
        .find(|r| r.principal_id == observer_id)
        .unwrap();
    assert!(!observer_in_audience.eligible_to_respond);
    assert!(observer_in_audience.excluded_reason.is_some());
}

#[test]
fn addressing_broadcast_is_explicitly_bounded_and_ambiguous_or_stale_revisions_fail_closed() {
    let (owner_p, mut roster) = sample_roster();
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let policy = RoomPolicy::new_persistent();

    // Unconfirmed broadcast fails closed.
    assert_eq!(
        resolve_addressing_preview(
            &policy,
            &roster,
            1_000,
            &AddressingPreviewRequest {
                room_id: room_id.clone(),
                sender_principal_id: owner_p.id().clone(),
                body: "All specialists weigh in.".to_owned(),
                addressing: AddressingSelection {
                    mode: AddressingMode::Broadcast,
                    selected_principal_ids: vec![],
                    mention_handles: vec![],
                    broadcast_confirmed: false,
                    desk_convened: false,
                    humans_only: false,
                },
                expected_roster_revision: Some(policy.roster_revision()),
                expected_policy_revision: Some(policy.policy_revision()),
                active_display_filter_principal_ids: vec![],
            },
        ),
        Err(AddressingError::BroadcastConfirmationRequired)
    );

    // Confirmed broadcast yields an explicit bounded list (3 active bot members, excluding viewer bot).
    let broadcast = resolve_addressing_preview(
        &policy,
        &roster,
        1_000,
        &AddressingPreviewRequest {
            room_id: room_id.clone(),
            sender_principal_id: owner_p.id().clone(),
            body: "All specialists weigh in.".to_owned(),
            addressing: AddressingSelection {
                mode: AddressingMode::Broadcast,
                selected_principal_ids: vec![],
                mention_handles: vec![],
                broadcast_confirmed: true,
                desk_convened: false,
                humans_only: false,
            },
            expected_roster_revision: Some(policy.roster_revision()),
            expected_policy_revision: Some(policy.policy_revision()),
            active_display_filter_principal_ids: vec![],
        },
    )
    .unwrap();
    assert_eq!(broadcast.responders.len(), 3);
    assert!(
        broadcast
            .responders
            .iter()
            .all(|r| r.reason == RecipientReason::Broadcast)
    );

    // Lowering max_bot_replies_per_message to 2 causes broadcast of 3 bots to fail closed.
    let tighter_policy = policy
        .update_execution_limits(
            Revision::zero(),
            RoomExecutionLimits::new(1, 2, 2, 12, 64, 200_000, 60).unwrap(),
            1_000,
        )
        .unwrap();
    assert_eq!(
        resolve_addressing_preview(
            &tighter_policy,
            &roster,
            1_000,
            &AddressingPreviewRequest {
                room_id: room_id.clone(),
                sender_principal_id: owner_p.id().clone(),
                body: "All specialists weigh in.".to_owned(),
                addressing: AddressingSelection {
                    mode: AddressingMode::Broadcast,
                    selected_principal_ids: vec![],
                    mention_handles: vec![],
                    broadcast_confirmed: true,
                    desk_convened: false,
                    humans_only: false,
                },
                expected_roster_revision: Some(tighter_policy.roster_revision()),
                expected_policy_revision: Some(tighter_policy.policy_revision()),
                active_display_filter_principal_ids: vec![],
            },
        ),
        Err(AddressingError::BroadcastBoundExceeded {
            eligible_responders: 3,
            max_bot_replies: 2,
        })
    );

    // Changed roster revision fails closed without broadening recipients.
    let bumped_policy = policy.bump_roster_revision(1_000).unwrap();
    assert_eq!(
        resolve_addressing_preview(
            &bumped_policy,
            &roster,
            1_000,
            &AddressingPreviewRequest {
                room_id: room_id.clone(),
                sender_principal_id: owner_p.id().clone(),
                body: "Ask @quill".to_owned(),
                addressing: AddressingSelection::default(),
                expected_roster_revision: Some(Revision::zero()),
                expected_policy_revision: Some(bumped_policy.policy_revision()),
                active_display_filter_principal_ids: vec![],
            },
        ),
        Err(AddressingError::StaleRosterRevision {
            expected: Revision::zero(),
            actual: Revision::new(1).unwrap(),
        })
    );

    // Duplicate PrincipalId entries in roster fail closed instead of desynchronizing auth.
    let mut duplicate_roster = roster.clone();
    duplicate_roster.push(roster[0].clone());
    assert_eq!(
        resolve_addressing_preview(
            &policy,
            &duplicate_roster,
            1_000,
            &AddressingPreviewRequest {
                room_id: room_id.clone(),
                sender_principal_id: owner_p.id().clone(),
                body: "Ask @quill".to_owned(),
                addressing: AddressingSelection::default(),
                expected_roster_revision: Some(policy.roster_revision()),
                expected_policy_revision: Some(policy.policy_revision()),
                active_display_filter_principal_ids: vec![],
            },
        ),
        Err(AddressingError::DuplicateRosterPrincipal {
            principal_id: owner_p.id().clone(),
        })
    );

    // Ambiguous @mention fails closed without broadening recipients.
    let duplicate_quill = bot("prn_bot_quill_v2", "QUILL v2");
    roster.push(
        RoomMember::new(
            &duplicate_quill,
            "QUILL",
            RoomMembershipRole::Member,
            RoomMemberStatus::Active,
            HistoryBoundary::future_only(0).unwrap(),
            Some(bot_disclosure()),
        )
        .unwrap(),
    );
    assert!(matches!(
        resolve_addressing_preview(
            &policy,
            &roster,
            1_000,
            &AddressingPreviewRequest {
                room_id,
                sender_principal_id: owner_p.id().clone(),
                body: "Ask @quill for guidance".to_owned(),
                addressing: AddressingSelection::default(),
                expected_roster_revision: Some(policy.roster_revision()),
                expected_policy_revision: Some(policy.policy_revision()),
                active_display_filter_principal_ids: vec![],
            },
        ),
        Err(AddressingError::AmbiguousMention { mention, matching_principal_ids })
            if mention == "quill" && matching_principal_ids.len() == 2
    ));
}

#[test]
fn one_level_threading_preserves_original_root_and_enforces_history_boundary_on_parent_preview() {
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let other_room = RoomId::parse("rm_desk_beta").unwrap();
    let msg_root = ContributionId::parse("msg_root_1").unwrap();
    let msg_reply_1 = ContributionId::parse("msg_reply_1").unwrap();
    let msg_reply_2 = ContributionId::parse("msg_reply_2").unwrap();

    // Top-level message.
    let root_link = resolve_thread_link(&msg_root, &room_id, None).unwrap();
    assert_eq!(root_link.root_contribution_id, msg_root);
    assert_eq!(root_link.parent_contribution_id, None);

    // Reply to root.
    let root_ref = ParentContributionRef {
        contribution_id: msg_root.clone(),
        root_contribution_id: msg_root.clone(),
        parent_contribution_id: None,
        room_id: room_id.clone(),
        room_seq: 5,
    };
    let reply1_link = resolve_thread_link(&msg_reply_1, &room_id, Some(&root_ref)).unwrap();
    assert_eq!(reply1_link.root_contribution_id, msg_root);
    assert_eq!(reply1_link.parent_contribution_id, Some(msg_root.clone()));

    // Reply to a reply preserves the original root while linking its immediate parent (D008).
    let reply1_ref = ParentContributionRef {
        contribution_id: msg_reply_1.clone(),
        root_contribution_id: reply1_link.root_contribution_id.clone(),
        parent_contribution_id: reply1_link.parent_contribution_id.clone(),
        room_id: room_id.clone(),
        room_seq: 6,
    };
    let reply2_link = resolve_thread_link(&msg_reply_2, &room_id, Some(&reply1_ref)).unwrap();
    assert_eq!(reply2_link.root_contribution_id, msg_root);
    assert_eq!(
        reply2_link.parent_contribution_id,
        Some(msg_reply_1.clone())
    );

    // Cross-room parent rejected.
    assert!(matches!(
        resolve_thread_link(&msg_reply_2, &other_room, Some(&reply1_ref)),
        Err(AddressingError::CrossRoomParent { .. })
    ));

    // Parent preview respects viewer history boundary (R005).
    let future_boundary = HistoryBoundary::future_only(10).unwrap();
    let restricted = resolve_parent_preview(&root_ref, &future_boundary, "Confidential thesis");
    assert!(restricted.restricted_by_history_boundary);
    assert_eq!(restricted.excerpt, None);

    let full_boundary = HistoryBoundary::explicit_range(0, None, "All").unwrap();
    let visible = resolve_parent_preview(&root_ref, &full_boundary, "Confidential thesis");
    assert!(!visible.restricted_by_history_boundary);
    assert_eq!(visible.excerpt.as_deref(), Some("Confidential thesis"));
}

// ---------------------------------------------------------------------------
// 4. Handoff graphs & shared turn budgets (AC4, D007)
// ---------------------------------------------------------------------------

#[test]
fn handoff_graphs_reject_self_reciprocal_and_transitive_cycles() {
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let turn_id = TurnId::parse("trn_001").unwrap();
    let bot_a = PrincipalId::parse("prn_bot_a").unwrap();
    let bot_b = PrincipalId::parse("prn_bot_b").unwrap();
    let bot_c = PrincipalId::parse("prn_bot_c").unwrap();
    let bot_d = PrincipalId::parse("prn_bot_d").unwrap();

    let mut tracker =
        TurnBudgetTracker::new(turn_id, room_id, RoomExecutionLimits::default(), true);
    tracker
        .plan_direct_replies(vec![DirectRunPlan {
            run_id: BotRunId::parse("run_a").unwrap(),
            bot_principal_id: bot_a.clone(),
            active_turns_in_room: 0,
            effective_permissions: perms(&["room.read", "market_data.read"]),
        }])
        .unwrap();

    // Self-handoff (A -> A) rejected.
    assert_eq!(
        tracker.request_handoff(HandoffRequest {
            handoff_id: HandoffId::parse("hof_self").unwrap(),
            parent_run_id: BotRunId::parse("run_a").unwrap(),
            child_run_id: BotRunId::parse("run_a2").unwrap(),
            target_bot: bot_a.clone(),
            target_active_turns_in_room: 0,
            target_effective_permissions: perms(&["room.read"]),
            requested_permissions: perms(&["room.read"]),
            estimated_tool_calls: 1,
            estimated_tokens: 500,
            elapsed_ms: 1_000,
        }),
        Err(TurnRuleError::CycleDetected {
            from_bot: bot_a.clone(),
            to_bot: bot_a.clone(),
        })
    );

    // Valid hop 1: A -> B.
    let edge_ab = tracker
        .request_handoff(HandoffRequest {
            handoff_id: HandoffId::parse("hof_ab").unwrap(),
            parent_run_id: BotRunId::parse("run_a").unwrap(),
            child_run_id: BotRunId::parse("run_b").unwrap(),
            target_bot: bot_b.clone(),
            target_active_turns_in_room: 0,
            target_effective_permissions: perms(&["room.read", "market_data.read"]),
            requested_permissions: perms(&["room.read", "market_data.read"]),
            estimated_tool_calls: 2,
            estimated_tokens: 1_000,
            elapsed_ms: 2_000,
        })
        .unwrap();
    assert_eq!(edge_ab.hop_depth, 1);

    // Reciprocal cycle (B -> A) rejected.
    assert_eq!(
        tracker.request_handoff(HandoffRequest {
            handoff_id: HandoffId::parse("hof_ba").unwrap(),
            parent_run_id: BotRunId::parse("run_b").unwrap(),
            child_run_id: BotRunId::parse("run_a_back").unwrap(),
            target_bot: bot_a.clone(),
            target_active_turns_in_room: 0,
            target_effective_permissions: perms(&["room.read"]),
            requested_permissions: perms(&["room.read"]),
            estimated_tool_calls: 1,
            estimated_tokens: 500,
            elapsed_ms: 3_000,
        }),
        Err(TurnRuleError::CycleDetected {
            from_bot: bot_b.clone(),
            to_bot: bot_a.clone(),
        })
    );

    // Valid hop 2: B -> C.
    let edge_bc = tracker
        .request_handoff(HandoffRequest {
            handoff_id: HandoffId::parse("hof_bc").unwrap(),
            parent_run_id: BotRunId::parse("run_b").unwrap(),
            child_run_id: BotRunId::parse("run_c").unwrap(),
            target_bot: bot_c.clone(),
            target_active_turns_in_room: 0,
            target_effective_permissions: perms(&["room.read"]),
            requested_permissions: perms(&["room.read"]),
            estimated_tool_calls: 1,
            estimated_tokens: 1_000,
            elapsed_ms: 4_000,
        })
        .unwrap();
    assert_eq!(edge_bc.hop_depth, 2);

    // Transitive cycle (C -> A) rejected BEFORE depth check.
    assert_eq!(
        tracker.request_handoff(HandoffRequest {
            handoff_id: HandoffId::parse("hof_ca").unwrap(),
            parent_run_id: BotRunId::parse("run_c").unwrap(),
            child_run_id: BotRunId::parse("run_a_trans").unwrap(),
            target_bot: bot_a.clone(),
            target_active_turns_in_room: 0,
            target_effective_permissions: perms(&["room.read"]),
            requested_permissions: perms(&["room.read"]),
            estimated_tool_calls: 1,
            estimated_tokens: 500,
            elapsed_ms: 5_000,
        }),
        Err(TurnRuleError::CycleDetected {
            from_bot: bot_c.clone(),
            to_bot: bot_a.clone(),
        })
    );

    // Hop depth 3 (C -> D) exceeds D007 ceiling of 2 hops.
    assert_eq!(
        tracker.request_handoff(HandoffRequest {
            handoff_id: HandoffId::parse("hof_cd").unwrap(),
            parent_run_id: BotRunId::parse("run_c").unwrap(),
            child_run_id: BotRunId::parse("run_d").unwrap(),
            target_bot: bot_d,
            target_active_turns_in_room: 0,
            target_effective_permissions: perms(&["room.read"]),
            requested_permissions: perms(&["room.read"]),
            estimated_tool_calls: 1,
            estimated_tokens: 500,
            elapsed_ms: 5_000,
        }),
        Err(TurnRuleError::HandoffDepthExceeded {
            depth: 3,
            max_hops: 2,
        })
    );
}

#[test]
fn shared_turn_budgets_enforce_caps_across_branches_without_authority_expansion_or_resets() {
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let turn_id = TurnId::parse("trn_budget").unwrap();
    let bot_a = PrincipalId::parse("prn_bot_a").unwrap();
    let bot_b = PrincipalId::parse("prn_bot_b").unwrap();
    let bot_c = PrincipalId::parse("prn_bot_c").unwrap();
    let bot_d = PrincipalId::parse("prn_bot_d").unwrap();

    // Tightened limits: 1 active turn/bot, max 2 direct replies, max 2 hops,
    // max 3 total runs, max 4 tool calls, 1_000 token budget, 10s timeout.
    let limits = RoomExecutionLimits::new(1, 2, 2, 3, 4, 1_000, 10).unwrap();

    // Per-bot concurrency check (1 active turn/bot/room).
    assert!(check_bot_concurrency(&bot_a, 0, limits).is_ok());
    assert!(matches!(
        check_bot_concurrency(&bot_a, 1, limits),
        Err(TurnRuleError::BotConcurrencyLimitExceeded { .. })
    ));

    let mut tracker = TurnBudgetTracker::new(turn_id, room_id, limits, true);

    // Fan-out > 2 rejected atomically.
    assert_eq!(
        tracker.plan_direct_replies(vec![
            DirectRunPlan {
                run_id: BotRunId::parse("run_1").unwrap(),
                bot_principal_id: bot_a.clone(),
                active_turns_in_room: 0,
                effective_permissions: perms(&["room.read"]),
            },
            DirectRunPlan {
                run_id: BotRunId::parse("run_2").unwrap(),
                bot_principal_id: bot_b.clone(),
                active_turns_in_room: 0,
                effective_permissions: perms(&["room.read"]),
            },
            DirectRunPlan {
                run_id: BotRunId::parse("run_3").unwrap(),
                bot_principal_id: bot_c.clone(),
                active_turns_in_room: 0,
                effective_permissions: perms(&["room.read"]),
            },
        ]),
        Err(TurnRuleError::DirectReplyFanOutExceeded {
            requested: 3,
            max: 2,
        })
    );
    assert_eq!(tracker.usage().runs_used, 0);

    // Plan 2 direct runs (A and B).
    tracker
        .plan_direct_replies(vec![
            DirectRunPlan {
                run_id: BotRunId::parse("run_a").unwrap(),
                bot_principal_id: bot_a,
                active_turns_in_room: 0,
                effective_permissions: perms(&["room.read"]),
            },
            DirectRunPlan {
                run_id: BotRunId::parse("run_b").unwrap(),
                bot_principal_id: bot_b,
                active_turns_in_room: 0,
                effective_permissions: perms(&["room.read"]),
            },
        ])
        .unwrap();

    // Branch A consumes 2 tool calls and 600 tokens.
    let usage = tracker
        .record_usage(&BotRunId::parse("run_a").unwrap(), 2, 600, 4_000)
        .unwrap();
    assert_eq!(usage.tool_calls_used, 2);
    assert_eq!(usage.tokens_used, 600);
    assert_eq!(usage.elapsed_ms, 4_000);

    // Authority expansion on handoff fails closed (parent does not hold portfolio.read).
    assert_eq!(
        tracker.request_handoff(HandoffRequest {
            handoff_id: HandoffId::parse("hof_expand").unwrap(),
            parent_run_id: BotRunId::parse("run_b").unwrap(),
            child_run_id: BotRunId::parse("run_c").unwrap(),
            target_bot: bot_c.clone(),
            target_active_turns_in_room: 0,
            target_effective_permissions: perms(&["room.read", "portfolio.read"]),
            requested_permissions: perms(&["room.read", "portfolio.read"]),
            estimated_tool_calls: 1,
            estimated_tokens: 200,
            elapsed_ms: 5_000,
        }),
        Err(TurnRuleError::AuthorityExpansion {
            permission: "portfolio.read".to_owned(),
        })
    );

    // Shared token budget across branches: branch B handoff requesting 500 tokens exceeds 1_000 total (600 + 500 = 1_100).
    assert_eq!(
        tracker.request_handoff(HandoffRequest {
            handoff_id: HandoffId::parse("hof_tokens").unwrap(),
            parent_run_id: BotRunId::parse("run_b").unwrap(),
            child_run_id: BotRunId::parse("run_c").unwrap(),
            target_bot: bot_c.clone(),
            target_active_turns_in_room: 0,
            target_effective_permissions: perms(&["room.read"]),
            requested_permissions: perms(&["room.read"]),
            estimated_tool_calls: 1,
            estimated_tokens: 500,
            elapsed_ms: 5_000,
        }),
        Err(TurnRuleError::TokenBudgetExceeded {
            attempted: 1_100,
            token_budget: 1_000,
        })
    );

    // Valid handoff B -> C fits within shared caps (run 3/3).
    // Admission pre-check validates estimates without double-counting into used counters.
    tracker
        .request_handoff(HandoffRequest {
            handoff_id: HandoffId::parse("hof_bc").unwrap(),
            parent_run_id: BotRunId::parse("run_b").unwrap(),
            child_run_id: BotRunId::parse("run_c").unwrap(),
            target_bot: bot_c,
            target_active_turns_in_room: 0,
            target_effective_permissions: perms(&["room.read"]),
            requested_permissions: perms(&["room.read"]),
            estimated_tool_calls: 1,
            estimated_tokens: 300,
            elapsed_ms: 6_000,
        })
        .unwrap();
    assert_eq!(tracker.usage().tool_calls_used, 2);
    assert_eq!(tracker.usage().tokens_used, 600);

    // 4th run exceeds max_runs_per_turn (3).
    assert_eq!(
        tracker.request_handoff(HandoffRequest {
            handoff_id: HandoffId::parse("hof_cd").unwrap(),
            parent_run_id: BotRunId::parse("run_c").unwrap(),
            child_run_id: BotRunId::parse("run_d").unwrap(),
            target_bot: bot_d,
            target_active_turns_in_room: 0,
            target_effective_permissions: perms(&["room.read"]),
            requested_permissions: perms(&["room.read"]),
            estimated_tool_calls: 0,
            estimated_tokens: 50,
            elapsed_ms: 6_500,
        }),
        Err(TurnRuleError::RunCapExceeded {
            attempted: 4,
            max_runs: 3,
        })
    );

    // Tool-call cap across branches (2 + 3 = 5 > 4).
    assert_eq!(
        tracker.record_usage(&BotRunId::parse("run_c").unwrap(), 3, 0, 7_000),
        Err(TurnRuleError::ToolCallCapExceeded {
            attempted: 5,
            max_tool_calls: 4,
        })
    );

    // Elapsed-time cap across branches (10_001ms > 10_000ms).
    assert_eq!(
        tracker.record_usage(&BotRunId::parse("run_c").unwrap(), 1, 50, 10_001),
        Err(TurnRuleError::ElapsedTimeExceeded {
            elapsed_ms: 10_001,
            max_elapsed_ms: 10_000,
        })
    );

    // Final within-budget usage records actual branch C consumption without double-counting estimates.
    let final_usage = tracker
        .record_usage(&BotRunId::parse("run_c").unwrap(), 2, 400, 10_000)
        .unwrap();
    assert_eq!(final_usage.runs_used, 3);
    assert_eq!(final_usage.tool_calls_used, 4);
    assert_eq!(final_usage.tokens_used, 1_000);
    assert_eq!(final_usage.elapsed_ms, 10_000);
}
