//! TDD suite for four-scope persistent memory domain invariants, explicit
//! consent capture, confirmation-status guards, scope-promotion guards and
//! authorized recall provenance (`terminalq-04-memory-services:T407`).

use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{EventId, Revision};
use terminalq_domain::memory::{
    BotInferredMemoryRequest, ConversationHistoryRef, ExplicitMemorySaveRequest,
    MemoryCaptureMethod, MemoryCaptureMode, MemoryCitationId, MemoryCitationProjection,
    MemoryConfidence, MemoryConfirmationStatus, MemoryCorrectionRequest, MemoryError, MemoryId,
    MemoryItem, MemoryItemSpec, MemoryLifecycleStatus, MemoryRecallContext, MemoryResourceKind,
    MemoryScope, MemorySuggestion, MemorySuggestionId, MemorySuggestionProposal,
    MemorySuggestionStatus, MemoryVersion, MemoryVisibility, RESTRICTED_CITATION_LABEL,
    RoomMemoryCapturePolicy, RunLocalContext, ScopePromotionRequest, SuggestionAcceptanceRequest,
    authorize_memory_recall, project_memory_citation,
};
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyDenialReason,
    PolicyMode, PolicyOutcome, PolicyService, PrincipalRole, ProtectedSurface, RoomPolicyContext,
};
use terminalq_domain::room::{ResourceId, Room, RoomId};
use terminalq_domain::room_policy::RoomKind;

fn human(id: &str, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, name).unwrap()
}

fn bot_principal(id: &str, name: &str) -> Principal {
    Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Bot, name).unwrap()
}

fn human_caller(principal: &Principal, role: PrincipalRole) -> CallerIdentity {
    CallerIdentity::authenticated_human(principal.clone(), "sess_alpha_001", role).unwrap()
}

fn bot_caller(
    bot_p: &Principal,
    bot_id: &str,
    initiating_user: &Principal,
    room_id: &RoomId,
    run_id: &str,
) -> CallerIdentity {
    let attr = BotActionAttribution::new(
        bot_p.clone(),
        BotId::parse(bot_id).unwrap(),
        initiating_user.clone(),
        "sess_alpha_001",
        PrincipalRole::Owner,
        room_id.clone(),
        BotRunId::parse(run_id).unwrap(),
    )
    .unwrap();
    CallerIdentity::bot_action(attr)
}

fn rev(n: u64) -> Revision {
    Revision::new(n).unwrap()
}

fn sample_room(owner: &Principal, members: Vec<PrincipalId>) -> Room {
    Room::new(RoomId::parse("rm_desk_alpha").unwrap(), owner, members).unwrap()
}

#[test]
fn conversation_history_persistent_memory_and_run_local_context_are_strictly_distinct() {
    let owner = human("prn_human_owner", "Owner");
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let run_1 = BotRunId::parse("run_001").unwrap();
    let run_2 = BotRunId::parse("run_002").unwrap();
    let bot_id = BotId::parse("bot_analyst").unwrap();

    let history_ref = ConversationHistoryRef::new(
        room_id.clone(),
        EventId::parse("evt_msg_101").unwrap(),
        owner.id().clone(),
        1_700_000_000_000,
    )
    .unwrap();
    assert_eq!(
        history_ref.resource_kind(),
        MemoryResourceKind::ConversationHistory
    );
    assert!(!history_ref.resource_kind().is_persistent_memory());
    assert!(!history_ref.resource_kind().is_recallable_across_runs());

    let mut run_local =
        RunLocalContext::new(run_1.clone(), bot_id, &owner, room_id, 1_700_000_000_500).unwrap();
    assert_eq!(
        run_local.resource_kind(),
        MemoryResourceKind::RunLocalContext
    );
    assert!(!run_local.resource_kind().is_persistent_memory());
    assert!(!run_local.resource_kind().is_recallable_across_runs());

    run_local
        .put(&run_1, "scratch_note", "transient calculation")
        .unwrap();
    assert_eq!(
        run_local.get(&run_1, "scratch_note").unwrap(),
        Some("transient calculation")
    );

    // Cross-run reads and writes fail closed.
    assert!(matches!(
        run_local.get(&run_2, "scratch_note"),
        Err(MemoryError::RunLocalIsolationViolation { .. })
    ));
    assert!(matches!(
        run_local.put(&run_2, "other_key", "leak"),
        Err(MemoryError::RunLocalIsolationViolation { .. })
    ));

    // Persistent memory is strictly distinct and recallable across runs.
    let caller = human_caller(&owner, PrincipalRole::Owner);
    let saved = MemoryItem::create_explicit_save(
        &caller,
        ExplicitMemorySaveRequest {
            memory_id: MemoryId::parse("mem_pref_001").unwrap(),
            subject: "Risk tolerance".to_owned(),
            content: "Prefer conservative income focus.".to_owned(),
            scope: MemoryScope::UserPrivate,
            room_id: None,
            bot_id: None,
            visibility: None,
            origin_evidence_ref: Some(history_ref.to_origin_evidence_ref()),
            confidence: MemoryConfidence::certain(),
            policy_version: rev(1),
            created_at: 1_700_000_001_000,
            expires_at: None,
        },
        None,
    )
    .unwrap();
    assert_eq!(saved.resource_kind(), MemoryResourceKind::PersistentMemory);
    assert!(saved.resource_kind().is_persistent_memory());
    assert!(saved.resource_kind().is_recallable_across_runs());
}

