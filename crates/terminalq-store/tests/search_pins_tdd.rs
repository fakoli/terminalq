//! Durable store TDD suite for authorized FTS5 room search and personal or
//! owner-curated shared room pins (`terminalq-02-rooms:T209`, D009, D010).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::addressing::{AddressingMode, AddressingSelection};
use terminalq_domain::identity::{PrincipalId, PrincipalKind};
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::membership::{HistoryBoundaryMode, RoomMembershipRole};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::RoomKind;
use terminalq_store::events::EventStore;
use terminalq_store::membership::{
    AcceptInvitationCommand, CreateInvitationCommand, MembershipStore, RemoveMemberCommand,
};
use terminalq_store::messages::{
    BotContributionKind, ContributionStance, CreateMessageCommand, ListMessagesQuery, MessageStore,
    PersistBotMessageCommand,
};
use terminalq_store::room_lifecycle::{
    ArchiveRoomCommand, CreateRoomCommand, RoomConflictCode, RoomLifecycleStore, RoomProfile,
};
use terminalq_store::search_pins::{
    CreatePinCommand, DeletePinCommand, IndexSearchDocumentCommand, ListPinsQuery, RoomPinScope,
    RoomPinTargetKind, RoomSearchQuery, SearchDocumentKind, SearchPinsError, SearchPinsStore,
};
use terminalq_store::startup;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct StoreFixture {
    pool: SqlitePool,
    lifecycle: RoomLifecycleStore,
    membership: MembershipStore,
    messages: MessageStore,
    search_pins: SearchPinsStore,
    events: EventStore,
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
        "terminalq-store-search-pins-{label}-{}-{seq}",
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
             ('prn_member_human', 'human', 'Peer Analyst', '2026-01-10T09:00:00Z'),
             ('prn_viewer_human', 'human', 'Invited Reviewer', '2026-01-10T09:00:00Z'),
             ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let membership = MembershipStore::new(pool.clone()).with_shared_human_rooms_enabled(true);
    let messages = MessageStore::new(pool.clone());
    let search_pins = SearchPinsStore::new(pool.clone());
    let events = EventStore::new(pool.clone());
    StoreFixture {
        pool,
        lifecycle,
        membership,
        messages,
        search_pins,
        events,
        root,
    }
}

fn pid(value: &str) -> PrincipalId {
    PrincipalId::parse(value).expect("valid principal id")
}

fn idem(value: &str) -> IdempotencyKey {
    IdempotencyKey::parse(value).expect("valid idempotency key")
}

async fn create_persistent_room(fx: &StoreFixture, title: &str, key: &str) -> RoomId {
    let room = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: title.to_owned(),
            purpose: None,
            room_kind: RoomKind::Persistent,
            profile: RoomProfile::NightWire,
            preset_id: None,
            initial_bot_principal_ids: Vec::new(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem(key),
            now: "2026-02-01T10:00:00Z".to_owned(),
        })
        .await
        .expect("create persistent room");
    RoomId::parse(&room.room.room_id).expect("valid room id")
}

async fn current_revisions(pool: &SqlitePool, room_id: &RoomId) -> (u64, u64) {
    let (roster, policy): (i64, i64) = sqlx::query_as(
        "SELECT roster_revision, policy_revision FROM room_settings WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .fetch_one(pool)
    .await
    .expect("load revisions");
    (roster as u64, policy as u64)
}

async fn current_room_revision(pool: &SqlitePool, room_id: &RoomId) -> u64 {
    let rev: Option<i64> =
        sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_optional(pool)
            .await
            .expect("load room revision");
    rev.unwrap_or(0) as u64
}

#[allow(clippy::too_many_arguments)]
async fn invite_and_accept(
    fx: &StoreFixture,
    room_id: &RoomId,
    invitee: &str,
    kind: PrincipalKind,
    role: RoomMembershipRole,
    history_mode: HistoryBoundaryMode,
    visible_from_seq: Option<u64>,
    now: &str,
    key: &str,
) {
    let invite = fx
        .membership
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid(invitee),
            invitee_kind: kind,
            room_role: role,
            history_mode,
            history_visible_from_seq: visible_from_seq,
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: Some(kind == PrincipalKind::Bot),
            expected_roster_revision: None,
            idempotency_key: idem(&format!("{key}-inv")),
            now: now.to_owned(),
        })
        .await
        .expect("create invitation");
    let inv_id = terminalq_domain::membership::InvitationId::parse(&invite.invitation_id)
        .expect("valid invitation id");
    fx.membership
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: inv_id,
            actor_principal_id: pid(invitee),
            confirm_role_and_boundary: true,
            invitation_code: Some(invite.invitation_code),
            idempotency_key: idem(&format!("{key}-acc")),
            now: now.to_owned(),
        })
        .await
        .expect("accept invitation");
}

