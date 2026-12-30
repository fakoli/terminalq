//! Durable store TDD suite for room membership roles, identity-bound expiring
//! and revocable invitations, bot capability disclosures, participant removal
//! with atomic work cancellation, and history-boundary enforcement
//! (`terminalq-02-rooms:T205`).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::identity::{PrincipalId, PrincipalKind};
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::membership::{
    HistoryBoundaryMode, RoomAction, RoomInvitationStatus, RoomMembershipRole,
};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::RoomKind;
use terminalq_store::events::{EventStore, EventStoreError};
use terminalq_store::membership::{
    AcceptInvitationCommand, CreateInvitationCommand, MembershipStore, MembershipStoreError,
    RemoveMemberCommand, RevokeInvitationCommand, UpdateMemberCommand,
};
use terminalq_store::room_lifecycle::{
    ArchiveRoomCommand, CreateRoomCommand, RoomConflictCode, RoomLifecycleStore, RoomProfile,
};
use terminalq_store::startup;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct StoreFixture {
    pool: SqlitePool,
    lifecycle: RoomLifecycleStore,
    root: PathBuf,
}

impl Drop for StoreFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn open_fixture(label: &str) -> StoreFixture {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-store-membership-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create test root");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("open migrated sqlite store");

    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Desk Owner', '2026-01-10T09:00:00Z'),
             ('prn_viewer_human', 'human', 'Invited Reviewer', '2026-01-10T09:00:00Z'),
             ('prn_member_human', 'human', 'Peer Analyst', '2026-01-10T09:00:00Z'),
             ('prn_outsider_human', 'human', 'Unrelated Principal', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z'),
             ('prn_observer_bot', 'bot', 'OBSERVER', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed synthetic principals");

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    StoreFixture {
        pool,
        lifecycle,
        root,
    }
}

fn pid(value: &str) -> PrincipalId {
    PrincipalId::parse(value).expect("valid principal id")
}

fn idem(value: &str) -> IdempotencyKey {
    IdempotencyKey::parse(value).expect("valid idempotency key")
}

async fn create_test_room(
    lifecycle: &RoomLifecycleStore,
    title: &str,
    key: &str,
    now: &str,
) -> RoomId {
    let detail = lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: title.to_owned(),
            purpose: Some("Membership & boundary test room".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: Vec::new(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem(key),
            now: now.to_owned(),
        })
        .await
        .expect("create room");
    RoomId::parse(detail.room.room_id).expect("valid room id")
}

#[allow(clippy::too_many_arguments)]
async fn seed_message(
    pool: &SqlitePool,
    room_id: &RoomId,
    contribution_id: &str,
    room_seq: i64,
    order: i64,
    author_id: &str,
    body: &str,
    summary: &str,
    root_id: Option<&str>,
    parent_id: Option<&str>,
    addressed_json: &str,
    created_at: &str,
) {
    sqlx::query(
        "INSERT INTO room_messages ( \
             contribution_id, room_id, room_seq, message_order, revision, \
             author_principal_id, contribution_kind, title, body, summary, status, \
             root_contribution_id, parent_contribution_id, addressing_mode, \
             audience_json, addressed_principal_ids_json, created_at \
         ) VALUES (?, ?, ?, ?, 1, ?, 'message', '', ?, ?, 'filed', ?, ?, 'explicit_selection', '[]', ?, ?)",
    )
    .bind(contribution_id)
    .bind(room_id.as_str())
    .bind(room_seq)
    .bind(order)
    .bind(author_id)
    .bind(body)
    .bind(summary)
    .bind(root_id)
    .bind(parent_id)
    .bind(addressed_json)
    .bind(created_at)
    .execute(pool)
    .await
    .expect("seed room_messages row");
}

#[allow(clippy::too_many_arguments)]
async fn seed_search_doc(
    pool: &SqlitePool,
    room_id: &RoomId,
    hit_id: &str,
    kind: &str,
    entity_id: &str,
    room_seq: i64,
    author_id: Option<&str>,
    author_name: &str,
    title: &str,
    body: &str,
    created_at: &str,
) {
    sqlx::query(
        "INSERT INTO room_search_documents ( \
             hit_id, room_id, kind, entity_id, room_seq, author_principal_id, \
             author_display_name, title, body, created_at \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(hit_id)
    .bind(room_id.as_str())
    .bind(kind)
    .bind(entity_id)
    .bind(room_seq)
    .bind(author_id)
    .bind(author_name)
    .bind(title)
    .bind(body)
    .bind(created_at)
    .execute(pool)
    .await
    .expect("seed search doc");
}

#[tokio::test]
async fn d001_launch_flag_blocks_human_sharing_by_default_while_allowing_bot_invitations() {
    let fixture = open_fixture("d001_gate").await;
    let now = "2026-01-10T10:00:00Z";
    let room_id = create_test_room(&fixture.lifecycle, "Private Desk", "idem_room_d001", now).await;

    // Default store has D001 launch flag disabled.
    let default_store = MembershipStore::new(fixture.pool.clone());
    assert!(!default_store.shared_human_rooms_enabled());

    // 1. Human invitation fails closed with Forbidden when D001 flag is disabled.
    let human_err = default_store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_viewer_human"),
            invitee_kind: PrincipalKind::Human,
            room_role: RoomMembershipRole::Viewer,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: None,
            expected_roster_revision: None,
            idempotency_key: idem("idem_human_blocked_1"),
            now: now.to_owned(),
        })
        .await
        .expect_err("human sharing must fail closed while D001 flag is disabled");
    assert!(matches!(human_err, MembershipStoreError::Forbidden));

    // 2. Register bot metadata in v5 `bots` + `bot_versions` + `bot_room_grants` to verify
    //    bot disclosure surfaces exact operator, destination, requested capabilities and
    //    room-narrowed effective permissions.
    sqlx::raw_sql(
        "INSERT INTO bots (bot_id, principal_id, operator_principal_id, status, current_version, revision, created_at, updated_at)
         VALUES ('bot_quill', 'prn_quill_bot', 'prn_owner_human', 'active', 1, 1, '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z');
         INSERT INTO bot_versions (
             bot_id, version, operator_principal_id, display_name, role, instructions,
             instructions_summary, instructions_digest, harness_id, model_provider_alias,
             model_id, declared_capabilities_json, required_tools_json,
             supported_output_types_json, processing_policy_json, default_destination_kind,
             paid_api_disabled_in_v1, created_at
         ) VALUES (
             'bot_quill', 1, 'prn_owner_human', 'QUILL', 'Earnings specialist',
             'Compare filings calmly.', 'Filings specialist',
             '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
             'synthetic_harness', 'local_synthetic', 'synth-v1',
             '[\"room.read\",\"room.dispatch\",\"handoff.request\"]',
             '[]', '[\"dispatch\"]',
             '{\"destination_label\":\"local-loopback-quill-engine\"}',
             'local', 1, '2026-01-10T09:00:00Z'
         );",
    )
    .execute(&fixture.pool)
    .await
    .expect("seed registered bot");

    // Bot invitation without confirm_bot_disclosure fails validation.
    let unconfirmed_err = default_store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_quill_bot"),
            invitee_kind: PrincipalKind::Bot,
            room_role: RoomMembershipRole::Member,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(12),
            confirm_bot_disclosure: Some(false),
            expected_roster_revision: None,
            idempotency_key: idem("idem_bot_unconfirmed"),
            now: now.to_owned(),
        })
        .await
        .expect_err("bot invitation must require owner confirmation");
    assert!(matches!(
        unconfirmed_err,
        MembershipStoreError::Validation(_)
    ));

    // Bot invitation as Owner fails validation (bots can never be owners).
    let owner_role_err = default_store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_quill_bot"),
            invitee_kind: PrincipalKind::Bot,
            room_role: RoomMembershipRole::Owner,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(12),
            confirm_bot_disclosure: Some(true),
            expected_roster_revision: None,
            idempotency_key: idem("idem_bot_owner_role"),
            now: now.to_owned(),
        })
        .await
        .expect_err("bots cannot be invited as owner");
    assert!(matches!(
        owner_role_err,
        MembershipStoreError::Validation(_)
    ));

    // Confirmed bot invitation succeeds even while human sharing is disabled.
    let bot_inv = default_store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_quill_bot"),
            invitee_kind: PrincipalKind::Bot,
            room_role: RoomMembershipRole::Member,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(12),
            confirm_bot_disclosure: Some(true),
            expected_roster_revision: None,
            idempotency_key: idem("idem_bot_confirmed_1"),
            now: now.to_owned(),
        })
        .await
        .expect("create confirmed bot invitation");

    assert_eq!(bot_inv.invitee_kind, "bot");
    assert!(bot_inv.owner_confirmed_disclosure);
    let disclosure = bot_inv
        .bot_disclosure
        .as_ref()
        .expect("bot disclosure must be populated");
    assert_eq!(disclosure.operator_name, "Demo Owner");
    assert_eq!(
        disclosure.processing_destination,
        "local-loopback-quill-engine"
    );
    assert_eq!(
        disclosure.requested_capabilities,
        vec!["room.read", "room.dispatch", "handoff.request"]
    );
    assert_eq!(
        disclosure.effective_permissions,
        vec!["room.read", "room.dispatch", "handoff.request"]
    );
    assert!(!disclosure.personal_resource_access_granted);
    assert!(!disclosure.private_publish_permission_granted);

    // Pre-join preview by bot shows full disclosure and can_accept=true;
    // outsider preview fails closed with Forbidden.
    let inv_id = terminalq_domain::membership::InvitationId::parse(&bot_inv.invitation_id)
        .expect("valid inv id");
    let outsider_err = default_store
        .get_invitation_preview(&pid("prn_outsider_human"), &inv_id, now)
        .await
        .expect_err("outsider must not inspect invitation");
    assert!(matches!(outsider_err, MembershipStoreError::Forbidden));

    let bot_preview = default_store
        .get_invitation_preview(&pid("prn_quill_bot"), &inv_id, now)
        .await
        .expect("bot preview");
    assert!(bot_preview.can_accept);
    assert!(!bot_preview.personal_resource_access_granted);
    assert!(!bot_preview.private_publish_permission_granted);
    assert_eq!(
        bot_preview.invitation.bot_disclosure,
        bot_inv.bot_disclosure
    );

    // Bot accepts its invitation and joins as member; attempting to initiate a turn fails (R003).
    let accepted = default_store
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: inv_id,
            actor_principal_id: pid("prn_quill_bot"),
            confirm_role_and_boundary: true,
            invitation_code: Some(bot_inv.invitation_code.clone()),
            idempotency_key: idem("idem_bot_accept_1"),
            now: "2026-01-10T10:05:00Z".to_owned(),
        })
        .await
        .expect("bot accepts invitation");
    assert_eq!(accepted.member.room_role, "member");
    assert_eq!(accepted.member.kind, "bot");

    // Bot can post dispatches, but cannot initiate human turns or manage membership.
    default_store
        .authorize_action(
            &pid("prn_quill_bot"),
            &room_id,
            RoomAction::PostMessage,
            "2026-01-10T10:06:00Z",
        )
        .await
        .expect("bot member may post");
    let bot_turn_err = default_store
        .authorize_action(
            &pid("prn_quill_bot"),
            &room_id,
            RoomAction::InitiateTurn,
            "2026-01-10T10:06:00Z",
        )
        .await
        .expect_err("bot cannot initiate human turn");
    assert!(matches!(bot_turn_err, MembershipStoreError::Forbidden));

    // Viewer bot invitation narrows effective permissions to read-only (no room.dispatch).
    let viewer_bot_inv = default_store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_observer_bot"),
            invitee_kind: PrincipalKind::Bot,
            room_role: RoomMembershipRole::Viewer,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(6),
            confirm_bot_disclosure: Some(true),
            expected_roster_revision: None,
            idempotency_key: idem("idem_viewer_bot_1"),
            now: "2026-01-10T10:07:00Z".to_owned(),
        })
        .await
        .expect("create viewer bot invitation");
    let viewer_disc = viewer_bot_inv
        .bot_disclosure
        .expect("viewer bot disclosure");
    assert_eq!(viewer_disc.effective_permissions, vec!["room.read"]);
}