#[test]
fn memory_item_enforces_all_four_scopes_and_required_fields() {
    let owner = human("prn_human_owner", "Owner");
    let caller = human_caller(&owner, PrincipalRole::Owner);
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let bot_id = BotId::parse("bot_analyst").unwrap();
    let room_policy =
        RoomMemoryCapturePolicy::default_for_persistent_room(room_id.clone(), rev(2)).unwrap();

    // 1. user_private
    let user_private = MemoryItem::create_explicit_save(
        &caller,
        ExplicitMemorySaveRequest {
            memory_id: MemoryId::parse("mem_up_1").unwrap(),
            subject: "Tax jurisdiction".to_owned(),
            content: "Report figures in USD.".to_owned(),
            scope: MemoryScope::UserPrivate,
            room_id: None,
            bot_id: None,
            visibility: None,
            origin_evidence_ref: Some(ResourceId::parse("evt_1").unwrap()),
            confidence: MemoryConfidence::new(0.95).unwrap(),
            policy_version: rev(2),
            created_at: 10_000,
            expires_at: Some(20_000),
        },
        None,
    )
    .unwrap();
    assert_eq!(user_private.scope(), MemoryScope::UserPrivate);
    assert_eq!(user_private.visibility(), MemoryVisibility::OwnerPrivate);
    assert_eq!(user_private.owner_principal_id(), owner.id());
    assert_eq!(user_private.author_principal_id(), owner.id());
    assert_eq!(
        user_private.origin_evidence_ref(),
        Some(&ResourceId::parse("evt_1").unwrap())
    );
    assert_eq!(
        user_private.capture_method(),
        MemoryCaptureMethod::ExplicitUserSave
    );
    assert_eq!(
        user_private.confirmation_status(),
        MemoryConfirmationStatus::Confirmed
    );
    assert_eq!(user_private.version(), MemoryVersion::initial());
    assert_eq!(user_private.revision(), rev(1));
    assert_eq!(user_private.created_at(), 10_000);
    assert_eq!(user_private.updated_at(), 10_000);
    assert_eq!(user_private.expires_at(), Some(20_000));
    assert_eq!(user_private.supersedes_memory_id(), None);

    // 2. user_bot
    let user_bot = MemoryItem::create_explicit_save(
        &caller,
        ExplicitMemorySaveRequest {
            memory_id: MemoryId::parse("mem_ub_1").unwrap(),
            subject: "Briefing style".to_owned(),
            content: "Lead with concise bullet points.".to_owned(),
            scope: MemoryScope::UserBot,
            room_id: None,
            bot_id: Some(bot_id.clone()),
            visibility: None,
            origin_evidence_ref: None,
            confidence: MemoryConfidence::certain(),
            policy_version: rev(2),
            created_at: 10_000,
            expires_at: None,
        },
        None,
    )
    .unwrap();
    assert_eq!(user_bot.scope(), MemoryScope::UserBot);
    assert_eq!(user_bot.bot_id(), Some(&bot_id));
    assert_eq!(user_bot.room_id(), None);
    assert_eq!(user_bot.visibility(), MemoryVisibility::OwnerPrivate);

    // 3. room_shared
    let room_shared = MemoryItem::create_explicit_save(
        &caller,
        ExplicitMemorySaveRequest {
            memory_id: MemoryId::parse("mem_rs_1").unwrap(),
            subject: "Desk benchmark".to_owned(),
            content: "Compare quarterly results against S&P 500.".to_owned(),
            scope: MemoryScope::RoomShared,
            room_id: Some(room_id.clone()),
            bot_id: None,
            visibility: None,
            origin_evidence_ref: Some(ResourceId::parse("evt_2").unwrap()),
            confidence: MemoryConfidence::certain(),
            policy_version: rev(2),
            created_at: 10_000,
            expires_at: None,
        },
        Some(&room_policy),
    )
    .unwrap();
    assert_eq!(room_shared.scope(), MemoryScope::RoomShared);
    assert_eq!(room_shared.room_id(), Some(&room_id));
    assert_eq!(room_shared.bot_id(), None);
    assert_eq!(room_shared.visibility(), MemoryVisibility::RoomShared);

    // 4. room_bot
    let room_bot = MemoryItem::create_explicit_save(
        &caller,
        ExplicitMemorySaveRequest {
            memory_id: MemoryId::parse("mem_rb_1").unwrap(),
            subject: "Analyst checklist".to_owned(),
            content: "Always check earnings date before summarizing.".to_owned(),
            scope: MemoryScope::RoomBot,
            room_id: Some(room_id.clone()),
            bot_id: Some(bot_id.clone()),
            visibility: None,
            origin_evidence_ref: Some(ResourceId::parse("evt_3").unwrap()),
            confidence: MemoryConfidence::certain(),
            policy_version: rev(2),
            created_at: 10_000,
            expires_at: None,
        },
        Some(&room_policy),
    )
    .unwrap();
    assert_eq!(room_bot.scope(), MemoryScope::RoomBot);
    assert_eq!(room_bot.room_id(), Some(&room_id));
    assert_eq!(room_bot.bot_id(), Some(&bot_id));
    assert_eq!(room_bot.visibility(), MemoryVisibility::RoomShared);

    // Scope-binding mismatches fail closed.
    assert!(matches!(
        MemoryItem::create_explicit_save(
            &caller,
            ExplicitMemorySaveRequest {
                memory_id: MemoryId::parse("mem_bad_1").unwrap(),
                subject: "Bad".to_owned(),
                content: "user_private must not have room_id".to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: Some(room_id.clone()),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                confidence: MemoryConfidence::certain(),
                policy_version: rev(1),
                created_at: 10_000,
                expires_at: None,
            },
            Some(&room_policy),
        ),
        Err(MemoryError::ScopeBindingMismatch {
            scope: MemoryScope::UserPrivate,
            ..
        })
    ));

    // Temporary rooms disable durable capture by default.
    let temp_policy =
        RoomMemoryCapturePolicy::default_for_temporary_room(room_id.clone(), rev(1)).unwrap();
    assert!(matches!(
        MemoryItem::create_explicit_save(
            &caller,
            ExplicitMemorySaveRequest {
                memory_id: MemoryId::parse("mem_temp_1").unwrap(),
                subject: "Temp".to_owned(),
                content: "Should be blocked in temporary room".to_owned(),
                scope: MemoryScope::RoomShared,
                room_id: Some(room_id),
                bot_id: None,
                visibility: None,
                origin_evidence_ref: None,
                confidence: MemoryConfidence::certain(),
                policy_version: rev(1),
                created_at: 10_000,
                expires_at: None,
            },
            Some(&temp_policy),
        ),
        Err(MemoryError::RoomCaptureDisabled { .. })
    ));
}