async fn set_member_handle(pool: &SqlitePool, room_id: &RoomId, principal_id: &str, handle: &str) {
    sqlx::query("UPDATE room_member_details SET handle = ? WHERE room_id = ? AND principal_id = ?")
        .bind(handle)
        .bind(room_id.as_str())
        .bind(principal_id)
        .execute(pool)
        .await
        .expect("set handle");
}

#[tokio::test]
async fn fts5_search_filters_text_artifacts_bot_name_utc_range_pagination_and_history_boundary() {
    let fx = open_fixture("fts5-search").await;
    let room_id = create_persistent_room(&fx, "NVDA Earnings Desk", "idem-room-search-01").await;

    invite_and_accept(
        &fx,
        &room_id,
        "prn_quill_bot",
        PrincipalKind::Bot,
        RoomMembershipRole::Member,
        HistoryBoundaryMode::FutureOnly,
        None,
        "2026-02-01T10:01:00Z",
        "idem-inv-quill-01",
    )
    .await;
    invite_and_accept(
        &fx,
        &room_id,
        "prn_vigil_bot",
        PrincipalKind::Bot,
        RoomMembershipRole::Member,
        HistoryBoundaryMode::FutureOnly,
        None,
        "2026-02-01T10:01:10Z",
        "idem-inv-vigil-01",
    )
    .await;
    set_member_handle(&fx.pool, &room_id, "prn_quill_bot", "@quill").await;
    set_member_handle(&fx.pool, &room_id, "prn_vigil_bot", "@vigil").await;

    // Early message (will be below prn_viewer_human's history boundary)
    let (roster_rev, policy_rev) = current_revisions(&fx.pool, &room_id).await;
    let early_msg = fx
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Confidential early semiconductor guidance check before reviewer joined."
                .to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::ExplicitSelection,
                selected_principal_ids: vec![pid("prn_quill_bot")],
                mention_handles: vec![],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: roster_rev,
            expected_policy_revision: policy_rev,
            idempotency_key: idem("idem-msg-early-01"),
            now: "2026-02-01T10:05:00Z".to_owned(),
        })
        .await
        .expect("create early message");

    // Bot reply by QUILL (still early)
    let quill_early = fx
        .messages
        .persist_bot_message(PersistBotMessageCommand {
            room_id: room_id.clone(),
            bot_principal_id: pid("prn_quill_bot"),
            kind: BotContributionKind::Dispatch,
            title: "QUILL Early Semiconductor Note".to_owned(),
            body: "Semiconductor margin expansion looks durable in Q1.".to_owned(),
            summary: "Early margin note".to_owned(),
            stance: Some(ContributionStance::Supports),
            parent_contribution_id: Some(
                terminalq_domain::addressing::ContributionId::parse(
                    &early_msg.contribution.contribution_id,
                )
                .unwrap(),
            ),
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            evidence_ids: vec![],
            linked_contribution_ids: vec![],
            latency_ms: Some(120),
            latency_display: None,
            dissent: false,
            query: None,
            now: "2026-02-01T10:10:00Z".to_owned(),
        })
        .await
        .expect("persist early quill reply");

    // Capture sequence watermark before inviting viewer as future_only
    let viewer_boundary_seq: u64 = u64::try_from(
        sqlx::query_scalar::<_, i64>(
            "SELECT MAX(room_seq) FROM room_search_documents WHERE room_id = ?",
        )
        .bind(room_id.as_str())
        .fetch_one(&fx.pool)
        .await
        .expect("max seq"),
    )
    .unwrap()
        + 1;

    invite_and_accept(
        &fx,
        &room_id,
        "prn_viewer_human",
        PrincipalKind::Human,
        RoomMembershipRole::Viewer,
        HistoryBoundaryMode::ExplicitRange,
        Some(viewer_boundary_seq),
        "2026-02-01T10:15:00Z",
        "idem-inv-viewer-01",
    )
    .await;

    // Post-boundary bot reply by VIGIL
    let vigil_late = fx
        .messages
        .persist_bot_message(PersistBotMessageCommand {
            room_id: room_id.clone(),
            bot_principal_id: pid("prn_vigil_bot"),
            kind: BotContributionKind::Dispatch,
            title: "VIGIL Semiconductor Concentration Risk".to_owned(),
            body: "Semiconductor supply chain concentration risk remains elevated.".to_owned(),
            summary: "Concentration dissent".to_owned(),
            stance: Some(ContributionStance::Challenges),
            parent_contribution_id: None,
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            evidence_ids: vec![],
            linked_contribution_ids: vec![],
            latency_ms: Some(150),
            latency_display: None,
            dissent: true,
            query: None,
            now: "2026-02-01T11:00:00Z".to_owned(),
        })
        .await
        .expect("persist late vigil reply");

    // Post-boundary indexed artifact authored by QUILL
    let late_seq: u64 = u64::try_from(
        sqlx::query_scalar::<_, i64>(
            "SELECT MAX(room_seq) FROM room_search_documents WHERE room_id = ?",
        )
        .bind(room_id.as_str())
        .fetch_one(&fx.pool)
        .await
        .expect("max seq"),
    )
    .unwrap()
        + 1;

    fx.search_pins
        .index_document(IndexSearchDocumentCommand {
            room_id: room_id.clone(),
            kind: SearchDocumentKind::Artifact,
            entity_id: "art_semi_briefing_01".to_owned(),
            room_seq: late_seq,
            author_principal_id: Some(pid("prn_quill_bot")),
            author_display_name: "QUILL".to_owned(),
            title: "Q1 Semiconductor Briefing Pack".to_owned(),
            body: "Consolidated semiconductor revenue forecast and wafer utilization.".to_owned(),
            created_at: "2026-02-01T12:00:00Z".to_owned(),
        })
        .await
        .expect("index artifact");

    // 1. Owner sees all 4 documents matching "semiconductor" in deterministic DESC room_seq order
    let owner_res = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            query: "semiconductor".to_owned(),
            bot_name: None,
            from_utc: None,
            to_utc: None,
            cursor: None,
            limit: Some(2),
            now: "2026-02-01T13:00:00Z".to_owned(),
        })
        .await
        .expect("owner search page 1");
    assert_eq!(owner_res.total_hits, 4);
    assert_eq!(owner_res.history_visible_from_seq, 0);
    assert_eq!(owner_res.hits.len(), 2);
    assert_eq!(owner_res.hits[0].kind, "artifact");
    assert_eq!(owner_res.hits[0].entity_id, "art_semi_briefing_01");
    assert_eq!(owner_res.hits[1].entity_id, vigil_late.contribution_id);
    assert!(owner_res.next_cursor.is_some());

    // Page 2 with cursor returns remaining 2 hits in deterministic order
    let owner_p2 = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            query: "semiconductor".to_owned(),
            bot_name: None,
            from_utc: None,
            to_utc: None,
            cursor: owner_res.next_cursor.clone(),
            limit: Some(2),
            now: "2026-02-01T13:00:00Z".to_owned(),
        })
        .await
        .expect("owner search page 2");
    assert_eq!(owner_p2.total_hits, 4);
    assert_eq!(owner_p2.hits.len(), 2);
    assert_eq!(owner_p2.hits[0].entity_id, quill_early.contribution_id);
    assert_eq!(
        owner_p2.hits[1].entity_id,
        early_msg.contribution.contribution_id
    );
    assert!(owner_p2.next_cursor.is_none());

    // 2. Viewer with history_visible_from_seq sees ONLY the 2 post-boundary items and total_hits = 2
    let viewer_res = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            query: "semiconductor".to_owned(),
            bot_name: None,
            from_utc: None,
            to_utc: None,
            cursor: None,
            limit: None,
            now: "2026-02-01T13:00:00Z".to_owned(),
        })
        .await
        .expect("viewer search");
    assert_eq!(viewer_res.history_visible_from_seq, viewer_boundary_seq);
    assert_eq!(viewer_res.total_hits, 2);
    assert_eq!(viewer_res.hits.len(), 2);
    for hit in &viewer_res.hits {
        assert!(hit.room_seq >= viewer_boundary_seq);
        assert!(!hit.snippet.contains("Confidential early"));
    }

    // Viewer searching exclusively pre-boundary term gets 0 hits and 0 total_hits
    let viewer_hidden = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            query: "Confidential".to_owned(),
            bot_name: None,
            from_utc: None,
            to_utc: None,
            cursor: None,
            limit: None,
            now: "2026-02-01T13:00:00Z".to_owned(),
        })
        .await
        .expect("viewer hidden term search");
    assert_eq!(viewer_hidden.total_hits, 0);
    assert!(viewer_hidden.hits.is_empty());

    // 3. bot_name filter matches display name and @handle, excludes humans & other bots
    let quill_only = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            query: "semiconductor".to_owned(),
            bot_name: Some("@quill".to_owned()),
            from_utc: None,
            to_utc: None,
            cursor: None,
            limit: None,
            now: "2026-02-01T13:00:00Z".to_owned(),
        })
        .await
        .expect("quill filter");
    assert_eq!(quill_only.total_hits, 2);
    assert!(
        quill_only
            .hits
            .iter()
            .all(|h| h.author_principal_id.as_deref() == Some("prn_quill_bot"))
    );

    // 4. UTC date-range filter (inclusive bounds)
    let ranged = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            query: "semiconductor".to_owned(),
            bot_name: None,
            from_utc: Some("2026-02-01T10:30:00Z".to_owned()),
            to_utc: Some("2026-02-01T11:30:00Z".to_owned()),
            cursor: None,
            limit: None,
            now: "2026-02-01T13:00:00Z".to_owned(),
        })
        .await
        .expect("date ranged search");
    assert_eq!(ranged.total_hits, 1);
    assert_eq!(ranged.hits[0].entity_id, vigil_late.contribution_id);

    // 5. FTS5 injection / operator punctuation never fails with SQL error
    let special = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            query: "\"semiconductor\" OR NOT NEAR/2 (foo-bar) *".to_owned(),
            bot_name: None,
            from_utc: None,
            to_utc: None,
            cursor: None,
            limit: None,
            now: "2026-02-01T13:00:00Z".to_owned(),
        })
        .await
        .expect("fts5 special chars must not crash");
    assert_eq!(special.total_hits, 0);

    let punct_only = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            query: "--- !!! ???".to_owned(),
            bot_name: None,
            from_utc: None,
            to_utc: None,
            cursor: None,
            limit: None,
            now: "2026-02-01T13:00:00Z".to_owned(),
        })
        .await
        .expect("punctuation-only search returns 0 hits");
    assert_eq!(punct_only.total_hits, 0);
}