#[tokio::test]
async fn expired_and_revoked_invitations_fail_closed_with_invitation_unavailable() {
    let fixture = open_fixture("expiry_revoke").await;
    let now = "2026-01-10T10:00:00Z";
    let room_id = create_test_room(&fixture.lifecycle, "Boundary Desk", "idem_room_exp", now).await;
    let store = MembershipStore::new(fixture.pool.clone()).with_shared_human_rooms_enabled(true);

    // 1. Create invitation with 1h expiry and advance past expiry.
    let exp_inv = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_viewer_human"),
            invitee_kind: PrincipalKind::Human,
            room_role: RoomMembershipRole::Viewer,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(1),
            confirm_bot_disclosure: None,
            expected_roster_revision: None,
            idempotency_key: idem("idem_exp_inv_1"),
            now: now.to_owned(),
        })
        .await
        .expect("create expiring invitation");
    let exp_inv_id = terminalq_domain::membership::InvitationId::parse(&exp_inv.invitation_id)
        .expect("valid inv id");

    // Preview after expiry reports status=expired and can_accept=false.
    let after_expiry = "2026-01-10T11:00:01Z";
    let preview = store
        .get_invitation_preview(&pid("prn_viewer_human"), &exp_inv_id, after_expiry)
        .await
        .expect("preview expired invitation");
    assert_eq!(preview.invitation.status, "expired");
    assert!(!preview.can_accept);
    assert!(preview.unavailable_reason.is_some());

    // Accepting expired invitation fails closed with InvitationUnavailable.
    let accept_err = store
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: exp_inv_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            confirm_role_and_boundary: true,
            invitation_code: Some(exp_inv.invitation_code.clone()),
            idempotency_key: idem("idem_exp_accept_1"),
            now: after_expiry.to_owned(),
        })
        .await
        .expect_err("expired invitation must fail closed");
    assert!(matches!(
        accept_err,
        MembershipStoreError::Conflict {
            code: RoomConflictCode::InvitationUnavailable
        }
    ));

    // Zero membership or context access granted.
    let read_err = store
        .list_members(&pid("prn_viewer_human"), &room_id, after_expiry)
        .await
        .expect_err("expired invitee must have zero room access");
    assert!(matches!(read_err, MembershipStoreError::Forbidden));

    // 2. Create a second invitation and revoke it before acceptance.
    let rev_inv = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_viewer_human"),
            invitee_kind: PrincipalKind::Human,
            room_role: RoomMembershipRole::Viewer,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: None,
            expected_roster_revision: None,
            idempotency_key: idem("idem_rev_inv_1"),
            now: "2026-01-10T11:05:00Z".to_owned(),
        })
        .await
        .expect("create revocable invitation");
    let rev_inv_id = terminalq_domain::membership::InvitationId::parse(&rev_inv.invitation_id)
        .expect("valid inv id");

    let revoked = store
        .revoke_invitation(RevokeInvitationCommand {
            room_id: room_id.clone(),
            invitation_id: rev_inv_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            reason: Some("Scope changed".to_owned()),
            expected_roster_revision: None,
            idempotency_key: idem("idem_rev_act_1"),
            now: "2026-01-10T11:06:00Z".to_owned(),
        })
        .await
        .expect("revoke invitation");
    assert_eq!(revoked.status, "revoked");
    assert_eq!(revoked.revision, 2);

    // Accepting revoked invitation fails closed with InvitationUnavailable.
    let rev_accept_err = store
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: rev_inv_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            confirm_role_and_boundary: true,
            invitation_code: Some(rev_inv.invitation_code.clone()),
            idempotency_key: idem("idem_rev_accept_1"),
            now: "2026-01-10T11:07:00Z".to_owned(),
        })
        .await
        .expect_err("revoked invitation must fail closed");
    assert!(matches!(
        rev_accept_err,
        MembershipStoreError::Conflict {
            code: RoomConflictCode::InvitationUnavailable
        }
    ));

    // Still zero membership or context access.
    let msg_err = store
        .list_visible_messages(&pid("prn_viewer_human"), &room_id, "2026-01-10T11:08:00Z")
        .await
        .expect_err("revoked invitee must not read messages");
    assert!(matches!(msg_err, MembershipStoreError::Forbidden));

    // List invitations with status filter accurately reflects expired vs revoked.
    let revoked_list = store
        .list_invitations(
            &pid("prn_owner_human"),
            &room_id,
            Some(RoomInvitationStatus::Revoked),
            "2026-01-10T11:08:00Z",
        )
        .await
        .expect("list revoked invitations");
    assert_eq!(revoked_list.invitations.len(), 1);
    assert_eq!(
        revoked_list.invitations[0].invitation_id,
        rev_inv.invitation_id
    );
}