#[test]
fn memory_item_spec_rejects_invalid_supersession_timestamps_and_confidence() {
    let owner = human("prn_human_owner", "Owner");
    assert!(MemoryConfidence::new(-0.1).is_err());
    assert!(MemoryConfidence::new(1.01).is_err());
    assert!(MemoryConfidence::new(f64::NAN).is_err());
    assert!(MemoryConfidence::new(f64::INFINITY).is_err());

    let base_spec = || MemoryItemSpec {
        memory_id: MemoryId::parse("mem_001").unwrap(),
        owner_principal_id: owner.id().clone(),
        subject: "Subject".to_owned(),
        content: "Content".to_owned(),
        scope: MemoryScope::UserPrivate,
        room_id: None,
        bot_id: None,
        visibility: MemoryVisibility::OwnerPrivate,
        author_principal_id: owner.id().clone(),
        origin_evidence_ref: None,
        capture_method: MemoryCaptureMethod::ExplicitUserSave,
        created_at: 5_000,
        updated_at: 5_000,
        expires_at: None,
        confidence: MemoryConfidence::certain(),
        confirmation_status: MemoryConfirmationStatus::Confirmed,
        status: MemoryLifecycleStatus::Active,
        excluded_from_recall: false,
        version: MemoryVersion::initial(),
        revision: rev(1),
        policy_version: rev(1),
        supersedes_memory_id: None,
        superseded_by_memory_id: None,
    };

    // version 1 cannot supersede another memory
    let mut bad_v1 = base_spec();
    bad_v1.supersedes_memory_id = Some(MemoryId::parse("mem_000").unwrap());
    assert!(matches!(
        MemoryItem::from_spec(bad_v1),
        Err(MemoryError::InvalidSupersession { .. })
    ));

    // version 2 must reference supersedes_memory_id
    let mut bad_v2 = base_spec();
    bad_v2.version = MemoryVersion::new(2).unwrap();
    assert!(matches!(
        MemoryItem::from_spec(bad_v2),
        Err(MemoryError::InvalidSupersession { .. })
    ));

    // cannot supersede itself
    let mut self_sup = base_spec();
    self_sup.version = MemoryVersion::new(2).unwrap();
    self_sup.supersedes_memory_id = Some(MemoryId::parse("mem_001").unwrap());
    assert!(matches!(
        MemoryItem::from_spec(self_sup),
        Err(MemoryError::InvalidSupersession { .. })
    ));

    // expires_at must be strictly after created_at
    let mut bad_exp = base_spec();
    bad_exp.expires_at = Some(5_000);
    assert!(matches!(
        MemoryItem::from_spec(bad_exp),
        Err(MemoryError::ExpiresNotAfterCreated { .. })
    ));

    // private scope cannot carry room_shared visibility
    let mut bad_vis = base_spec();
    bad_vis.visibility = MemoryVisibility::RoomShared;
    assert!(matches!(
        MemoryItem::from_spec(bad_vis),
        Err(MemoryError::VisibilityScopeMismatch { .. })
    ));
}