#[tokio::test]
async fn search_and_pins_reject_non_members_removed_participants_and_expired_rooms() {
    let fx = open_fixture("auth-expiry").await;
    let room_id = create_persistent_room(&fx, "Private Desk", "idem-room-auth-01").await;

    invite_and_accept(
        &fx,
        &room_id,
        "prn_member_human",
        PrincipalKind::Human,
        RoomMembershipRole::Member,
        HistoryBoundaryMode::ExplicitRange,
        Some(0),
        "2026-02-01T10:01:00Z",
        "idem-inv-member-01",
    )
    .await;

    fx.search_pins
        .index_document(IndexSearchDocumentCommand {
            room_id: room_id.clone(),
            kind: SearchDocumentKind::Artifact,
            entity_id: "art_secret_note".to_owned(),
            room_seq: 1,
            author_principal_id: Some(pid("prn_owner_human")),
            author_display_name: "Desk Owner".to_owned(),
            title: "Top Secret Strategy".to_owned(),
            body: "Alpha allocation model.".to_owned(),
            created_at: "2026-02-01T10:05:00Z".to_owned(),
        })
        .await
        .expect("index doc");

    // Non-member rejected with Forbidden
    let outsider_err = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_outsider_human"),
            query: "Alpha".to_owned(),
            bot_name: None,
            from_utc: None,
            to_utc: None,
            cursor: None,
            limit: None,
            now: "2026-02-01T10:10:00Z".to_owned(),
        })
        .await
        .expect_err("outsider search must fail");
    assert!(matches!(outsider_err, SearchPinsError::Forbidden));

    // Remove member -> member can no longer search or list pins
    fx.membership
        .remove_member(RemoveMemberCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            target_principal_id: pid("prn_member_human"),
            expected_roster_revision: None,
            now: "2026-02-01T10:12:00Z".to_owned(),
        })
        .await
        .expect("remove member");

    let removed_search = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            query: "Alpha".to_owned(),
            bot_name: None,
            from_utc: None,
            to_utc: None,
            cursor: None,
            limit: None,
            now: "2026-02-01T10:15:00Z".to_owned(),
        })
        .await
        .expect_err("removed member search must fail");
    assert!(matches!(removed_search, SearchPinsError::Forbidden));

    let removed_pins = fx
        .search_pins
        .list_pins(ListPinsQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            now: "2026-02-01T10:15:00Z".to_owned(),
        })
        .await
        .expect_err("removed member list_pins must fail");
    assert!(matches!(removed_pins, SearchPinsError::Forbidden));

    // Temporary room past expires_at returns RoomExpired on read and RoomExpired conflict on write
    let temp = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Temp Scratchpad".to_owned(),
            purpose: None,
            room_kind: RoomKind::Temporary,
            profile: RoomProfile::General,
            preset_id: None,
            initial_bot_principal_ids: Vec::new(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: Some(24),
            acknowledge_temporary_exceptions: true,
            idempotency_key: idem("idem-temp-room-01"),
            now: "2026-02-01T10:00:00Z".to_owned(),
        })
        .await
        .expect("create temporary room");
    let temp_id = RoomId::parse(&temp.room.room_id).unwrap();

    fx.search_pins
        .index_document(IndexSearchDocumentCommand {
            room_id: temp_id.clone(),
            kind: SearchDocumentKind::Artifact,
            entity_id: "art_temp_01".to_owned(),
            room_seq: 1,
            author_principal_id: Some(pid("prn_owner_human")),
            author_display_name: "Desk Owner".to_owned(),
            title: "Ephemeral Note".to_owned(),
            body: "Temporary analysis.".to_owned(),
            created_at: "2026-02-01T10:05:00Z".to_owned(),
        })
        .await
        .expect("index temp doc");

    let expired_search = fx
        .search_pins
        .search_room(RoomSearchQuery {
            room_id: temp_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            query: "Temporary".to_owned(),
            bot_name: None,
            from_utc: None,
            to_utc: None,
            cursor: None,
            limit: None,
            now: "2026-02-03T10:00:00Z".to_owned(),
        })
        .await
        .expect_err("expired room search must fail");
    assert!(matches!(expired_search, SearchPinsError::RoomExpired));

    let expired_pin = fx
        .search_pins
        .create_pin(CreatePinCommand {
            room_id: temp_id,
            actor_principal_id: pid("prn_owner_human"),
            scope: RoomPinScope::Personal,
            target_kind: RoomPinTargetKind::Artifact,
            target_id: "art_temp_01".to_owned(),
            label: None,
            idempotency_key: None,
            now: "2026-02-03T10:00:00Z".to_owned(),
        })
        .await
        .expect_err("expired room pin create must fail");
    assert!(matches!(
        expired_pin,
        SearchPinsError::Conflict {
            code: RoomConflictCode::RoomExpired
        }
    ));
}