#[tokio::test]
async fn future_only_viewer_excludes_prior_content_omits_restricted_parents_and_blocks_writes() {
    let fixture = open_fixture("history_boundary").await;
    let t0 = "2026-01-10T10:00:00Z";
    let room_id = create_test_room(&fixture.lifecycle, "Research Desk", "idem_room_hist", t0).await;
    let store = MembershipStore::new(fixture.pool.clone()).with_shared_human_rooms_enabled(true);

    // Seed a private personal resource owned by the room owner (never shared by joining).
    sqlx::query(
        "INSERT INTO resources (id, owner_principal_id, room_id, created_at) \
         VALUES ('res_owner_portfolio_private', 'prn_owner_human', NULL, ?)",
    )
    .bind(t0)
    .execute(&fixture.pool)
    .await
    .expect("seed personal resource");

    // Seed pre-join messages and an artifact at sequences 1..=3.
    seed_message(
        &fixture.pool,
        &room_id,
        "ctb_early_root",
        2,
        1,
        "prn_owner_human",
        "Confidential pre-join thesis [citation: filing-10k-q3]",
        "Pre-join thesis with citation",
        None,
        None,
        "[\"prn_viewer_human\"]",
        "2026-01-10T10:01:00Z",
    )
    .await;
    seed_search_doc(
        &fixture.pool,
        &room_id,
        "hit_early_msg",
        "message",
        "ctb_early_root",
        2,
        Some("prn_owner_human"),
        "Desk Owner",
        "Early Thesis",
        "Confidential pre-join thesis [citation: filing-10k-q3]",
        "2026-01-10T10:01:00Z",
    )
    .await;
    seed_search_doc(
        &fixture.pool,
        &room_id,
        "hit_early_artifact",
        "artifact",
        "art_early_brief",
        3,
        Some("prn_owner_human"),
        "Desk Owner",
        "Prior Confidential Briefing",
        "Pre-join briefing body",
        "2026-01-10T10:02:00Z",
    )
    .await;

    // Invite human viewer AND bot member with default future_only visibility.
    let viewer_inv = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_viewer_human"),
            invitee_kind: PrincipalKind::Human,
            room_role: RoomMembershipRole::Viewer,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: None,
            expected_roster_revision: None,
            idempotency_key: idem("idem_hist_viewer_inv"),
            now: "2026-01-10T10:05:00Z".to_owned(),
        })
        .await
        .expect("create future-only viewer invitation");
    assert_eq!(viewer_inv.history_boundary.mode, "future_only");
    assert!(viewer_inv.history_boundary.visible_from_seq > 3);

    let viewer_inv_id =
        terminalq_domain::membership::InvitationId::parse(&viewer_inv.invitation_id)
            .expect("valid inv id");
    let accepted_viewer = store
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: viewer_inv_id,
            actor_principal_id: pid("prn_viewer_human"),
            confirm_role_and_boundary: true,
            invitation_code: Some(viewer_inv.invitation_code),
            idempotency_key: idem("idem_hist_viewer_acc"),
            now: "2026-01-10T10:06:00Z".to_owned(),
        })
        .await
        .expect("viewer accepts future-only invitation");
    let viewer_floor = accepted_viewer.member.history_visible_from_seq;
    assert!(viewer_floor > 3);

    // Also invite a bot with future-only visibility to test bounded bot inputs.
    let bot_inv = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_vigil_bot"),
            invitee_kind: PrincipalKind::Bot,
            room_role: RoomMembershipRole::Member,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: Some(true),
            expected_roster_revision: None,
            idempotency_key: idem("idem_hist_bot_inv"),
            now: "2026-01-10T10:07:00Z".to_owned(),
        })
        .await
        .expect("create future-only bot invitation");
    let bot_inv_id =
        terminalq_domain::membership::InvitationId::parse(&bot_inv.invitation_id).expect("id");
    let accepted_bot = store
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: bot_inv_id,
            actor_principal_id: pid("prn_vigil_bot"),
            confirm_role_and_boundary: true,
            invitation_code: Some(bot_inv.invitation_code),
            idempotency_key: idem("idem_hist_bot_acc"),
            now: "2026-01-10T10:08:00Z".to_owned(),
        })
        .await
        .expect("bot accepts future-only invitation");
    let bot_floor = accepted_bot.member.history_visible_from_seq;

    // Immediately after joining: viewer sees 0 messages, 0 search docs, 0 artifacts, 0 unreads.
    let now_before_post = "2026-01-10T10:09:00Z";
    assert!(
        store
            .list_visible_messages(&pid("prn_viewer_human"), &room_id, now_before_post)
            .await
            .expect("list viewer messages")
            .is_empty()
    );
    assert!(
        store
            .list_visible_search_documents(
                &pid("prn_viewer_human"),
                &room_id,
                None,
                now_before_post
            )
            .await
            .expect("list viewer search docs")
            .is_empty()
    );
    let initial_unreads = store
        .compute_bounded_unread_counts(&pid("prn_viewer_human"), &room_id, now_before_post)
        .await
        .expect("compute viewer unreads");
    assert_eq!(initial_unreads.unread_replies, 0);
    assert_eq!(initial_unreads.unread_mentions, 0);
    assert_eq!(initial_unreads.unread_approvals, 0);

    // Post a new message AFTER both joined that replies to the pre-join `ctb_early_root`,
    // plus a post-join artifact.
    let post_seq = bot_floor.max(viewer_floor) as i64 + 2;
    seed_message(
        &fixture.pool,
        &room_id,
        "ctb_post_reply",
        post_seq,
        2,
        "prn_owner_human",
        "Public follow-up after viewer joined",
        "Post-join follow-up",
        Some("ctb_early_root"),
        Some("ctb_early_root"),
        "[\"prn_viewer_human\"]",
        "2026-01-10T10:10:00Z",
    )
    .await;
    seed_search_doc(
        &fixture.pool,
        &room_id,
        "hit_post_artifact",
        "artifact",
        "art_post_brief",
        post_seq + 1,
        Some("prn_owner_human"),
        "Desk Owner",
        "Post-Join Briefing",
        "Visible briefing content",
        "2026-01-10T10:11:00Z",
    )
    .await;

    let now_after_post = "2026-01-10T10:12:00Z";

    // Viewer sees ONLY the post-join reply, and its restricted parent omits author & excerpt!
    let viewer_msgs = store
        .list_visible_messages(&pid("prn_viewer_human"), &room_id, now_after_post)
        .await
        .expect("viewer visible messages");
    assert_eq!(viewer_msgs.len(), 1);
    assert_eq!(viewer_msgs[0].contribution_id, "ctb_post_reply");
    let parent_summary = viewer_msgs[0]
        .parent_summary
        .as_ref()
        .expect("parent summary");
    assert_eq!(parent_summary.contribution_id, "ctb_early_root");
    assert!(parent_summary.restricted_by_history_boundary);
    assert!(parent_summary.author.is_none());
    assert!(parent_summary.excerpt.is_none());

    // Owner (visible_from_seq = 0) sees BOTH messages AND full parent excerpt/author!
    let owner_msgs = store
        .list_visible_messages(&pid("prn_owner_human"), &room_id, now_after_post)
        .await
        .expect("owner visible messages");
    assert_eq!(owner_msgs.len(), 2);
    let owner_parent = owner_msgs[1]
        .parent_summary
        .as_ref()
        .expect("owner parent summary");
    assert!(!owner_parent.restricted_by_history_boundary);
    assert!(owner_parent.author.is_some());
    assert!(
        owner_parent
            .excerpt
            .as_deref()
            .unwrap_or("")
            .contains("Pre-join thesis")
    );

    // Search documents & artifacts exclude pre-join hits and include post-join artifact.
    let viewer_artifacts = store
        .list_visible_search_documents(
            &pid("prn_viewer_human"),
            &room_id,
            Some("artifact"),
            now_after_post,
        )
        .await
        .expect("viewer artifacts");
    assert_eq!(viewer_artifacts.len(), 1);
    assert_eq!(viewer_artifacts[0].entity_id, "art_post_brief");

    // Unread counts reflect ONLY the post-join message/mention.
    let post_unreads = store
        .compute_bounded_unread_counts(&pid("prn_viewer_human"), &room_id, now_after_post)
        .await
        .expect("viewer post-join unreads");
    assert_eq!(post_unreads.unread_replies, 1);
    assert_eq!(post_unreads.unread_mentions, 1);
    assert_eq!(post_unreads.unread_approvals, 0);

    // Bounded bot context also excludes pre-join messages/artifacts & omits restricted parent!
    let bot_ctx = store
        .assemble_bounded_bot_context(
            &pid("prn_vigil_bot"),
            &room_id,
            (post_seq + 1) as u64,
            now_after_post,
        )
        .await
        .expect("assemble bounded bot context");
    assert_eq!(bot_ctx.messages.len(), 1);
    assert_eq!(bot_ctx.messages[0].contribution_id, "ctb_post_reply");
    assert!(
        bot_ctx.messages[0]
            .parent_summary
            .as_ref()
            .expect("bot parent")
            .restricted_by_history_boundary
    );
    assert_eq!(bot_ctx.artifacts.len(), 1);
    assert_eq!(bot_ctx.artifacts[0].entity_id, "art_post_brief");
    assert!(!bot_ctx.personal_resource_access_granted);
    assert!(!bot_ctx.private_publish_permission_granted);

    // Replay events exclude events below viewer's boundary.
    let replay_events = store
        .list_visible_replay_events(&pid("prn_viewer_human"), &room_id, 0, now_after_post)
        .await
        .expect("bounded replay events");
    assert!(replay_events.iter().all(|evt| evt.room_seq >= viewer_floor));

    // Viewer cannot post messages or initiate turns; joining grants zero personal resource access.
    for denied_action in [
        RoomAction::PostMessage,
        RoomAction::InitiateTurn,
        RoomAction::ManageMembership,
        RoomAction::ManagePolicy,
    ] {
        let err = store
            .authorize_action(
                &pid("prn_viewer_human"),
                &room_id,
                denied_action,
                now_after_post,
            )
            .await
            .expect_err("viewer must be denied write/admin actions");
        assert!(matches!(err, MembershipStoreError::Forbidden));
    }
    assert!(
        !store
            .can_access_personal_resource(&pid("prn_viewer_human"), "res_owner_portfolio_private")
            .await
            .expect("check personal resource")
    );
    assert!(
        store
            .can_access_personal_resource(&pid("prn_owner_human"), "res_owner_portfolio_private")
            .await
            .expect("owner retains personal resource")
    );

    // Explicit-range invitation grants history from explicit sequence 2 onward.
    let range_inv = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_member_human"),
            invitee_kind: PrincipalKind::Human,
            room_role: RoomMembershipRole::Member,
            history_mode: HistoryBoundaryMode::ExplicitRange,
            history_visible_from_seq: Some(2),
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: None,
            expected_roster_revision: None,
            idempotency_key: idem("idem_explicit_range_inv"),
            now: now_after_post.to_owned(),
        })
        .await
        .expect("create explicit-range invitation");
    assert_eq!(range_inv.history_boundary.mode, "explicit_range");
    assert_eq!(range_inv.history_boundary.visible_from_seq, 2);

    let range_inv_id =
        terminalq_domain::membership::InvitationId::parse(&range_inv.invitation_id).expect("id");
    store
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: range_inv_id,
            actor_principal_id: pid("prn_member_human"),
            confirm_role_and_boundary: true,
            invitation_code: Some(range_inv.invitation_code),
            idempotency_key: idem("idem_explicit_range_acc"),
            now: "2026-01-10T10:13:00Z".to_owned(),
        })
        .await
        .expect("member accepts explicit-range invitation");

    let member_msgs = store
        .list_visible_messages(&pid("prn_member_human"), &room_id, "2026-01-10T10:14:00Z")
        .await
        .expect("member sees explicit range messages");
    assert_eq!(member_msgs.len(), 2);
}