#[test]
fn bot_proposals_allow_only_pending_suggestion_or_policy_permitted_inferred_item() {
    let owner = human("prn_human_owner", "Owner");
    let other_human = human("prn_human_guest", "Guest");
    let bot_p = bot_principal("prn_bot_analyst", "Analyst Bot");
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let bot_id = BotId::parse("bot_analyst").unwrap();

    let bot_identity = bot_caller(&bot_p, "bot_analyst", &owner, &room_id, "run_101");
    let owner_identity = human_caller(&owner, PrincipalRole::Owner);
    let guest_identity = human_caller(&other_human, PrincipalRole::Member);

    let suggest_policy =
        RoomMemoryCapturePolicy::default_for_persistent_room(room_id.clone(), rev(1)).unwrap();
    let explicit_only_policy = RoomMemoryCapturePolicy::new(
        room_id.clone(),
        RoomKind::Persistent,
        MemoryCaptureMode::ExplicitOnly,
        false,
        true,
        rev(1),
    )
    .unwrap();
    let inferred_allowed_policy = RoomMemoryCapturePolicy::new(
        room_id.clone(),
        RoomKind::Persistent,
        MemoryCaptureMode::SuggestOnly,
        true,
        true,
        rev(1),
    )
    .unwrap();

    // Bot cannot directly create a confirmed persistent memory.
    assert_eq!(
        MemoryItem::create_explicit_save(
            &bot_identity,
            ExplicitMemorySaveRequest {
                memory_id: MemoryId::parse("mem_bot_direct").unwrap(),
                subject: "Unauthorized save".to_owned(),
                content: "Bot trying to bypass consent".to_owned(),
                scope: MemoryScope::UserPrivate,
                room_id: None,
                bot_id: None,
                visibility: None,
                origin_evidence_ref: Some(ResourceId::parse("evt_1").unwrap()),
                confidence: MemoryConfidence::certain(),
                policy_version: rev(1),
                created_at: 10_000,
                expires_at: None,
            },
            None,
        ),
        Err(MemoryError::BotCannotCreateConfirmedMemory)
    );

    // Bot suggestion blocked under ExplicitOnly room policy.
    let proposal = || MemorySuggestionProposal {
        suggestion_id: MemorySuggestionId::parse("sug_001").unwrap(),
        owner_principal_id: owner.id().clone(),
        proposing_bot_display_name: "Analyst Bot".to_owned(),
        origin_evidence_ref: ResourceId::parse("evt_10").unwrap(),
        proposed_subject: "Dividend preference".to_owned(),
        proposed_content: "Owner prefers dividend-paying ETFs.".to_owned(),
        proposed_scope: MemoryScope::UserBot,
        proposed_room_id: None,
        proposed_bot_id: Some(bot_id.clone()),
        confidence: MemoryConfidence::new(0.82).unwrap(),
        created_at: 10_000,
        expires_at: Some(50_000),
    };
    assert!(matches!(
        MemorySuggestion::propose(&bot_identity, proposal(), &explicit_only_policy),
        Err(MemoryError::BotSuggestionsDisabled { .. })
    ));

    // Bot suggestion succeeds as Pending under SuggestOnly policy.
    let suggestion = MemorySuggestion::propose(&bot_identity, proposal(), &suggest_policy).unwrap();
    assert_eq!(suggestion.status(), MemorySuggestionStatus::Pending);
    assert_eq!(suggestion.created_memory_id(), None);

    // Neither the bot nor a non-owner human can accept the suggestion.
    let accept_req = || SuggestionAcceptanceRequest {
        memory_id: MemoryId::parse("mem_from_sug_001").unwrap(),
        expected_revision: rev(1),
        override_scope: None,
        override_room_id: None,
        override_bot_id: None,
        override_subject: None,
        override_content: None,
        expires_at: None,
        policy_version: rev(1),
        decided_at: 12_000,
    };
    assert_eq!(
        suggestion.accept(&bot_identity, accept_req(), None),
        Err(MemoryError::BotCannotDecideSuggestion)
    );
    assert_eq!(
        suggestion.accept(&guest_identity, accept_req(), None),
        Err(MemoryError::OwnerAuthorizationRequired)
    );

    // Owner accepts suggestion -> creates Confirmed persistent MemoryItem.
    let (accepted, created_memory) = suggestion
        .accept(&owner_identity, accept_req(), None)
        .unwrap();
    assert_eq!(accepted.status(), MemorySuggestionStatus::Accepted);
    assert_eq!(accepted.revision(), rev(2));
    assert_eq!(
        accepted.created_memory_id(),
        Some(&MemoryId::parse("mem_from_sug_001").unwrap())
    );
    assert_eq!(
        created_memory.capture_method(),
        MemoryCaptureMethod::AcceptedBotSuggestion
    );
    assert_eq!(
        created_memory.confirmation_status(),
        MemoryConfirmationStatus::Confirmed
    );
    assert_eq!(created_memory.scope(), MemoryScope::UserBot);
    assert_eq!(created_memory.bot_id(), Some(&bot_id));

    // Bot-inferred item is rejected when room capture policy does not opt in.
    let inferred_req = || BotInferredMemoryRequest {
        memory_id: MemoryId::parse("mem_inf_001").unwrap(),
        owner_principal_id: owner.id().clone(),
        subject: "Timezone".to_owned(),
        content: "Appears to work in US Eastern hours.".to_owned(),
        scope: MemoryScope::UserBot,
        room_id: None,
        bot_id: Some(bot_id.clone()),
        origin_evidence_ref: ResourceId::parse("evt_11").unwrap(),
        confidence: MemoryConfidence::new(0.7).unwrap(),
        policy_version: rev(1),
        created_at: 15_000,
        expires_at: None,
    };
    assert!(matches!(
        MemoryItem::create_bot_inferred(&bot_identity, inferred_req(), &suggest_policy),
        Err(MemoryError::BotInferredCaptureDisallowed { .. })
    ));

    // Bot-inferred item succeeds when policy permits, and is strictly Inferred.
    let inferred =
        MemoryItem::create_bot_inferred(&bot_identity, inferred_req(), &inferred_allowed_policy)
            .unwrap();
    assert_eq!(inferred.capture_method(), MemoryCaptureMethod::BotInferred);
    assert_eq!(
        inferred.confirmation_status(),
        MemoryConfirmationStatus::Inferred
    );
    assert_eq!(inferred.author_principal_id(), bot_p.id());
}