#[tokio::test]
async fn personal_and_shared_pins_enforce_privacy_ownership_history_boundaries_and_atomic_events() {
    let fx = open_fixture("pins-lifecycle").await;
    let room_id = create_persistent_room(&fx, "Research Room", "idem-room-pins-01").await;

    invite_and_accept(
        &fx,
        &room_id,
        "prn_member_human",
        PrincipalKind::Human,
        RoomMembershipRole::Member,
        HistoryBoundaryMode::ExplicitRange,
        Some(0),
        "2026-02-01T10:01:00Z",
        "idem-inv-mem-pins-01",
    )
    .await;

    // Message 1 (early, before viewer joins)
    let (roster_rev, policy_rev) = current_revisions(&fx.pool, &room_id).await;
    let m1 = fx
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Early baseline thesis.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::DefaultPolicy,
                selected_principal_ids: vec![],
                mention_handles: vec![],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: roster_rev,
            expected_policy_revision: policy_rev,
            idempotency_key: idem("idem-pin-msg-01"),
            now: "2026-02-01T10:05:00Z".to_owned(),
        })
        .await
        .expect("create m1");

    let m1_seq: u64 = u64::try_from(
        sqlx::query_scalar::<_, i64>(
            "SELECT room_seq FROM room_messages WHERE room_id = ? AND contribution_id = ?",
        )
        .bind(room_id.as_str())
        .bind(&m1.contribution.contribution_id)
        .fetch_one(&fx.pool)
        .await
        .expect("m1 seq"),
    )
    .unwrap();

    // Invite viewer with boundary strictly after m1
    let viewer_boundary = m1_seq + 1;
    invite_and_accept(
        &fx,
        &room_id,
        "prn_viewer_human",
        PrincipalKind::Human,
        RoomMembershipRole::Viewer,
        HistoryBoundaryMode::ExplicitRange,
        Some(viewer_boundary),
        "2026-02-01T10:10:00Z",
        "idem-inv-vwr-pins-01",
    )
    .await;

    // Message 2 (visible to viewer)
    let (roster_rev, policy_rev) = current_revisions(&fx.pool, &room_id).await;
    let m2 = fx
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            body: "Updated thesis after earnings.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::DefaultPolicy,
                selected_principal_ids: vec![],
                mention_handles: vec![],
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: roster_rev,
            expected_policy_revision: policy_rev,
            idempotency_key: idem("idem-pin-msg-02"),
            now: "2026-02-01T10:15:00Z".to_owned(),
        })
        .await
        .expect("create m2");

    // 1. Member creates a personal pin on m2 -> private to member, no shared pin.updated event
    let events_before_personal: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM durable_events WHERE room_id = ? AND event_type = 'pin.updated'",
    )
    .bind(room_id.as_str())
    .fetch_one(&fx.pool)
    .await
    .unwrap();

    let personal_pin = fx
        .search_pins
        .create_pin(CreatePinCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            scope: RoomPinScope::Personal,
            target_kind: RoomPinTargetKind::Contribution,
            target_id: m2.contribution.contribution_id.clone(),
            label: Some("Follow up tomorrow".to_owned()),
            idempotency_key: Some(idem("idem-personal-pin-01")),
            now: "2026-02-01T10:20:00Z".to_owned(),
        })
        .await
        .expect("member personal pin");
    assert_eq!(personal_pin.scope, "personal");
    assert_eq!(personal_pin.revision, 1);

    // Idempotent replay returns exact same pin
    let replayed = fx
        .search_pins
        .create_pin(CreatePinCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            scope: RoomPinScope::Personal,
            target_kind: RoomPinTargetKind::Contribution,
            target_id: m2.contribution.contribution_id.clone(),
            label: Some("Follow up tomorrow".to_owned()),
            idempotency_key: Some(idem("idem-personal-pin-01")),
            now: "2026-02-01T10:20:05Z".to_owned(),
        })
        .await
        .expect("replayed personal pin");
    assert_eq!(replayed, personal_pin);

    // Conflicting idempotency key rejected
    let conflict = fx
        .search_pins
        .create_pin(CreatePinCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            scope: RoomPinScope::Personal,
            target_kind: RoomPinTargetKind::Contribution,
            target_id: m2.contribution.contribution_id.clone(),
            label: Some("Different label".to_owned()),
            idempotency_key: Some(idem("idem-personal-pin-01")),
            now: "2026-02-01T10:20:06Z".to_owned(),
        })
        .await
        .expect_err("conflicting idempotency key");
    assert!(matches!(
        conflict,
        SearchPinsError::Conflict {
            code: RoomConflictCode::ConflictingIdempotencyKey
        }
    ));

    // No shared pin.updated event emitted for personal pin
    let events_after_personal: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM durable_events WHERE room_id = ? AND event_type = 'pin.updated'",
    )
    .bind(room_id.as_str())
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(events_after_personal, events_before_personal);

    // Owner cannot see member's personal pin, and cannot delete it
    let owner_list = fx
        .search_pins
        .list_pins(ListPinsQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: "2026-02-01T10:21:00Z".to_owned(),
        })
        .await
        .expect("owner list pins");
    assert!(owner_list.personal_pins.is_empty());

    let owner_del_personal = fx
        .search_pins
        .delete_pin(DeletePinCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            pin_id: personal_pin.pin_id.clone(),
            now: "2026-02-01T10:21:00Z".to_owned(),
        })
        .await
        .expect_err("owner cannot delete another user's personal pin");
    assert!(matches!(owner_del_personal, SearchPinsError::NotFound));

    // 2. Non-owner attempt to create shared room pin fails with Forbidden
    let non_owner_shared = fx
        .search_pins
        .create_pin(CreatePinCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            scope: RoomPinScope::Room,
            target_kind: RoomPinTargetKind::Contribution,
            target_id: m2.contribution.contribution_id.clone(),
            label: Some("Unauthorized shared pin".to_owned()),
            idempotency_key: None,
            now: "2026-02-01T10:22:00Z".to_owned(),
        })
        .await
        .expect_err("non-owner shared pin must fail");
    assert!(matches!(non_owner_shared, SearchPinsError::Forbidden));

    // 3. Viewer attempting to pin an item below their history boundary fails with Forbidden
    let hidden_pin = fx
        .search_pins
        .create_pin(CreatePinCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            scope: RoomPinScope::Personal,
            target_kind: RoomPinTargetKind::Contribution,
            target_id: m1.contribution.contribution_id.clone(),
            label: None,
            idempotency_key: None,
            now: "2026-02-01T10:22:30Z".to_owned(),
        })
        .await
        .expect_err("viewer cannot pin item below history boundary");
    assert!(matches!(hidden_pin, SearchPinsError::Forbidden));

    // 4. Owner creates two shared room pins: one on m1 (pre-boundary) and one on m2 (post-boundary)
    let shared_m1 = fx
        .search_pins
        .create_pin(CreatePinCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            scope: RoomPinScope::Room,
            target_kind: RoomPinTargetKind::Contribution,
            target_id: m1.contribution.contribution_id.clone(),
            label: Some("Baseline".to_owned()),
            idempotency_key: Some(idem("idem-shared-m1-01")),
            now: "2026-02-01T10:23:00Z".to_owned(),
        })
        .await
        .expect("owner shared pin m1");
    let shared_m2 = fx
        .search_pins
        .create_pin(CreatePinCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            scope: RoomPinScope::Room,
            target_kind: RoomPinTargetKind::Contribution,
            target_id: m2.contribution.contribution_id.clone(),
            label: Some("Updated".to_owned()),
            idempotency_key: Some(idem("idem-shared-m2-01")),
            now: "2026-02-01T10:24:00Z".to_owned(),
        })
        .await
        .expect("owner shared pin m2");

    // Viewer list_pins withholds shared_m1 (below viewer_boundary) and returns shared_m2
    let viewer_pins = fx
        .search_pins
        .list_pins(ListPinsQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            now: "2026-02-01T10:25:00Z".to_owned(),
        })
        .await
        .expect("viewer list pins");
    assert_eq!(viewer_pins.history_visible_from_seq, viewer_boundary);
    assert!(viewer_pins.personal_pins.is_empty());
    assert_eq!(viewer_pins.room_pins.len(), 1);
    assert_eq!(viewer_pins.room_pins[0].pin_id, shared_m2.pin_id);

    // MessageStore reflects pinned_by_me / pinned_in_room accurately for member
    let member_msgs = fx
        .messages
        .list_messages(ListMessagesQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            root_contribution_id: None,
            cursor: None,
            limit: None,
            now: "2026-02-01T10:25:00Z".to_owned(),
        })
        .await
        .expect("member list messages");
    let m2_view = member_msgs
        .items
        .iter()
        .find(|c| c.contribution_id == m2.contribution.contribution_id)
        .expect("m2 in list");
    assert!(m2_view.pinned_by_me);
    assert!(m2_view.pinned_in_room);

    // 5. Non-owner attempt to delete shared room pin fails with Forbidden
    let non_owner_del = fx
        .search_pins
        .delete_pin(DeletePinCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            pin_id: shared_m2.pin_id.clone(),
            now: "2026-02-01T10:26:00Z".to_owned(),
        })
        .await
        .expect_err("non-owner cannot delete shared room pin");
    assert!(matches!(non_owner_del, SearchPinsError::Forbidden));

    // 6. Owner deletes shared_m2 -> emits durable pin.updated (action = unpinned, revision = 2)
    let del_res = fx
        .search_pins
        .delete_pin(DeletePinCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            pin_id: shared_m2.pin_id.clone(),
            now: "2026-02-01T10:27:00Z".to_owned(),
        })
        .await
        .expect("owner deletes shared pin");
    assert!(del_res.removed);
    assert_eq!(del_res.scope, "room");
    assert_eq!(del_res.revision, 2);
    assert!(del_res.room_revision >= 1);

    // Verify durable pin.updated events match entity_id & entity_revision contract
    let pin_events: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT entity_id, entity_revision, payload_json \
         FROM durable_events \
         WHERE room_id = ? AND event_type = 'pin.updated' \
         ORDER BY room_sequence ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(&fx.pool)
    .await
    .expect("load pin.updated events");
    assert_eq!(pin_events.len(), 3); // shared_m1 pinned, shared_m2 pinned, shared_m2 unpinned
    assert_eq!(pin_events[0].0, shared_m1.pin_id);
    assert_eq!(pin_events[0].1, 1);
    assert_eq!(pin_events[1].0, shared_m2.pin_id);
    assert_eq!(pin_events[1].1, 1);
    assert_eq!(pin_events[2].0, shared_m2.pin_id);
    assert_eq!(pin_events[2].1, 2);
    let unpinned_payload: serde_json::Value = serde_json::from_str(&pin_events[2].2).unwrap();
    assert_eq!(unpinned_payload["action"], "unpinned");
    assert_eq!(unpinned_payload["revision"], 2);
    assert_eq!(unpinned_payload["pin_id"], shared_m2.pin_id);
    assert_eq!(unpinned_payload["scope"], "room");

    // Verify EventStore can still authorize and read events cleanly
    fx.events
        .authorize_room(&pid("prn_owner_human"), &room_id)
        .await
        .expect("owner authorized for events");

    // 7. Archived room allows reads/search/list_pins, rejects pin mutations with RoomReadOnly
    let room_rev = current_room_revision(&fx.pool, &room_id).await;
    fx.lifecycle
        .archive_room(ArchiveRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            expected_revision: room_rev,
            reason: None,
            idempotency_key: Some(idem("idem-archive-pins-01")),
            now: "2026-02-01T10:30:00Z".to_owned(),
        })
        .await
        .expect("archive room");

    let archived_list = fx
        .search_pins
        .list_pins(ListPinsQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            now: "2026-02-01T10:31:00Z".to_owned(),
        })
        .await
        .expect("archived room list_pins allowed");
    assert_eq!(archived_list.room_pins.len(), 1);

    let archived_create = fx
        .search_pins
        .create_pin(CreatePinCommand {
            room_id,
            actor_principal_id: pid("prn_owner_human"),
            scope: RoomPinScope::Room,
            target_kind: RoomPinTargetKind::Contribution,
            target_id: m2.contribution.contribution_id,
            label: None,
            idempotency_key: None,
            now: "2026-02-01T10:32:00Z".to_owned(),
        })
        .await
        .expect_err("archived room pin create must fail");
    assert!(matches!(
        archived_create,
        SearchPinsError::Conflict {
            code: RoomConflictCode::RoomReadOnly
        }
    ));
}