#[tokio::test]
async fn participant_removal_cancels_work_denies_reads_commits_event_and_preserves_authorship() {
    let fixture = open_fixture("removal").await;
    let t0 = "2026-01-10T10:00:00Z";
    let room_id =
        create_test_room(&fixture.lifecycle, "Active Ops Desk", "idem_room_rem", t0).await;
    let store = MembershipStore::new(fixture.pool.clone()).with_shared_human_rooms_enabled(true);

    // Admit human member and bot member via invitations.
    let human_inv = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_member_human"),
            invitee_kind: PrincipalKind::Human,
            room_role: RoomMembershipRole::Member,
            history_mode: HistoryBoundaryMode::ExplicitRange,
            history_visible_from_seq: Some(0),
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: None,
            expected_roster_revision: None,
            idempotency_key: idem("idem_rem_human_inv"),
            now: "2026-01-10T10:01:00Z".to_owned(),
        })
        .await
        .expect("invite human");
    let human_inv_id =
        terminalq_domain::membership::InvitationId::parse(&human_inv.invitation_id).expect("id");
    store
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: human_inv_id,
            actor_principal_id: pid("prn_member_human"),
            confirm_role_and_boundary: true,
            invitation_code: Some(human_inv.invitation_code),
            idempotency_key: idem("idem_rem_human_acc"),
            now: "2026-01-10T10:02:00Z".to_owned(),
        })
        .await
        .expect("accept human");

    let bot_inv = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_quill_bot"),
            invitee_kind: PrincipalKind::Bot,
            room_role: RoomMembershipRole::Member,
            history_mode: HistoryBoundaryMode::ExplicitRange,
            history_visible_from_seq: Some(0),
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: Some(true),
            expected_roster_revision: None,
            idempotency_key: idem("idem_rem_bot_inv"),
            now: "2026-01-10T10:03:00Z".to_owned(),
        })
        .await
        .expect("invite bot");
    let bot_inv_id =
        terminalq_domain::membership::InvitationId::parse(&bot_inv.invitation_id).expect("id");
    store
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: bot_inv_id,
            actor_principal_id: pid("prn_quill_bot"),
            confirm_role_and_boundary: true,
            invitation_code: Some(bot_inv.invitation_code),
            idempotency_key: idem("idem_rem_bot_acc"),
            now: "2026-01-10T10:04:00Z".to_owned(),
        })
        .await
        .expect("accept bot");

    // Seed historical messages authored by the human member and the bot, plus active turns & runs.
    seed_message(
        &fixture.pool,
        &room_id,
        "ctb_human_trigger",
        10,
        1,
        "prn_member_human",
        "Analyze sector concentration",
        "Sector question",
        None,
        None,
        "[\"prn_quill_bot\"]",
        "2026-01-10T10:05:00Z",
    )
    .await;
    seed_message(
        &fixture.pool,
        &room_id,
        "ctb_bot_prior",
        11,
        2,
        "prn_quill_bot",
        "Prior committed dispatch from QUILL",
        "Prior QUILL dispatch",
        Some("ctb_human_trigger"),
        Some("ctb_human_trigger"),
        "[]",
        "2026-01-10T10:06:00Z",
    )
    .await;

    // Seed an active turn initiated by `prn_member_human` with a running bot run,
    // plus a second queued turn initiated by the owner targeting `prn_quill_bot`.
    sqlx::query(
        "INSERT INTO room_turns ( \
             turn_id, room_id, revision, initiator_principal_id, trigger_contribution_id, \
             root_contribution_id, status, input_cutoff_seq, policy_revision, roster_revision, \
             planned_bot_principal_ids_json, max_bot_replies, max_handoff_hops, max_runs, \
             max_tool_calls, token_budget, run_timeout_seconds, created_at, updated_at \
         ) VALUES \
             ('trn_by_member', ?, 1, 'prn_member_human', 'ctb_human_trigger', 'ctb_human_trigger', \
              'running', 10, 0, 2, '[\"prn_quill_bot\"]', 3, 2, 6, 16, 32000, 60, \
              '2026-01-10T10:07:00Z', '2026-01-10T10:07:00Z'), \
             ('trn_for_quill', ?, 1, 'prn_owner_human', 'ctb_human_trigger', 'ctb_human_trigger', \
              'queued', 11, 0, 2, '[\"prn_quill_bot\"]', 3, 2, 6, 16, 32000, 60, \
              '2026-01-10T10:08:00Z', '2026-01-10T10:08:00Z')",
    )
    .bind(room_id.as_str())
    .bind(room_id.as_str())
    .execute(&fixture.pool)
    .await
    .expect("seed active turns");

    sqlx::query(
        "INSERT INTO room_bot_runs ( \
             run_id, turn_id, room_id, bot_principal_id, status, revision, \
             execution_generation, queue_position, hop_depth, input_cutoff_seq, created_at \
         ) VALUES \
             ('run_for_member_turn', 'trn_by_member', ?, 'prn_quill_bot', 'running', 1, 1, NULL, 0, 10, '2026-01-10T10:07:01Z'), \
             ('run_queued_quill', 'trn_for_quill', ?, 'prn_quill_bot', 'queued', 1, 1, 1, 0, 11, '2026-01-10T10:08:01Z')",
    )
    .bind(room_id.as_str())
    .bind(room_id.as_str())
    .execute(&fixture.pool)
    .await
    .expect("seed active runs");

    // 1. Remove `prn_member_human`: cancels `trn_by_member` and `run_for_member_turn`,
    //    leaves `trn_for_quill` / `run_queued_quill` untouched.
    let human_rem = store
        .remove_member(RemoveMemberCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_member_human"),
            expected_roster_revision: Some(2),
            now: "2026-01-10T10:10:00Z".to_owned(),
        })
        .await
        .expect("remove human member");
    assert!(human_rem.removed);
    assert!(human_rem.authorship_retained);
    assert_eq!(human_rem.cancelled_turn_ids, vec!["trn_by_member"]);
    assert_eq!(human_rem.cancelled_run_ids, vec!["run_for_member_turn"]);

    // Verify execution_generation incremented to fence late adapter outputs.
    let (run_status, run_gen): (String, i64) = sqlx::query_as(
        "SELECT status, execution_generation FROM room_bot_runs WHERE run_id = 'run_for_member_turn'",
    )
    .fetch_one(&fixture.pool)
    .await
    .expect("read cancelled run");
    assert_eq!(run_status, "cancelled");
    assert_eq!(run_gen, 2);

    // Removed human is denied subsequent reads AND EventStore/SSE room authorization!
    let denied_read = store
        .list_members(&pid("prn_member_human"), &room_id, "2026-01-10T10:11:00Z")
        .await
        .expect_err("removed participant must be denied reads");
    assert!(matches!(denied_read, MembershipStoreError::Forbidden));

    let event_store = EventStore::new(fixture.pool.clone());
    let sse_auth_err = event_store
        .authorize_room(&pid("prn_member_human"), &room_id)
        .await
        .expect_err("removed participant must be denied SSE authorization");
    assert!(matches!(sse_auth_err, EventStoreError::Unauthorized));

    // 2. Remove `prn_quill_bot`: cancels queued `trn_for_quill` and `run_queued_quill`.
    let bot_rem = store
        .remove_member(RemoveMemberCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_quill_bot"),
            expected_roster_revision: Some(human_rem.roster_revision),
            now: "2026-01-10T10:12:00Z".to_owned(),
        })
        .await
        .expect("remove bot member");
    assert!(bot_rem.removed);
    assert!(bot_rem.authorship_retained);
    assert_eq!(bot_rem.cancelled_turn_ids, vec!["trn_for_quill"]);
    assert_eq!(bot_rem.cancelled_run_ids, vec!["run_queued_quill"]);

    // Verify durable `member.removed` events committed for both participants.
    let removed_events: Vec<(String, String)> = sqlx::query_as(
        "SELECT event_type, payload_json FROM durable_events \
         WHERE room_id = ? AND event_type = 'member.removed' \
         ORDER BY room_sequence ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(&fixture.pool)
    .await
    .expect("read member.removed events");
    assert_eq!(removed_events.len(), 2);
    let p0: serde_json::Value = serde_json::from_str(&removed_events[0].1).expect("json");
    let p1: serde_json::Value = serde_json::from_str(&removed_events[1].1).expect("json");
    assert_eq!(p0["principal_id"], "prn_member_human");
    assert_eq!(p0["authorship_retained"], true);
    assert_eq!(p0["cancelled_run_count"], 1);
    assert_eq!(p1["principal_id"], "prn_quill_bot");
    assert_eq!(p1["authorship_retained"], true);
    assert_eq!(p1["cancelled_run_count"], 1);

    // Historical authorship on all prior committed messages is completely preserved!
    let owner_msgs = store
        .list_visible_messages(&pid("prn_owner_human"), &room_id, "2026-01-10T10:13:00Z")
        .await
        .expect("owner reads historical messages");
    assert_eq!(owner_msgs.len(), 2);
    assert_eq!(owner_msgs[0].author.principal_id, "prn_member_human");
    assert_eq!(owner_msgs[0].author.display_name, "Peer Analyst");
    assert_eq!(owner_msgs[1].author.principal_id, "prn_quill_bot");
    assert_eq!(owner_msgs[1].author.display_name, "QUILL");

    // Removing the same member a second time is idempotent (`removed: false`).
    let second_rem = store
        .remove_member(RemoveMemberCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_quill_bot"),
            expected_roster_revision: None,
            now: "2026-01-10T10:14:00Z".to_owned(),
        })
        .await
        .expect("idempotent second removal");
    assert!(!second_rem.removed);
    assert!(second_rem.cancelled_turn_ids.is_empty());
    assert!(second_rem.cancelled_run_ids.is_empty());
}