#[test]
fn guards_reject_bot_confirmation_upgrade_and_private_to_shared_scope_promotion() {
    let owner = human("prn_human_owner", "Owner");
    let other_human = human("prn_human_peer", "Peer");
    let bot_p = bot_principal("prn_bot_analyst", "Analyst Bot");
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let bot_id = BotId::parse("bot_analyst").unwrap();

    let room = sample_room(&owner, vec![owner.id().clone(), other_human.id().clone()]);
    let room_ctx = RoomPolicyContext::new(room, rev(3));

    let bot_identity = bot_caller(&bot_p, "bot_analyst", &owner, &room_id, "run_201");
    let owner_identity = human_caller(&owner, PrincipalRole::Owner);
    let peer_identity = human_caller(&other_human, PrincipalRole::Member);

    let inferred_policy = RoomMemoryCapturePolicy::new(
        room_id.clone(),
        RoomKind::Persistent,
        MemoryCaptureMode::SuggestOnly,
        true,
        true,
        rev(3),
    )
    .unwrap();

    let inferred_user_bot = MemoryItem::create_bot_inferred(
        &bot_identity,
        BotInferredMemoryRequest {
            memory_id: MemoryId::parse("mem_inf_guard").unwrap(),
            owner_principal_id: owner.id().clone(),
            subject: "Alert window".to_owned(),
            content: "Prefers alerts after market close.".to_owned(),
            scope: MemoryScope::UserBot,
            room_id: None,
            bot_id: Some(bot_id.clone()),
            origin_evidence_ref: ResourceId::parse("evt_20").unwrap(),
            confidence: MemoryConfidence::new(0.65).unwrap(),
            policy_version: rev(3),
            created_at: 20_000,
            expires_at: None,
        },
        &inferred_policy,
    )
    .unwrap();

    // Bot cannot upgrade inferred -> confirmed.
    assert_eq!(
        inferred_user_bot.confirm_inferred(&bot_identity, rev(1), 21_000),
        Err(MemoryError::BotCannotUpgradeConfirmationStatus)
    );
    // Non-owner human cannot upgrade inferred -> confirmed.
    assert_eq!(
        inferred_user_bot.confirm_inferred(&peer_identity, rev(1), 21_000),
        Err(MemoryError::OwnerAuthorizationRequired)
    );
    // Owner can upgrade inferred -> confirmed.
    let confirmed = inferred_user_bot
        .confirm_inferred(&owner_identity, rev(1), 21_000)
        .unwrap();
    assert_eq!(
        confirmed.confirmation_status(),
        MemoryConfirmationStatus::Confirmed
    );
    assert_eq!(confirmed.revision(), rev(2));

    // Also create a user_private memory to test all four private -> shared promotions.
    let user_private = MemoryItem::create_explicit_save(
        &owner_identity,
        ExplicitMemorySaveRequest {
            memory_id: MemoryId::parse("mem_priv_guard").unwrap(),
            subject: "Private thesis".to_owned(),
            content: "Personal concentration ceiling is 10%.".to_owned(),
            scope: MemoryScope::UserPrivate,
            room_id: None,
            bot_id: None,
            visibility: None,
            origin_evidence_ref: None,
            confidence: MemoryConfidence::certain(),
            policy_version: rev(3),
            created_at: 20_000,
            expires_at: None,
        },
        None,
    )
    .unwrap();

    // Bot attempts: user_private -> room_shared, user_private -> room_bot,
    // user_bot -> room_shared, user_bot -> room_bot — all must fail closed!
    for (item, target_scope, target_bot) in [
        (&user_private, MemoryScope::RoomShared, None),
        (&user_private, MemoryScope::RoomBot, Some(bot_id.clone())),
        (&confirmed, MemoryScope::RoomShared, None),
        (&confirmed, MemoryScope::RoomBot, Some(bot_id.clone())),
    ] {
        assert!(item.scope().is_promotion_to_shared(target_scope));
        let res = item.promote_scope(
            &bot_identity,
            ScopePromotionRequest {
                target_scope,
                target_room_id: Some(room_id.clone()),
                target_bot_id: target_bot,
                target_visibility: None,
                expected_revision: item.revision(),
                policy_version: rev(3),
                updated_at: 22_000,
                target_room_context: Some(&room_ctx),
                target_room_capture_policy: Some(&inferred_policy),
            },
        );
        assert_eq!(
            res,
            Err(MemoryError::BotCannotPromoteScope {
                from: item.scope(),
                to: target_scope,
            })
        );
    }

    // Non-owner human cannot promote owner's private memory.
    assert_eq!(
        user_private.promote_scope(
            &peer_identity,
            ScopePromotionRequest {
                target_scope: MemoryScope::RoomShared,
                target_room_id: Some(room_id.clone()),
                target_bot_id: None,
                target_visibility: None,
                expected_revision: rev(1),
                policy_version: rev(3),
                updated_at: 22_000,
                target_room_context: Some(&room_ctx),
                target_room_capture_policy: Some(&inferred_policy),
            },
        ),
        Err(MemoryError::OwnerAuthorizationRequired)
    );

    // Promoting into a disabled temporary room is blocked even for the owner.
    let disabled_temp_policy =
        RoomMemoryCapturePolicy::default_for_temporary_room(room_id.clone(), rev(3)).unwrap();
    assert_eq!(
        user_private.promote_scope(
            &owner_identity,
            ScopePromotionRequest {
                target_scope: MemoryScope::RoomShared,
                target_room_id: Some(room_id.clone()),
                target_bot_id: None,
                target_visibility: None,
                expected_revision: rev(1),
                policy_version: rev(3),
                updated_at: 22_000,
                target_room_context: Some(&room_ctx),
                target_room_capture_policy: Some(&disabled_temp_policy),
            },
        ),
        Err(MemoryError::RoomCaptureDisabled {
            room_id: room_id.clone(),
        })
    );

    // Explicit owner authorization promotes user_private -> room_shared cleanly.
    let promoted = user_private
        .promote_scope(
            &owner_identity,
            ScopePromotionRequest {
                target_scope: MemoryScope::RoomShared,
                target_room_id: Some(room_id.clone()),
                target_bot_id: None,
                target_visibility: None,
                expected_revision: rev(1),
                policy_version: rev(3),
                updated_at: 22_000,
                target_room_context: Some(&room_ctx),
                target_room_capture_policy: Some(&inferred_policy),
            },
        )
        .unwrap();
    assert_eq!(promoted.scope(), MemoryScope::RoomShared);
    assert_eq!(promoted.room_id(), Some(&room_id));
    assert_eq!(promoted.bot_id(), None);
    assert_eq!(promoted.visibility(), MemoryVisibility::RoomShared);
    assert_eq!(promoted.revision(), rev(2));
}