#[tokio::test]
async fn multi_room_membership_update_idempotency_and_archived_readonly_invariants() {
    let fixture = open_fixture("multi_room").await;
    let t0 = "2026-01-10T10:00:00Z";
    let room_a = create_test_room(&fixture.lifecycle, "Room Alpha", "idem_room_a", t0).await;
    let room_b = create_test_room(&fixture.lifecycle, "Room Beta", "idem_room_b", t0).await;
    let store = MembershipStore::new(fixture.pool.clone()).with_shared_human_rooms_enabled(true);

    // Invite the SAME principal into TWO different rooms (ensuring resources FK never collides).
    for (idx, room_id) in [&room_a, &room_b].iter().enumerate() {
        let inv = store
            .create_invitation(CreateInvitationCommand {
                room_id: (*room_id).clone(),
                actor_principal_id: pid("prn_owner_human"),
                invitee_principal_id: pid("prn_viewer_human"),
                invitee_kind: PrincipalKind::Human,
                room_role: RoomMembershipRole::Viewer,
                history_mode: HistoryBoundaryMode::FutureOnly,
                history_visible_from_seq: None,
                history_visible_through_seq: None,
                expires_in_hours: Some(24),
                confirm_bot_disclosure: None,
                expected_roster_revision: None,
                idempotency_key: idem(&format!("idem_multi_inv_{idx}")),
                now: "2026-01-10T10:01:00Z".to_owned(),
            })
            .await
            .expect("create multi-room invitation");
        let inv_id =
            terminalq_domain::membership::InvitationId::parse(&inv.invitation_id).expect("id");
        store
            .accept_invitation(AcceptInvitationCommand {
                invitation_id: inv_id,
                actor_principal_id: pid("prn_viewer_human"),
                confirm_role_and_boundary: true,
                invitation_code: Some(inv.invitation_code),
                idempotency_key: idem(&format!("idem_multi_acc_{idx}")),
                now: "2026-01-10T10:02:00Z".to_owned(),
            })
            .await
            .expect("accept multi-room invitation");
    }

    // Update member role in Room Alpha with optimistic concurrency & idempotency replay.
    let updated = store
        .update_member(UpdateMemberCommand {
            bot_paused: None,
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_viewer_human"),
            room_role: Some(RoomMembershipRole::Member),
            history_visible_from_seq: Some(0),
            expected_roster_revision: 1,
            idempotency_key: Some(idem("idem_upd_member_1")),
            now: "2026-01-10T10:03:00Z".to_owned(),
        })
        .await
        .expect("update member role");
    assert_eq!(updated.room_role, "member");
    assert_eq!(updated.history_visible_from_seq, 0);

    // Exact idempotency replay returns identical member without bumping revision again.
    let replay = store
        .update_member(UpdateMemberCommand {
            bot_paused: None,
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_viewer_human"),
            room_role: Some(RoomMembershipRole::Member),
            history_visible_from_seq: Some(0),
            expected_roster_revision: 1,
            idempotency_key: Some(idem("idem_upd_member_1")),
            now: "2026-01-10T10:03:05Z".to_owned(),
        })
        .await
        .expect("idempotent replay");
    assert_eq!(replay, updated);

    // Conflicting idempotency payload fails with ConflictingIdempotencyKey.
    let conflict = store
        .update_member(UpdateMemberCommand {
            bot_paused: None,
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_viewer_human"),
            room_role: Some(RoomMembershipRole::Viewer),
            history_visible_from_seq: Some(0),
            expected_roster_revision: 1,
            idempotency_key: Some(idem("idem_upd_member_1")),
            now: "2026-01-10T10:03:06Z".to_owned(),
        })
        .await
        .expect_err("conflicting idempotency key");
    assert!(matches!(
        conflict,
        MembershipStoreError::Conflict {
            code: RoomConflictCode::ConflictingIdempotencyKey
        }
    ));

    // Stale roster revision fails with StaleRosterRevision.
    let stale = store
        .update_member(UpdateMemberCommand {
            bot_paused: None,
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_viewer_human"),
            room_role: Some(RoomMembershipRole::Viewer),
            history_visible_from_seq: None,
            expected_roster_revision: 1,
            idempotency_key: None,
            now: "2026-01-10T10:03:10Z".to_owned(),
        })
        .await
        .expect_err("stale roster revision");
    assert!(matches!(
        stale,
        MembershipStoreError::Conflict {
            code: RoomConflictCode::StaleRosterRevision
        }
    ));

    // Archiving Room Alpha blocks membership writes (RoomReadOnly) while preserving authorized reads.
    let detail_a = fixture
        .lifecycle
        .get_room_detail(&pid("prn_owner_human"), &room_a, "2026-01-10T10:04:00Z")
        .await
        .expect("detail room a");
    fixture
        .lifecycle
        .archive_room(ArchiveRoomCommand {
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            reason: Some("Closing review".to_owned()),
            expected_revision: detail_a.room.revision,
            idempotency_key: Some(idem("idem_arch_a")),
            now: "2026-01-10T10:04:00Z".to_owned(),
        })
        .await
        .expect("archive room a");

    let arch_members = store
        .list_members(&pid("prn_viewer_human"), &room_a, "2026-01-10T10:05:00Z")
        .await
        .expect("archived room remains readable to authorized members");
    assert_eq!(arch_members.members.len(), 2);

    let arch_write_err = store
        .remove_member(RemoveMemberCommand {
            room_id: room_a.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_viewer_human"),
            expected_roster_revision: None,
            now: "2026-01-10T10:05:00Z".to_owned(),
        })
        .await
        .expect_err("archived room rejects membership mutations");
    assert!(matches!(
        arch_write_err,
        MembershipStoreError::Conflict {
            code: RoomConflictCode::RoomReadOnly
        }
    ));

    // Verify F3: multi-room replay projects exact `contracts/events.yaml`
    // `entity_id == payload.principal_id` for Room B too.
    let room_b_events = store
        .list_visible_replay_events(&pid("prn_owner_human"), &room_b, 0, "2026-01-10T10:06:00Z")
        .await
        .expect("list Room B replay events");
    let joined_b = room_b_events
        .iter()
        .find(|evt| evt.event_type == "member.joined")
        .expect("Room B member.joined event");
    assert_eq!(joined_b.entity_id, "prn_viewer_human");
}

#[tokio::test]
async fn fail_closed_bot_grants_denied_caps_wraparound_receipts_and_owner_history_invariants() {
    let fixture = open_fixture("review_r1_fixes").await;
    let t0 = "2026-01-10T10:00:00Z";
    let room_id = create_test_room(&fixture.lifecycle, "Hardened Desk", "idem_r1_room", t0).await;
    let store = MembershipStore::new(fixture.pool.clone()).with_shared_human_rooms_enabled(true);

    // Seed registered bots with explicit bot_room_grants:
    // - `prn_quill_bot`: granted=["room.read","room.dispatch","handoff.request"], denied=["handoff.request"] (F2)
    // - `prn_vigil_bot`: granted=[] (explicit empty grant must fail closed to [], F1)
    sqlx::raw_sql(
        "INSERT INTO bots (bot_id, principal_id, operator_principal_id, status, current_version, revision, created_at, updated_at) VALUES
             ('bot_quill', 'prn_quill_bot', 'prn_owner_human', 'active', 1, 1, '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z'),
             ('bot_vigil', 'prn_vigil_bot', 'prn_owner_human', 'active', 1, 1, '2026-01-10T09:00:00Z', '2026-01-10T09:00:00Z');
         INSERT INTO bot_versions (
             bot_id, version, operator_principal_id, display_name, role, instructions,
             instructions_summary, instructions_digest, harness_id, model_provider_alias,
             model_id, declared_capabilities_json, required_tools_json,
             supported_output_types_json, processing_policy_json, default_destination_kind,
             paid_api_disabled_in_v1, created_at
         ) VALUES
             ('bot_quill', 1, 'prn_owner_human', 'QUILL', 'Filings', 'Read calmly.', 'Filings',
              '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
              'synthetic_harness', 'local_synthetic', 'synth-v1',
              '[\"room.read\",\"room.dispatch\",\"handoff.request\"]', '[]', '[\"dispatch\"]',
              '{\"destination_label\":\"local-quill\"}', 'local', 1, '2026-01-10T09:00:00Z'),
             ('bot_vigil', 1, 'prn_owner_human', 'VIGIL', 'Risk', 'Check risk.', 'Risk',
              'abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789',
              'synthetic_harness', 'local_synthetic', 'synth-v1',
              '[\"room.read\",\"room.dispatch\"]', '[]', '[\"dispatch\"]',
              '{\"destination_label\":\"local-vigil\"}', 'local', 1, '2026-01-10T09:00:00Z');",
    )
    .execute(&fixture.pool)
    .await
    .expect("seed registered bots");

    sqlx::query(
        "INSERT INTO bot_room_grants ( \
             room_id, bot_id, policy_revision, granted_capabilities_json, denied_capabilities_json, \
             allowed_tool_ids_json, effective_processing_policy_json, \
             personal_resource_access_granted, private_publish_permission_granted, \
             granted_by_principal_id, updated_at \
         ) VALUES \
             (?, 'bot_quill', 0, '[\"room.read\",\"room.dispatch\",\"handoff.request\"]', '[\"handoff.request\"]', \
              '[]', '{}', 0, 0, 'prn_owner_human', ?), \
             (?, 'bot_vigil', 0, '[]', '[]', \
              '[]', '{}', 0, 0, 'prn_owner_human', ?)",
    )
    .bind(room_id.as_str())
    .bind(t0)
    .bind(room_id.as_str())
    .bind(t0)
    .execute(&fixture.pool)
    .await
    .expect("seed bot_room_grants");

    // F2: denied_capabilities_json subtracts `handoff.request`.
    let quill_inv = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_quill_bot"),
            invitee_kind: PrincipalKind::Bot,
            room_role: RoomMembershipRole::Member,
            history_mode: HistoryBoundaryMode::ExplicitRange,
            history_visible_from_seq: Some(0),
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: Some(true),
            expected_roster_revision: None,
            idempotency_key: idem("idem_f2_quill"),
            now: t0.to_owned(),
        })
        .await
        .expect("invite quill");
    assert_eq!(
        quill_inv
            .bot_disclosure
            .as_ref()
            .expect("disc")
            .effective_permissions,
        vec!["room.read", "room.dispatch"]
    );

    // F1: explicit empty `granted_capabilities_json = '[]'` stays `[]`, even for Member and Viewer!
    let vigil_inv = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_vigil_bot"),
            invitee_kind: PrincipalKind::Bot,
            room_role: RoomMembershipRole::Viewer,
            history_mode: HistoryBoundaryMode::ExplicitRange,
            history_visible_from_seq: Some(0),
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: Some(true),
            expected_roster_revision: None,
            idempotency_key: idem("idem_f1_vigil"),
            now: t0.to_owned(),
        })
        .await
        .expect("invite vigil with empty grant");
    assert!(
        vigil_inv
            .bot_disclosure
            .as_ref()
            .expect("disc")
            .effective_permissions
            .is_empty(),
        "explicit empty grant must fail closed to [] even for Viewer"
    );

    // Admit VIGIL, then update its role to Member — must NOT expand [] to requested_capabilities (F1).
    let vigil_inv_id =
        terminalq_domain::membership::InvitationId::parse(&vigil_inv.invitation_id).expect("id");
    let vigil_acc = store
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: vigil_inv_id,
            actor_principal_id: pid("prn_vigil_bot"),
            confirm_role_and_boundary: true,
            invitation_code: Some(vigil_inv.invitation_code),
            idempotency_key: idem("idem_f1_vigil_acc"),
            now: "2026-01-10T10:01:00Z".to_owned(),
        })
        .await
        .expect("accept vigil");
    let updated_vigil = store
        .update_member(UpdateMemberCommand {
            bot_paused: None,
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_vigil_bot"),
            room_role: Some(RoomMembershipRole::Member),
            history_visible_from_seq: None,
            expected_roster_revision: vigil_acc.roster_revision,
            idempotency_key: Some(idem("idem_f1_upd_vigil")),
            now: "2026-01-10T10:02:00Z".to_owned(),
        })
        .await
        .expect("update vigil role");
    assert!(
        updated_vigil
            .bot_disclosure
            .as_ref()
            .expect("disc")
            .effective_permissions
            .is_empty(),
        "updating bot role with empty effective_permissions must fail closed to []"
    );

    // F6: missing idempotency receipt fails closed with CorruptData instead of re-mutating.
    sqlx::query("DELETE FROM resource_states WHERE room_id = ?")
        .bind(room_id.as_str())
        .execute(&fixture.pool)
        .await
        .expect("simulate missing receipt");
    let missing_rcpt_err = store
        .update_member(UpdateMemberCommand {
            bot_paused: None,
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_vigil_bot"),
            room_role: Some(RoomMembershipRole::Member),
            history_visible_from_seq: None,
            expected_roster_revision: vigil_acc.roster_revision,
            idempotency_key: Some(idem("idem_f1_upd_vigil")),
            now: "2026-01-10T10:02:05Z".to_owned(),
        })
        .await
        .expect_err("missing receipt must fail closed");
    assert!(matches!(
        missing_rcpt_err,
        MembershipStoreError::CorruptData(_)
    ));

    // F11: cannot raise room owner's history_visible_from_seq above 0.
    let owner_hist_err = store
        .update_member(UpdateMemberCommand {
            bot_paused: None,
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_owner_human"),
            room_role: None,
            history_visible_from_seq: Some(5),
            expected_roster_revision: vigil_acc.roster_revision + 1,
            idempotency_key: None,
            now: "2026-01-10T10:02:10Z".to_owned(),
        })
        .await
        .expect_err("owner history cannot be restricted above 0");
    assert!(matches!(
        owner_hist_err,
        MembershipStoreError::Validation(_)
    ));

    // F9: unsupported history_visible_through_seq rejected at creation.
    let upper_err = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_viewer_human"),
            invitee_kind: PrincipalKind::Human,
            room_role: RoomMembershipRole::Viewer,
            history_mode: HistoryBoundaryMode::ExplicitRange,
            history_visible_from_seq: Some(1),
            history_visible_through_seq: Some(10),
            expires_in_hours: Some(24),
            confirm_bot_disclosure: None,
            expected_roster_revision: None,
            idempotency_key: idem("idem_f9_upper"),
            now: "2026-01-10T10:02:15Z".to_owned(),
        })
        .await
        .expect_err("unsupported upper history bound must fail validation");
    assert!(matches!(upper_err, MembershipStoreError::Validation(_)));

    // F4 & F5: after_seq >= i64::MAX returns empty replay; last_read_seq == i64::MAX returns 0 unreads;
    // self-authored mention does not count toward unread_mentions.
    seed_message(
        &fixture.pool,
        &room_id,
        "ctb_self_mention",
        5,
        1,
        "prn_owner_human",
        "Self note mentioning myself",
        "Self note",
        None,
        None,
        "[\"prn_owner_human\"]",
        "2026-01-10T10:03:00Z",
    )
    .await;
    let self_unreads = store
        .compute_bounded_unread_counts(&pid("prn_owner_human"), &room_id, "2026-01-10T10:03:10Z")
        .await
        .expect("self unread counts");
    assert_eq!(self_unreads.unread_replies, 0);
    assert_eq!(self_unreads.unread_mentions, 0);

    sqlx::query(
        "INSERT INTO room_read_states (room_id, principal_id, last_read_seq, updated_at) \
         VALUES (?, 'prn_owner_human', ?, '2026-01-10T10:03:11Z')",
    )
    .bind(room_id.as_str())
    .bind(i64::MAX)
    .execute(&fixture.pool)
    .await
    .expect("seed max last_read_seq");
    let max_unreads = store
        .compute_bounded_unread_counts(&pid("prn_owner_human"), &room_id, "2026-01-10T10:03:12Z")
        .await
        .expect("max unread counts must not wrap negative");
    assert_eq!(max_unreads.unread_replies, 0);
    assert_eq!(max_unreads.unread_mentions, 0);

    assert!(
        store
            .list_visible_replay_events(
                &pid("prn_owner_human"),
                &room_id,
                i64::MAX as u64,
                "2026-01-10T10:03:12Z"
            )
            .await
            .expect("i64::MAX replay must return empty")
            .is_empty()
    );
    assert!(
        store
            .list_visible_replay_events(
                &pid("prn_owner_human"),
                &room_id,
                u64::MAX,
                "2026-01-10T10:03:12Z"
            )
            .await
            .expect("u64::MAX replay must return empty")
            .is_empty()
    );

    // F10: future_only acceptance advances past non-content durable events committed between invite and accept.
    let viewer_inv = store
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_viewer_human"),
            invitee_kind: PrincipalKind::Human,
            room_role: RoomMembershipRole::Viewer,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: None,
            expected_roster_revision: None,
            idempotency_key: idem("idem_f10_viewer_inv"),
            now: "2026-01-10T10:04:00Z".to_owned(),
        })
        .await
        .expect("create future_only viewer inv");
    // Emit an intervening non-content event (update vigil history_visible_from_seq).
    store
        .update_member(UpdateMemberCommand {
            bot_paused: None,
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_vigil_bot"),
            room_role: None,
            history_visible_from_seq: Some(1),
            expected_roster_revision: vigil_acc.roster_revision + 1,
            idempotency_key: None,
            now: "2026-01-10T10:04:30Z".to_owned(),
        })
        .await
        .expect("intervening non-content room.updated");
    let last_seq_before_accept: i64 =
        sqlx::query_scalar("SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(&fixture.pool)
            .await
            .expect("read last_event_sequence");
    let viewer_inv_id =
        terminalq_domain::membership::InvitationId::parse(&viewer_inv.invitation_id).expect("id");
    let viewer_acc = store
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: viewer_inv_id,
            actor_principal_id: pid("prn_viewer_human"),
            confirm_role_and_boundary: true,
            invitation_code: Some(viewer_inv.invitation_code),
            idempotency_key: idem("idem_f10_viewer_acc"),
            now: "2026-01-10T10:05:00Z".to_owned(),
        })
        .await
        .expect("accept viewer after intervening event");
    assert!(
        viewer_acc.member.history_visible_from_seq > last_seq_before_accept as u64,
        "future_only acceptance must exclude intervening non-content events"
    );

    // F7 & F8: removing coordinator bot emits `room.updated` AND cascades v5 `bot_runs`
    // parent->child chains with `bot.run.updated` events!
    sqlx::query(
        "UPDATE room_settings SET reply_policy_mode = 'coordinator_opt_in', \
             coordinator_principal_id = 'prn_vigil_bot' WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .execute(&fixture.pool)
    .await
    .expect("set coordinator bot");

    sqlx::query(
        "INSERT INTO bot_runs ( \
             run_id, turn_id, room_id, bot_id, bot_version, bot_principal_id, \
             initiating_principal_id, parent_run_id, root_run_id, status, revision, \
             execution_generation, execution_mode, selected_harness_id, selected_model_id, \
             destination_kind, destination_json, remaining_time_ms, remaining_tokens, \
             remaining_tool_calls, remaining_handoffs, created_at, updated_at \
         ) VALUES \
             ('run_v5_parent', 'trn_v5_1', ?, 'bot_vigil', 1, 'prn_vigil_bot', \
              'prn_owner_human', NULL, 'run_v5_parent', 'running', 1, 1, 'synthetic', \
              'synthetic_harness', 'synth-v1', 'local', '{}', 60000, 32000, 16, 2, \
              '2026-01-10T10:05:10Z', '2026-01-10T10:05:10Z'), \
             ('run_v5_child', 'trn_v5_1', ?, 'bot_quill', 1, 'prn_quill_bot', \
              'prn_owner_human', 'run_v5_parent', 'run_v5_parent', 'queued', 1, 1, 'synthetic', \
              'synthetic_harness', 'synth-v1', 'local', '{}', 60000, 32000, 16, 1, \
              '2026-01-10T10:05:11Z', '2026-01-10T10:05:11Z')",
    )
    .bind(room_id.as_str())
    .bind(room_id.as_str())
    .execute(&fixture.pool)
    .await
    .expect("seed v5 parent + child bot_runs");

    let rem = store
        .remove_member(RemoveMemberCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_vigil_bot"),
            expected_roster_revision: None,
            now: "2026-01-10T10:06:00Z".to_owned(),
        })
        .await
        .expect("remove coordinator bot");
    assert_eq!(rem.cancelled_run_ids, vec!["run_v5_child", "run_v5_parent"]);

    // Verify both v5 runs cancelled with bumped execution_generation AND durable events committed.
    let v5_states: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT run_id, status, execution_generation FROM bot_runs \
         WHERE room_id = ? ORDER BY run_id ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(&fixture.pool)
    .await
    .expect("read v5 bot_runs");
    assert_eq!(
        v5_states,
        vec![
            ("run_v5_child".to_owned(), "cancelled".to_owned(), 2),
            ("run_v5_parent".to_owned(), "cancelled".to_owned(), 2),
        ]
    );

    let emitted_types: Vec<String> = sqlx::query_scalar(
        "SELECT event_type FROM durable_events \
         WHERE room_id = ? AND occurred_at = '2026-01-10T10:06:00Z' \
         ORDER BY room_sequence ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(&fixture.pool)
    .await
    .expect("read removal events");
    assert_eq!(
        emitted_types,
        vec![
            "bot.run.updated",
            "bot.run.updated",
            "room.updated",
            "member.removed"
        ]
    );
}