#[test]
fn versioned_correction_forgetting_and_authorized_recall_citations_enforce_privacy() {
    let owner = human("prn_human_owner", "Owner");
    let peer = human("prn_human_peer", "Peer");
    let bot_a = bot_principal("prn_bot_a", "Bot A");
    let bot_b = bot_principal("prn_bot_b", "Bot B");
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let bot_a_id = BotId::parse("bot_a").unwrap();

    let room = sample_room(&owner, vec![owner.id().clone(), peer.id().clone()]);
    let room_ctx = RoomPolicyContext::new(room, rev(1)).with_allowed_bot(bot_a_id.clone());
    let capture_policy =
        RoomMemoryCapturePolicy::default_for_persistent_room(room_id.clone(), rev(1)).unwrap();

    let owner_id = human_caller(&owner, PrincipalRole::Owner);
    let peer_id = human_caller(&peer, PrincipalRole::Member);
    let bot_a_caller = bot_caller(&bot_a, "bot_a", &owner, &room_id, "run_301");
    let bot_b_caller = bot_caller(&bot_b, "bot_b", &owner, &room_id, "run_302");

    let policy_service = PolicyService::new(PolicyMode::Synthetic);
    let resolve = |identity: CallerIdentity| {
        policy_service
            .resolve_caller(CallerResolutionInput {
                authenticated_session: Some(identity),
                client_supplied_principal_ids: &[],
                surface: ProtectedSurface::Memory,
                operation: OperationKind::Read,
                policy_revision: rev(1),
                timestamp_epoch_ms: 30_000,
            })
            .unwrap()
            .0
    };

    let resolved_owner = resolve(owner_id.clone());
    let resolved_peer = resolve(peer_id);
    let resolved_bot_a = resolve(bot_a_caller.clone());
    let resolved_bot_b = resolve(bot_b_caller);

    // Owner saves a user_bot memory bound to bot_a.
    let v1 = MemoryItem::create_explicit_save(
        &owner_id,
        ExplicitMemorySaveRequest {
            memory_id: MemoryId::parse("mem_v1").unwrap(),
            subject: "Private salary note".to_owned(),
            content: "Confidential bonus target is 20%.".to_owned(),
            scope: MemoryScope::UserBot,
            room_id: None,
            bot_id: Some(bot_a_id),
            visibility: None,
            origin_evidence_ref: Some(ResourceId::parse("evt_30").unwrap()),
            confidence: MemoryConfidence::certain(),
            policy_version: rev(1),
            created_at: 10_000,
            expires_at: None,
        },
        None,
    )
    .unwrap();

    // Non-destructive correction creates version 2 linked via supersedes_memory_id.
    assert_eq!(
        v1.correct(
            &bot_a_caller,
            MemoryCorrectionRequest {
                new_memory_id: MemoryId::parse("mem_v2").unwrap(),
                expected_revision: rev(1),
                corrected_subject: None,
                corrected_content: "Bot rewrite".to_owned(),
                origin_evidence_ref: None,
                expires_at: None,
                policy_version: rev(1),
                corrected_at: 20_000,
            },
        ),
        Err(MemoryError::BotCannotCorrectMemory)
    );
    let (superseded_v1, v2) = v1
        .correct(
            &owner_id,
            MemoryCorrectionRequest {
                new_memory_id: MemoryId::parse("mem_v2").unwrap(),
                expected_revision: rev(1),
                corrected_subject: None,
                corrected_content: "Updated confidential bonus target is 25%.".to_owned(),
                origin_evidence_ref: None,
                expires_at: None,
                policy_version: rev(1),
                corrected_at: 20_000,
            },
        )
        .unwrap();
    assert_eq!(superseded_v1.status(), MemoryLifecycleStatus::Superseded);
    assert_eq!(
        superseded_v1.superseded_by_memory_id(),
        Some(v2.memory_id())
    );
    assert_eq!(v2.version(), MemoryVersion::new(2).unwrap());
    assert_eq!(v2.supersedes_memory_id(), Some(v1.memory_id()));

    let recall_ctx = MemoryRecallContext {
        room_context: Some(&room_ctx),
        room_capture_policy: Some(&capture_policy),
        policy_version: rev(1),
        now_epoch_ms: 30_000,
    };

    // Superseded v1 is denied for recall; active v2 is allowed for owner and bot_a,
    // denied for peer and bot_b.
    let rec_sup =
        authorize_memory_recall(&policy_service, &resolved_owner, &superseded_v1, recall_ctx);
    assert_eq!(rec_sup.outcome, PolicyOutcome::Deny);

    let rec_bot_a = authorize_memory_recall(&policy_service, &resolved_bot_a, &v2, recall_ctx);
    assert_eq!(rec_bot_a.outcome, PolicyOutcome::Allow);
    assert_eq!(rec_bot_a.memory_id, *v2.memory_id());
    assert_eq!(rec_bot_a.memory_version, MemoryVersion::new(2).unwrap());
    assert_eq!(
        rec_bot_a.consuming_bot_id,
        Some(BotId::parse("bot_a").unwrap())
    );
    assert_eq!(
        rec_bot_a.originating_execution,
        Some(BotRunId::parse("run_301").unwrap())
    );

    let rec_bot_b = authorize_memory_recall(&policy_service, &resolved_bot_b, &v2, recall_ctx);
    assert_eq!(rec_bot_b.outcome, PolicyOutcome::Deny);
    assert_eq!(
        rec_bot_b.denial_reason,
        Some(PolicyDenialReason::BotGrantRequired)
    );

    // Citations: authorized reader gets expandable details; restricted reader gets neutral placeholder.
    let cit_owner = project_memory_citation(
        &policy_service,
        &resolved_owner,
        &v2,
        MemoryCitationId::parse("cit_001").unwrap(),
        recall_ctx,
    );
    assert!(cit_owner.is_authorized());
    assert_eq!(cit_owner.display_label(), "Private salary note");

    let cit_peer = project_memory_citation(
        &policy_service,
        &resolved_peer,
        &v2,
        MemoryCitationId::parse("cit_002").unwrap(),
        recall_ctx,
    );
    assert!(!cit_peer.is_authorized());
    assert_eq!(cit_peer.display_label(), RESTRICTED_CITATION_LABEL);
    if let MemoryCitationProjection::Restricted {
        visibility,
        display_label,
        ..
    } = cit_peer
    {
        assert_eq!(visibility, MemoryVisibility::Restricted);
        assert!(!display_label.contains("salary"));
    } else {
        panic!("expected restricted citation for unauthorized peer");
    }

    // Forgetting immediately removes from recall even for the owner.
    let forgotten = v2.mark_forgotten(&owner_id, rev(1), 35_000).unwrap();
    assert_eq!(forgotten.status(), MemoryLifecycleStatus::Forgotten);
    assert_eq!(forgotten.visibility(), MemoryVisibility::Deleted);
    let rec_forgotten = authorize_memory_recall(
        &policy_service,
        &resolved_owner,
        &forgotten,
        MemoryRecallContext {
            now_epoch_ms: 36_000,
            ..recall_ctx
        },
    );
    assert_eq!(rec_forgotten.outcome, PolicyOutcome::Deny);
}