#[tokio::test]
async fn paused_bots_keep_grants_and_the_last_responder_cannot_be_paused() {
    let fx = open_fixture("pause").await;
    let store = MembershipStore::new(fx.pool.clone());
    let owner = pid("prn_owner_human");
    let now = "2026-01-10T10:00:00Z";
    let room = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: owner.clone(),
            title: "Team".into(),
            purpose: None,
            profile: RoomProfile::General,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot"), pid("prn_vigil_bot")],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_pause_setup"),
            now: now.into(),
        })
        .await
        .unwrap();
    let room_id = RoomId::parse(room.room.room_id).unwrap();
    let revision = room.policy.roster_revision;
    let pause = UpdateMemberCommand {
        bot_paused: Some(true),
        room_id: room_id.clone(),
        actor_principal_id: owner.clone(),
        target_principal_id: pid("prn_quill_bot"),
        room_role: None,
        history_visible_from_seq: None,
        expected_roster_revision: revision,
        idempotency_key: Some(idem("idem_pause")),
        now: now.into(),
    };
    assert!(matches!(
        store
            .update_member(UpdateMemberCommand {
                actor_principal_id: pid("prn_member_human"),
                ..pause.clone()
            })
            .await,
        Err(MembershipStoreError::Forbidden)
    ));
    assert!(matches!(
        store
            .update_member(UpdateMemberCommand {
                room_role: Some(RoomMembershipRole::Viewer),
                ..pause.clone()
            })
            .await,
        Err(MembershipStoreError::Validation(_))
    ));
    let saved = store.update_member(pause.clone()).await.unwrap();
    assert_eq!(saved.availability_status.as_deref(), Some("paused"));
    assert_eq!(
        saved.bot_disclosure,
        room.members
            .iter()
            .find(|m| m.principal_id == "prn_quill_bot")
            .unwrap()
            .bot_disclosure
    );
    assert_eq!(store.update_member(pause.clone()).await.unwrap(), saved);
    assert!(matches!(
        store
            .update_member(UpdateMemberCommand {
                target_principal_id: pid("prn_vigil_bot"),
                expected_roster_revision: revision + 1,
                idempotency_key: None,
                ..pause.clone()
            })
            .await,
        Err(MembershipStoreError::Validation(_))
    ));
    let resumed = store
        .update_member(UpdateMemberCommand {
            bot_paused: Some(false),
            expected_roster_revision: revision + 1,
            idempotency_key: None,
            ..pause
        })
        .await
        .unwrap();
    assert_eq!(resumed.availability_status.as_deref(), Some("available"));
    assert_eq!(resumed.bot_disclosure, saved.bot_disclosure);
    assert_eq!(
        store
            .list_members(&owner, &room_id, now)
            .await
            .unwrap()
            .roster_revision,
        revision + 2
    );
}