#[test]
fn restricted_visibility_missing_room_policy_and_suggestion_scope_overrides_fail_closed() {
    let owner = human("prn_human_owner", "Owner");
    let peer = human("prn_human_peer", "Peer");
    let outsider = human("prn_human_outsider", "Outsider");
    let bot_a = bot_principal("prn_bot_a", "Bot A");
    let room_id = RoomId::parse("rm_desk_alpha").unwrap();
    let bot_a_id = BotId::parse("bot_a").unwrap();

    let room = sample_room(&owner, vec![owner.id().clone(), peer.id().clone()]);
    let room_ctx = RoomPolicyContext::new(room, rev(1)).with_allowed_bot(bot_a_id.clone());
    let capture_policy =
        RoomMemoryCapturePolicy::default_for_persistent_room(room_id.clone(), rev(1)).unwrap();

    let owner_id = human_caller(&owner, PrincipalRole::Owner);
    let peer_id = human_caller(&peer, PrincipalRole::Member);
    let outsider_id = human_caller(&outsider, PrincipalRole::Member);
    let bot_a_caller = bot_caller(&bot_a, "bot_a", &owner, &room_id, "run_401");

    let policy_service = PolicyService::new(PolicyMode::Synthetic);
    let resolve = |identity: CallerIdentity| {
        policy_service
            .resolve_caller(CallerResolutionInput {
                authenticated_session: Some(identity),
                client_supplied_principal_ids: &[],
                surface: ProtectedSurface::Memory,
                operation: OperationKind::Read,
                policy_revision: rev(1),
                timestamp_epoch_ms: 40_000,
            })
            .unwrap()
            .0
    };
    let resolved_owner = resolve(owner_id.clone());
    let resolved_peer = resolve(peer_id);
    let resolved_bot_a = resolve(bot_a_caller.clone());

    // F1: Active RoomShared memory marked Restricted denies peers and bots and redacts citations.
    let restricted_room_mem = MemoryItem::create_explicit_save(
        &owner_id,
        ExplicitMemorySaveRequest {
            memory_id: MemoryId::parse("mem_restricted_room").unwrap(),
            subject: "Restricted desk note".to_owned(),
            content: "Sensitive executive compensation detail.".to_owned(),
            scope: MemoryScope::RoomShared,
            room_id: Some(room_id.clone()),
            bot_id: None,
            visibility: Some(MemoryVisibility::Restricted),
            origin_evidence_ref: None,
            confidence: MemoryConfidence::certain(),
            policy_version: rev(1),
            created_at: 10_000,
            expires_at: None,
        },
        Some(&capture_policy),
    )
    .unwrap();

    let ctx_with_policy = MemoryRecallContext {
        room_context: Some(&room_ctx),
        room_capture_policy: Some(&capture_policy),
        policy_version: rev(1),
        now_epoch_ms: 40_000,
    };
    assert_eq!(
        authorize_memory_recall(
            &policy_service,
            &resolved_owner,
            &restricted_room_mem,
            ctx_with_policy
        )
        .outcome,
        PolicyOutcome::Allow
    );
    assert_eq!(
        authorize_memory_recall(
            &policy_service,
            &resolved_peer,
            &restricted_room_mem,
            ctx_with_policy
        )
        .outcome,
        PolicyOutcome::Deny
    );
    assert_eq!(
        authorize_memory_recall(
            &policy_service,
            &resolved_bot_a,
            &restricted_room_mem,
            ctx_with_policy
        )
        .outcome,
        PolicyOutcome::Deny
    );
    let peer_cit = project_memory_citation(
        &policy_service,
        &resolved_peer,
        &restricted_room_mem,
        MemoryCitationId::parse("cit_restricted_1").unwrap(),
        ctx_with_policy,
    );
    assert!(!peer_cit.is_authorized());
    assert_eq!(peer_cit.display_label(), RESTRICTED_CITATION_LABEL);

    // F2: Room-scoped recall fails closed when room_capture_policy is None.
    let normal_room_mem = MemoryItem::create_explicit_save(
        &owner_id,
        ExplicitMemorySaveRequest {
            memory_id: MemoryId::parse("mem_normal_room").unwrap(),
            subject: "Desk benchmark".to_owned(),
            content: "Track quarterly earnings.".to_owned(),
            scope: MemoryScope::RoomShared,
            room_id: Some(room_id.clone()),
            bot_id: None,
            visibility: None,
            origin_evidence_ref: None,
            confidence: MemoryConfidence::certain(),
            policy_version: rev(1),
            created_at: 10_000,
            expires_at: None,
        },
        Some(&capture_policy),
    )
    .unwrap();
    let rec_missing_policy = authorize_memory_recall(
        &policy_service,
        &resolved_owner,
        &normal_room_mem,
        MemoryRecallContext {
            room_context: Some(&room_ctx),
            room_capture_policy: None,
            policy_version: rev(1),
            now_epoch_ms: 40_000,
        },
    );
    assert_eq!(rec_missing_policy.outcome, PolicyOutcome::Deny);
    assert_eq!(
        rec_missing_policy.denial_reason,
        Some(PolicyDenialReason::RoomMembershipDenied)
    );

    // F3: promote_scope requires target_room_context and rejects non-member owners.
    let outsider_priv = MemoryItem::create_explicit_save(
        &outsider_id,
        ExplicitMemorySaveRequest {
            memory_id: MemoryId::parse("mem_outsider_priv").unwrap(),
            subject: "Private note".to_owned(),
            content: "Outsider private fact.".to_owned(),
            scope: MemoryScope::UserPrivate,
            room_id: None,
            bot_id: None,
            visibility: None,
            origin_evidence_ref: None,
            confidence: MemoryConfidence::certain(),
            policy_version: rev(1),
            created_at: 10_000,
            expires_at: None,
        },
        None,
    )
    .unwrap();
    assert_eq!(
        outsider_priv.promote_scope(
            &outsider_id,
            ScopePromotionRequest {
                target_scope: MemoryScope::RoomShared,
                target_room_id: Some(room_id.clone()),
                target_bot_id: None,
                target_visibility: None,
                expected_revision: rev(1),
                policy_version: rev(1),
                updated_at: 20_000,
                target_room_context: None,
                target_room_capture_policy: Some(&capture_policy),
            },
        ),
        Err(MemoryError::RoomContextRequiredForRoomScope)
    );
    assert_eq!(
        outsider_priv.promote_scope(
            &outsider_id,
            ScopePromotionRequest {
                target_scope: MemoryScope::RoomShared,
                target_room_id: Some(room_id.clone()),
                target_bot_id: None,
                target_visibility: None,
                expected_revision: rev(1),
                policy_version: rev(1),
                updated_at: 20_000,
                target_room_context: Some(&room_ctx),
                target_room_capture_policy: Some(&capture_policy),
            },
        ),
        Err(MemoryError::OwnerNotRoomMember {
            owner: outsider.id().clone(),
            room_id: room_id.clone(),
        })
    );

    // F5: MemorySuggestion::accept with override_scope derives room/bot bindings from
    // suggestion context when override_room_id/override_bot_id are omitted (OpenAPI parity).
    let suggestion = MemorySuggestion::propose(
        &bot_a_caller,
        MemorySuggestionProposal {
            suggestion_id: MemorySuggestionId::parse("sug_override_1").unwrap(),
            owner_principal_id: owner.id().clone(),
            proposing_bot_display_name: "Bot A".to_owned(),
            origin_evidence_ref: ResourceId::parse("evt_40").unwrap(),
            proposed_subject: "Chart style".to_owned(),
            proposed_content: "Use log scale for multi-year charts.".to_owned(),
            proposed_scope: MemoryScope::UserPrivate,
            proposed_room_id: None,
            proposed_bot_id: None,
            confidence: MemoryConfidence::new(0.8).unwrap(),
            created_at: 10_000,
            expires_at: None,
        },
        &capture_policy,
    )
    .unwrap();
    assert_eq!(suggestion.source_room_id(), &room_id);
    assert_eq!(suggestion.room_id(), None);
    let (_accepted, room_bot_mem) = suggestion
        .accept(
            &owner_id,
            SuggestionAcceptanceRequest {
                memory_id: MemoryId::parse("mem_override_rb").unwrap(),
                expected_revision: rev(1),
                override_scope: Some(MemoryScope::RoomBot),
                override_room_id: None,
                override_bot_id: None,
                override_subject: None,
                override_content: None,
                expires_at: None,
                policy_version: rev(1),
                decided_at: 15_000,
            },
            Some(&capture_policy),
        )
        .unwrap();
    assert_eq!(room_bot_mem.scope(), MemoryScope::RoomBot);
    assert_eq!(room_bot_mem.room_id(), Some(&room_id));
    assert_eq!(room_bot_mem.bot_id(), Some(&bot_a_id));

    // F7: excluded_from_recall mismatch returns dedicated ExcludedLifecycleMismatch.
    let bad_excluded = MemoryItemSpec {
        memory_id: MemoryId::parse("mem_bad_excl").unwrap(),
        owner_principal_id: owner.id().clone(),
        subject: "Subject".to_owned(),
        content: "Content".to_owned(),
        scope: MemoryScope::UserPrivate,
        room_id: None,
        bot_id: None,
        visibility: MemoryVisibility::OwnerPrivate,
        author_principal_id: owner.id().clone(),
        origin_evidence_ref: None,
        capture_method: MemoryCaptureMethod::ExplicitUserSave,
        created_at: 10_000,
        updated_at: 10_000,
        expires_at: None,
        confidence: MemoryConfidence::certain(),
        confirmation_status: MemoryConfirmationStatus::Confirmed,
        status: MemoryLifecycleStatus::Active,
        excluded_from_recall: true,
        version: MemoryVersion::initial(),
        revision: rev(1),
        policy_version: rev(1),
        supersedes_memory_id: None,
        superseded_by_memory_id: None,
    };
    assert_eq!(
        MemoryItem::from_spec(bad_excluded),
        Err(MemoryError::ExcludedLifecycleMismatch {
            status: MemoryLifecycleStatus::Active,
            excluded_from_recall: true,
        })
    );
}
