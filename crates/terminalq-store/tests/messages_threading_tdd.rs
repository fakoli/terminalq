//! Durable store TDD suite for message persistence, one-level root/parent
//! threading, separate audience/responder addressing resolution, broadcast
//! preview bounds, atomic scheduling intent + idempotency commits, and history
//! boundary enforcement (`terminalq-02-rooms:T206`).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::addressing::{AddressingMode, AddressingSelection, ContributionId};
use terminalq_domain::identity::{PrincipalId, PrincipalKind};
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::membership::{HistoryBoundaryMode, RoomMembershipRole};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomExecutionLimits, RoomKind, RoomReplyPolicy};
use terminalq_store::membership::{
    AcceptInvitationCommand, CreateInvitationCommand, MembershipStore,
};
use terminalq_store::messages::{
    BotContributionKind, ContributionStance, CreateMessageCommand, ListMessagesQuery, MessageStore,
    MessageStoreError, PersistBotMessageCommand, PreviewMessageCommand,
};
use terminalq_store::migrations;
use terminalq_store::room_lifecycle::{
    ArchiveRoomCommand, CreateRoomCommand, RoomConflictCode, RoomLifecycleStore, RoomProfile,
    UpdateRoomCommand,
};
use terminalq_store::startup;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct StoreFixture {
    pool: SqlitePool,
    lifecycle: RoomLifecycleStore,
    membership: MembershipStore,
    messages: MessageStore,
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
        "terminalq-store-messages-{label}-{}-{seq}",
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
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z'),
             ('prn_atlas_bot', 'bot', 'ATLAS', '2026-01-10T09:00:00Z'),
             ('prn_mara_bot', 'bot', 'MARA', '2026-01-10T09:00:00Z'),
             ('prn_observer_bot', 'bot', 'OBSERVER', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let membership = MembershipStore::new(pool.clone()).with_shared_human_rooms_enabled(true);
    let messages = MessageStore::new(pool.clone());
    StoreFixture {
        pool,
        lifecycle,
        membership,
        messages,
        root,
    }
}

fn pid(value: &str) -> PrincipalId {
    PrincipalId::parse(value).expect("valid principal id")
}

fn idem(value: &str) -> IdempotencyKey {
    IdempotencyKey::parse(value).expect("valid idempotency key")
}

async fn set_member_handle(pool: &SqlitePool, room_id: &RoomId, principal_id: &str, handle: &str) {
    sqlx::query("UPDATE room_member_details SET handle = ? WHERE room_id = ? AND principal_id = ?")
        .bind(handle)
        .bind(room_id.as_str())
        .bind(principal_id)
        .execute(pool)
        .await
        .expect("update member handle");
}

#[allow(clippy::too_many_arguments)]
async fn invite_and_accept(
    membership: &MembershipStore,
    room_id: &RoomId,
    invitee: &str,
    kind: PrincipalKind,
    role: RoomMembershipRole,
    history_mode: HistoryBoundaryMode,
    key_prefix: &str,
    now: &str,
) {
    let inv = membership
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid(invitee),
            invitee_kind: kind,
            room_role: role,
            history_mode,
            history_visible_from_seq: match history_mode {
                HistoryBoundaryMode::FutureOnly => None,
                HistoryBoundaryMode::ExplicitRange => Some(0),
            },
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: Some(kind == PrincipalKind::Bot),
            expected_roster_revision: None,
            idempotency_key: idem(&format!("{key_prefix}_inv")),
            now: now.to_owned(),
        })
        .await
        .expect("create invitation");
    let inv_id = terminalq_domain::membership::InvitationId::parse(&inv.invitation_id)
        .expect("valid invitation id");
    membership
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: inv_id,
            actor_principal_id: pid(invitee),
            confirm_role_and_boundary: true,
            invitation_code: Some(inv.invitation_code),
            idempotency_key: idem(&format!("{key_prefix}_acc")),
            now: now.to_owned(),
        })
        .await
        .expect("accept invitation");
}

async fn create_room_with_bots(
    fixture: &StoreFixture,
    title: &str,
    bots: &[&str],
    kind: RoomKind,
    key: &str,
    now: &str,
) -> RoomId {
    let detail = fixture
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: title.to_owned(),
            purpose: Some("Message & addressing test room".to_owned()),
            profile: RoomProfile::NightWire,
            room_kind: kind,
            preset_id: None,
            initial_bot_principal_ids: bots.iter().map(|b| pid(b)).collect(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: if kind == RoomKind::Temporary {
                Some(24)
            } else {
                None
            },
            acknowledge_temporary_exceptions: kind == RoomKind::Temporary,
            idempotency_key: idem(key),
            now: now.to_owned(),
        })
        .await
        .expect("create room");
    RoomId::parse(detail.room.room_id).expect("valid room id")
}

#[tokio::test]
async fn preview_separates_audience_and_responders_enforces_explicit_default_and_ignores_display_filter()
 {
    let fixture = open_fixture("preview_defaults").await;
    let now = "2026-01-15T10:00:00Z";
    let room_id = create_room_with_bots(
        &fixture,
        "Earnings Desk",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        "idem_room_preview_1",
        now,
    )
    .await;
    invite_and_accept(
        &fixture.membership,
        &room_id,
        "prn_observer_bot",
        PrincipalKind::Bot,
        RoomMembershipRole::Viewer,
        HistoryBoundaryMode::ExplicitRange,
        "obs_join",
        now,
    )
    .await;
    set_member_handle(&fixture.pool, &room_id, "prn_quill_bot", "@quill").await;
    set_member_handle(&fixture.pool, &room_id, "prn_vigil_bot", "@vigil").await;
    set_member_handle(&fixture.pool, &room_id, "prn_observer_bot", "@observer").await;

    let msg_count_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    let event_count_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(&fixture.pool)
            .await
            .unwrap();

    // 1. Default policy (explicit_only): unaddressed post yields silence while showing full audience.
    let silent = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Noting Q4 margin trajectory for the record.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            active_display_filter_principal_ids: Vec::new(),
            now: now.to_owned(),
        })
        .await
        .expect("silent preview succeeds");

    assert_eq!(silent.addressing_mode, "default_policy");
    assert_eq!(silent.audience.len(), 4);
    assert!(silent.responders.is_empty());
    assert_eq!(silent.estimated_bot_runs, 0);
    assert!(silent.display_filter_ignored);
    assert!(!silent.broadcast_bound_exceeded);
    assert!(silent.ambiguous_mentions.is_empty());

    // 2. Display filter invariance: filtering UI to a single bot never alters audience or responders.
    let filtered = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Check @vigil exposure on single-name concentration.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            active_display_filter_principal_ids: vec![pid("prn_quill_bot")],
            now: now.to_owned(),
        })
        .await
        .expect("mention preview with display filter succeeds");
    let unfiltered = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Check @vigil exposure on single-name concentration.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            active_display_filter_principal_ids: Vec::new(),
            now: now.to_owned(),
        })
        .await
        .expect("mention preview without filter succeeds");
    assert_eq!(filtered, unfiltered);
    assert_eq!(filtered.audience.len(), 4);
    assert_eq!(filtered.responders.len(), 1);
    assert_eq!(filtered.responders[0].principal_id, "prn_vigil_bot");
    assert_eq!(filtered.responders[0].reason, "mention");
    assert_eq!(filtered.estimated_bot_runs, 1);

    // 3. Selecting a viewer bot includes it in audience (ineligible) and never schedules a run.
    let viewer_sel = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "FYI for observer.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::ExplicitSelection,
                selected_principal_ids: vec![pid("prn_observer_bot")],
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            active_display_filter_principal_ids: Vec::new(),
            now: now.to_owned(),
        })
        .await
        .expect("viewer selection preview succeeds");
    assert!(viewer_sel.responders.is_empty());
    let obs_entry = viewer_sel
        .audience
        .iter()
        .find(|r| r.principal_id == "prn_observer_bot")
        .expect("observer in audience");
    assert!(!obs_entry.eligible_to_respond);
    assert!(obs_entry.excluded_reason.is_some());

    // Preview is strictly read-only: zero messages or events mutated.
    let msg_count_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    let event_count_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(msg_count_before, msg_count_after);
    assert_eq!(event_count_before, event_count_after);
}

#[tokio::test]
async fn coordinator_opt_in_replies_to_unaddressed_posts_and_explicit_selections_override_it() {
    let fixture = open_fixture("coordinator_opt_in").await;
    let now = "2026-01-15T10:05:00Z";
    let room_id = create_room_with_bots(
        &fixture,
        "Coordinator Room",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        "idem_room_coord_1",
        now,
    )
    .await;
    set_member_handle(&fixture.pool, &room_id, "prn_quill_bot", "@quill").await;
    set_member_handle(&fixture.pool, &room_id, "prn_vigil_bot", "@vigil").await;

    let detail = fixture
        .lifecycle
        .get_room_detail(&pid("prn_owner_human"), &room_id, now)
        .await
        .expect("get room detail");

    // Opt in to coordinator_opt_in with QUILL as coordinator.
    let updated = fixture
        .lifecycle
        .update_room(UpdateRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            title: None,
            purpose: None,
            reply_policy: Some(
                RoomReplyPolicy::new(
                    terminalq_domain::room_policy::RoomReplyPolicyMode::CoordinatorOptIn,
                    Some(pid("prn_quill_bot")),
                    true,
                    true,
                )
                .expect("valid coordinator policy"),
            ),
            execution_limits: None,
            expected_revision: detail.room.revision,
            expected_policy_revision: Some(detail.policy.policy_revision),
            idempotency_key: Some(idem("idem_coord_policy_1")),
            now: now.to_owned(),
        })
        .await
        .expect("update to coordinator_opt_in");

    // Unaddressed post routes to coordinator.
    let unaddressed = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "What changed in the overnight filing?".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            active_display_filter_principal_ids: Vec::new(),
            now: now.to_owned(),
        })
        .await
        .expect("coordinator preview");
    assert_eq!(unaddressed.policy_revision, updated.policy.policy_revision);
    assert_eq!(unaddressed.responders.len(), 1);
    assert_eq!(unaddressed.responders[0].principal_id, "prn_quill_bot");
    assert_eq!(unaddressed.responders[0].reason, "coordinator_policy");

    // Explicit @mention overrides coordinator default.
    let overridden = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Ask @vigil directly about concentration limits.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            active_display_filter_principal_ids: Vec::new(),
            now: now.to_owned(),
        })
        .await
        .expect("mention override preview");
    assert_eq!(overridden.responders.len(), 1);
    assert_eq!(overridden.responders[0].principal_id, "prn_vigil_bot");
    assert_eq!(overridden.responders[0].reason, "mention");

    // Explicit selection overrides coordinator default.
    let selected = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Check credit risk.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::ExplicitSelection,
                selected_principal_ids: vec![pid("prn_vigil_bot")],
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            active_display_filter_principal_ids: Vec::new(),
            now: now.to_owned(),
        })
        .await
        .expect("selection override preview");
    assert_eq!(selected.responders.len(), 1);
    assert_eq!(selected.responders[0].principal_id, "prn_vigil_bot");
    assert_eq!(selected.responders[0].reason, "selected");
}

#[tokio::test]
async fn broadcast_preview_bounds_and_confirmation_fail_closed() {
    let fixture = open_fixture("broadcast_bounds").await;
    let now = "2026-01-15T10:10:00Z";
    let room_id = create_room_with_bots(
        &fixture,
        "Broadcast Room",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        "idem_room_bcast_1",
        now,
    )
    .await;
    let detail = fixture
        .lifecycle
        .get_room_detail(&pid("prn_owner_human"), &room_id, now)
        .await
        .expect("detail");

    // Preview succeeds BEFORE confirmation and lists the bounded eligible bots.
    let preview = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Compare views on earnings.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::Broadcast,
                selected_principal_ids: Vec::new(),
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            active_display_filter_principal_ids: Vec::new(),
            now: now.to_owned(),
        })
        .await
        .expect("broadcast preview");
    assert!(!preview.broadcast_bound_exceeded);
    assert_eq!(preview.estimated_bot_runs, 2);
    assert_eq!(preview.responders.len(), 2);
    assert!(preview.responders.iter().all(|r| r.reason == "broadcast"));

    // Send without confirmation fails validation.
    let unconfirmed = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Compare views on earnings.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::Broadcast,
                selected_principal_ids: Vec::new(),
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: detail.policy.roster_revision,
            expected_policy_revision: detail.policy.policy_revision,
            idempotency_key: idem("idem_bcast_unconfirmed"),
            now: now.to_owned(),
        })
        .await
        .expect_err("unconfirmed broadcast must fail validation");
    assert!(matches!(unconfirmed, MessageStoreError::Validation(_)));

    // Lower max_bot_replies_per_message to 1 while 2 bots are active -> bound exceeded!
    let tightened = fixture
        .lifecycle
        .update_room(UpdateRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            title: None,
            purpose: None,
            reply_policy: None,
            execution_limits: Some(
                RoomExecutionLimits::new(1, 1, 2, 6, 16, 32_000, 60).expect("valid limits"),
            ),
            expected_revision: detail.room.revision,
            expected_policy_revision: Some(detail.policy.policy_revision),
            idempotency_key: Some(idem("idem_tighten_bcast")),
            now: now.to_owned(),
        })
        .await
        .expect("tighten limits");

    let exceeded_preview = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Broadcast over limit.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::Broadcast,
                selected_principal_ids: Vec::new(),
                mention_handles: Vec::new(),
                broadcast_confirmed: true,
                desk_convened: false,
                humans_only: false,
            },
            active_display_filter_principal_ids: Vec::new(),
            now: now.to_owned(),
        })
        .await
        .expect("exceeded broadcast preview");
    assert!(exceeded_preview.broadcast_bound_exceeded);
    assert!(exceeded_preview.responders.is_empty());
    assert_eq!(exceeded_preview.estimated_bot_runs, 0);

    let exceeded_create = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Broadcast over limit.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::Broadcast,
                selected_principal_ids: Vec::new(),
                mention_handles: Vec::new(),
                broadcast_confirmed: true,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: tightened.policy.roster_revision,
            expected_policy_revision: tightened.policy.policy_revision,
            idempotency_key: idem("idem_bcast_over_limit"),
            now: now.to_owned(),
        })
        .await
        .expect_err("broadcast exceeding ceiling must fail closed");
    assert!(matches!(
        exceeded_create,
        MessageStoreError::Conflict {
            code: RoomConflictCode::BudgetExceeded
        }
    ));
}

#[tokio::test]
async fn atomic_commit_idempotent_replay_conflicts_ambiguous_mentions_and_queue_order() {
    let fixture = open_fixture("atomic_commit").await;
    let now = "2026-01-15T10:15:00Z";
    let room_id = create_room_with_bots(
        &fixture,
        "Atomic Desk",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        "idem_room_atomic_1",
        now,
    )
    .await;
    set_member_handle(&fixture.pool, &room_id, "prn_quill_bot", "@quill").await;
    set_member_handle(&fixture.pool, &room_id, "prn_vigil_bot", "@vigil").await;

    let detail = fixture
        .lifecycle
        .get_room_detail(&pid("prn_owner_human"), &room_id, now)
        .await
        .expect("detail");
    let roster_rev = detail.policy.roster_revision;
    let policy_rev = detail.policy.policy_revision;

    // 1. Atomic create with 2 addressed bots commits message, search doc, turn, 2 runs & 4 events.
    let cmd = CreateMessageCommand {
        room_id: room_id.clone(),
        actor_principal_id: pid("prn_owner_human"),
        body: "Review AAPL guidance with @quill and @vigil.".to_owned(),
        parent_contribution_id: None,
        addressing: AddressingSelection::default(),
        starter_id: Some("str_aapl_earnings".to_owned()),
        expected_roster_revision: roster_rev,
        expected_policy_revision: policy_rev,
        idempotency_key: idem("idem_msg_commit_01"),
        now: now.to_owned(),
    };
    let created = fixture
        .messages
        .create_message(cmd.clone())
        .await
        .expect("atomic create succeeds");
    assert!(!created.idempotent_replay);
    assert_eq!(created.contribution.order, 1);
    assert_eq!(created.contribution.addressed_principal_ids.len(), 2);
    let turn = created.turn.as_ref().expect("turn scheduled");
    assert_eq!(turn.status, "queued");
    assert_eq!(turn.runs.len(), 2);
    assert_eq!(turn.runs[0].queue_position, Some(1));
    assert_eq!(turn.runs[1].queue_position, Some(1));
    assert_eq!(turn.budget_usage.bot_replies_used, 2);
    assert_eq!(turn.budget_usage.runs_used, 2);
    assert_eq!(
        created.contribution.turn_id.as_deref(),
        Some(turn.turn_id.as_str())
    );

    // Verify FTS5 search index was updated atomically.
    let fts_hits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_search_fts WHERE room_search_fts MATCH 'guidance'",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(fts_hits, 1);

    // Verify durable events emitted: message.created, turn.updated, 2x bot.run.updated.
    let event_types: Vec<String> = sqlx::query_scalar(
        "SELECT event_type FROM durable_events \
         WHERE room_id = ? AND event_type IN ('message.created', 'turn.updated', 'bot.run.updated') \
         ORDER BY room_sequence ASC",
    )
    .bind(room_id.as_str())
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        event_types,
        vec![
            "message.created",
            "turn.updated",
            "bot.run.updated",
            "bot.run.updated",
        ]
    );

    // 2. Identical retry returns exact original result with idempotent_replay = true and zero duplicates.
    let mut retry_cmd = cmd.clone();
    retry_cmd.now = "2026-01-15T10:15:05Z".to_owned();
    let replayed = fixture
        .messages
        .create_message(retry_cmd)
        .await
        .expect("idempotent replay succeeds");
    assert!(replayed.idempotent_replay);
    assert_eq!(
        replayed.contribution.contribution_id,
        created.contribution.contribution_id
    );
    assert_eq!(replayed.turn, created.turn);
    assert_eq!(replayed.watermark, created.watermark);

    let msg_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?")
        .bind(room_id.as_str())
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(msg_count, 1);

    // 3. Conflicting key (different body) fails closed with ConflictingIdempotencyKey.
    let mut conflict_cmd = cmd.clone();
    conflict_cmd.body = "Different question under same key.".to_owned();
    let conflict_err = fixture
        .messages
        .create_message(conflict_cmd)
        .await
        .expect_err("conflicting key must fail closed");
    assert!(matches!(
        conflict_err,
        MessageStoreError::Conflict {
            code: RoomConflictCode::ConflictingIdempotencyKey
        }
    ));

    // 4. Stale expected_roster_revision & expected_policy_revision fail closed.
    let mut stale_roster = cmd.clone();
    stale_roster.idempotency_key = idem("idem_msg_stale_roster");
    stale_roster.expected_roster_revision = roster_rev + 1;
    assert!(matches!(
        fixture.messages.create_message(stale_roster).await,
        Err(MessageStoreError::Conflict {
            code: RoomConflictCode::StaleRosterRevision
        })
    ));

    let mut stale_policy = cmd.clone();
    stale_policy.idempotency_key = idem("idem_msg_stale_policy");
    stale_policy.expected_policy_revision = policy_rev + 1;
    assert!(matches!(
        fixture.messages.create_message(stale_policy).await,
        Err(MessageStoreError::Conflict {
            code: RoomConflictCode::StalePolicyRevision
        })
    ));

    // 5. Second queued message for @quill increments queue_position to 2 in filing order (R010).
    let second = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Second follow-up for @quill.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            starter_id: None,
            expected_roster_revision: roster_rev,
            expected_policy_revision: policy_rev,
            idempotency_key: idem("idem_msg_commit_02"),
            now: "2026-01-15T10:16:00Z".to_owned(),
        })
        .await
        .expect("second queued turn succeeds");
    assert_eq!(
        second.turn.as_ref().unwrap().runs[0].queue_position,
        Some(2)
    );

    // 6. Ambiguous mention: preview surfaces ambiguous_mentions without broadening; create fails 409.
    set_member_handle(&fixture.pool, &room_id, "prn_quill_bot", "@analyst").await;
    set_member_handle(&fixture.pool, &room_id, "prn_vigil_bot", "@analyst").await;

    let ambig_preview = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Ask @analyst to check liquidity.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            active_display_filter_principal_ids: Vec::new(),
            now: "2026-01-15T10:17:00Z".to_owned(),
        })
        .await
        .expect("ambiguous preview reports conflict cleanly");
    assert_eq!(ambig_preview.ambiguous_mentions, vec!["@analyst"]);
    assert!(ambig_preview.responders.is_empty());
    assert_eq!(ambig_preview.estimated_bot_runs, 0);

    let ambig_create = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Ask @analyst to check liquidity.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            starter_id: None,
            expected_roster_revision: roster_rev,
            expected_policy_revision: policy_rev,
            idempotency_key: idem("idem_msg_ambig_01"),
            now: "2026-01-15T10:17:00Z".to_owned(),
        })
        .await
        .expect_err("ambiguous mention commit must fail closed with 409");
    assert!(matches!(
        ambig_create,
        MessageStoreError::Conflict {
            code: RoomConflictCode::StaleRosterRevision
        }
    ));

    // Confirm SQLite integrity & durable event retention floors remain valid.
    migrations::inspect(&fixture.pool)
        .await
        .expect("schema and retention floors remain valid");
}

#[tokio::test]
async fn one_level_threading_preserves_original_root_supports_bot_dispatches_and_never_replaces_messages()
 {
    let fixture = open_fixture("threading").await;
    let now = "2026-01-15T10:20:00Z";
    let room_id = create_room_with_bots(
        &fixture,
        "Thread Room",
        &["prn_quill_bot", "prn_vigil_bot"],
        RoomKind::Persistent,
        "idem_room_thread_1",
        now,
    )
    .await;
    let other_room_id = create_room_with_bots(
        &fixture,
        "Other Room",
        &[],
        RoomKind::Persistent,
        "idem_room_thread_other",
        now,
    )
    .await;
    let detail = fixture
        .lifecycle
        .get_room_detail(&pid("prn_owner_human"), &room_id, now)
        .await
        .expect("detail");

    // Root human message M1.
    let m1 = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "How resilient is Q4 free cash flow?".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            starter_id: None,
            expected_roster_revision: detail.policy.roster_revision,
            expected_policy_revision: detail.policy.policy_revision,
            idempotency_key: idem("idem_thread_m1"),
            now: now.to_owned(),
        })
        .await
        .expect("M1 created");
    assert!(m1.contribution.root_contribution_id.is_none());
    assert!(m1.contribution.parent_contribution_id.is_none());
    assert!(m1.turn.is_none());
    let m1_id = ContributionId::parse(&m1.contribution.contribution_id).unwrap();

    // Attributed bot dissent dispatch D1 replying to M1 (R015, R011: never schedules new turns).
    let d1 = fixture
        .messages
        .persist_bot_message(PersistBotMessageCommand {
            room_id: room_id.clone(),
            bot_principal_id: pid("prn_vigil_bot"),
            kind: BotContributionKind::Dispatch,
            title: "Concentration Risk Dissent".to_owned(),
            summary: "Single-customer exposure exceeds mandate threshold.".to_owned(),
            body: "DISSENT: Backlog relies 38% on one buyer; stress scenario cuts FCF 22%."
                .to_owned(),
            stance: Some(ContributionStance::Challenges),
            dissent: true,
            evidence_ids: vec!["evd_filing_10q".to_owned()],
            linked_contribution_ids: vec![m1_id.clone()],
            latency_ms: Some(14_000),
            latency_display: Some("14s".to_owned()),
            query: None,
            parent_contribution_id: Some(m1_id.clone()),
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            now: "2026-01-15T10:20:30Z".to_owned(),
        })
        .await
        .expect("D1 persisted");
    assert_eq!(d1.kind, "dispatch");
    assert_eq!(d1.stance.as_deref(), Some("challenges"));
    assert_eq!(d1.dissent, Some(true));
    assert_eq!(d1.evidence_ids, vec!["evd_filing_10q"]);
    assert_eq!(d1.root_contribution_id.as_deref(), Some(m1_id.as_str()));
    assert_eq!(d1.parent_contribution_id.as_deref(), Some(m1_id.as_str()));
    let d1_id = ContributionId::parse(&d1.contribution_id).unwrap();

    // Human follow-up M2 replying to reply D1 -> stays under original root M1, links parent D1!
    let m2 = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "What would change that dissent conclusion?".to_owned(),
            parent_contribution_id: Some(d1_id.clone()),
            addressing: AddressingSelection {
                mode: AddressingMode::ExplicitSelection,
                selected_principal_ids: vec![pid("prn_vigil_bot")],
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: detail.policy.roster_revision,
            expected_policy_revision: detail.policy.policy_revision,
            idempotency_key: idem("idem_thread_m2"),
            now: "2026-01-15T10:21:00Z".to_owned(),
        })
        .await
        .expect("M2 created");
    assert_eq!(
        m2.contribution.root_contribution_id.as_deref(),
        Some(m1_id.as_str())
    );
    assert_eq!(
        m2.contribution.parent_contribution_id.as_deref(),
        Some(d1_id.as_str())
    );
    assert_eq!(
        m2.turn.as_ref().unwrap().root_contribution_id,
        m1_id.as_str()
    );
    let m2_id = ContributionId::parse(&m2.contribution.contribution_id).unwrap();

    // Depth-3 reply M3 to M2 still stays under original root M1!
    let m3 = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Also check covenant headroom.".to_owned(),
            parent_contribution_id: Some(m2_id.clone()),
            addressing: AddressingSelection::default(),
            starter_id: None,
            expected_roster_revision: detail.policy.roster_revision,
            expected_policy_revision: detail.policy.policy_revision,
            idempotency_key: idem("idem_thread_m3"),
            now: "2026-01-15T10:22:00Z".to_owned(),
        })
        .await
        .expect("M3 created");
    assert_eq!(
        m3.contribution.root_contribution_id.as_deref(),
        Some(m1_id.as_str())
    );
    assert_eq!(
        m3.contribution.parent_contribution_id.as_deref(),
        Some(m2_id.as_str())
    );

    // Cross-room parent fails closed with NotFound without leaking existence.
    let cross_room_err = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: other_room_id,
            actor_principal_id: pid("prn_owner_human"),
            body: "Attempt cross-room reply.".to_owned(),
            parent_contribution_id: Some(m1_id.clone()),
            addressing: AddressingSelection::default(),
            starter_id: None,
            expected_roster_revision: 0,
            expected_policy_revision: 0,
            idempotency_key: idem("idem_cross_room_parent"),
            now: "2026-01-15T10:23:00Z".to_owned(),
        })
        .await
        .expect_err("cross-room parent must fail");
    assert!(matches!(cross_room_err, MessageStoreError::NotFound));

    // All 4 messages persist intact without replacing prior messages.
    let listed = fixture
        .messages
        .list_messages(ListMessagesQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            root_contribution_id: Some(m1_id.clone()),
            cursor: None,
            limit: Some(50),
            now: "2026-01-15T10:24:00Z".to_owned(),
        })
        .await
        .expect("list thread messages");
    assert_eq!(listed.total_visible, 4);
    assert_eq!(listed.items.len(), 4);
    assert_eq!(listed.items[0].contribution_id, m1_id.as_str());
    assert_eq!(listed.items[1].contribution_id, d1_id.as_str());
    assert_eq!(listed.items[2].contribution_id, m2_id.as_str());
    assert_eq!(
        listed.items[3].contribution_id,
        m3.contribution.contribution_id
    );
}

#[tokio::test]
async fn history_boundary_omits_restricted_parent_and_rejects_viewer_archived_and_expired_writes() {
    let fixture = open_fixture("boundaries_and_roles").await;
    let now = "2026-01-15T10:30:00Z";
    let room_id = create_room_with_bots(
        &fixture,
        "Restricted Room",
        &["prn_quill_bot"],
        RoomKind::Persistent,
        "idem_room_bound_1",
        now,
    )
    .await;

    // Owner posts early secret message M1 BEFORE member joins.
    let m1 = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Confidential pre-join memo: alpha thesis.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            starter_id: None,
            expected_roster_revision: 0,
            expected_policy_revision: 0,
            idempotency_key: idem("idem_bound_m1"),
            now: now.to_owned(),
        })
        .await
        .expect("M1");
    let m1_id = ContributionId::parse(&m1.contribution.contribution_id).unwrap();

    // Invite peer member with future_only boundary AND viewer with future_only boundary.
    invite_and_accept(
        &fixture.membership,
        &room_id,
        "prn_member_human",
        PrincipalKind::Human,
        RoomMembershipRole::Member,
        HistoryBoundaryMode::FutureOnly,
        "peer_bound",
        "2026-01-15T10:31:00Z",
    )
    .await;
    invite_and_accept(
        &fixture.membership,
        &room_id,
        "prn_viewer_human",
        PrincipalKind::Human,
        RoomMembershipRole::Viewer,
        HistoryBoundaryMode::FutureOnly,
        "view_bound",
        "2026-01-15T10:31:00Z",
    )
    .await;

    // Bot posts post-join dispatch D2 linking back to pre-boundary M1.
    let d2 = fixture
        .messages
        .persist_bot_message(PersistBotMessageCommand {
            room_id: room_id.clone(),
            bot_principal_id: pid("prn_quill_bot"),
            kind: BotContributionKind::Dispatch,
            title: "Post-join Dispatch".to_owned(),
            summary: "Public follow-up summary.".to_owned(),
            body: "Post-join analysis visible to new members.".to_owned(),
            stance: Some(ContributionStance::Supports),
            dissent: false,
            evidence_ids: vec!["evd_post_join".to_owned()],
            linked_contribution_ids: vec![m1_id.clone()],
            latency_ms: Some(500),
            latency_display: Some("1s".to_owned()),
            query: None,
            parent_contribution_id: Some(m1_id.clone()),
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            now: "2026-01-15T10:32:00Z".to_owned(),
        })
        .await
        .expect("D2");
    let d2_id = ContributionId::parse(&d2.contribution_id).unwrap();

    // Peer member previews reply to pre-boundary M1: text & author MUST be omitted!
    let restricted_preview = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            body: "Follow-up after join.".to_owned(),
            parent_contribution_id: Some(m1_id.clone()),
            addressing: AddressingSelection::default(),
            active_display_filter_principal_ids: Vec::new(),
            now: "2026-01-15T10:33:00Z".to_owned(),
        })
        .await
        .expect("preview against restricted parent");
    let parent_sum = restricted_preview
        .parent_summary
        .expect("parent summary included");
    assert!(parent_sum.restricted_by_history_boundary);
    assert!(parent_sum.author.is_none());
    assert!(parent_sum.excerpt.is_none());

    // Peer member previews reply to in-boundary D2: text & author visible!
    let visible_preview = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            body: "Replying to visible dispatch.".to_owned(),
            parent_contribution_id: Some(d2_id.clone()),
            addressing: AddressingSelection::default(),
            active_display_filter_principal_ids: Vec::new(),
            now: "2026-01-15T10:33:00Z".to_owned(),
        })
        .await
        .expect("preview against visible parent");
    let vis_sum = visible_preview.parent_summary.expect("parent summary");
    assert!(!vis_sum.restricted_by_history_boundary);
    assert_eq!(
        vis_sum.author.as_ref().unwrap().principal_id,
        "prn_quill_bot"
    );
    assert_eq!(
        vis_sum.excerpt.as_deref(),
        Some("Public follow-up summary.")
    );
    assert_eq!(vis_sum.root_contribution_id, m1_id.as_str());

    // Peer member's message list omits M1 AND strips M1 from D2.linked_contribution_ids!
    let peer_list = fixture
        .messages
        .list_messages(ListMessagesQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            root_contribution_id: None,
            cursor: None,
            limit: Some(50),
            now: "2026-01-15T10:34:00Z".to_owned(),
        })
        .await
        .expect("peer list");
    assert_eq!(peer_list.total_visible, 1);
    assert_eq!(peer_list.items.len(), 1);
    assert_eq!(peer_list.items[0].contribution_id, d2.contribution_id);
    assert!(peer_list.items[0].linked_contribution_ids.is_none());

    // Viewer cannot preview or create messages (Forbidden), CAN list visible messages.
    let detail = fixture
        .lifecycle
        .get_room_detail(&pid("prn_owner_human"), &room_id, "2026-01-15T10:34:00Z")
        .await
        .expect("detail");
    assert!(matches!(
        fixture
            .messages
            .preview_message(PreviewMessageCommand {
                room_id: room_id.clone(),
                actor_principal_id: pid("prn_viewer_human"),
                body: "Viewer attempt.".to_owned(),
                parent_contribution_id: None,
                addressing: AddressingSelection::default(),
                active_display_filter_principal_ids: Vec::new(),
                now: "2026-01-15T10:34:00Z".to_owned(),
            })
            .await,
        Err(MessageStoreError::Forbidden)
    ));
    assert!(matches!(
        fixture
            .messages
            .create_message(CreateMessageCommand {
                room_id: room_id.clone(),
                actor_principal_id: pid("prn_viewer_human"),
                body: "Viewer attempt.".to_owned(),
                parent_contribution_id: None,
                addressing: AddressingSelection::default(),
                starter_id: None,
                expected_roster_revision: detail.policy.roster_revision,
                expected_policy_revision: detail.policy.policy_revision,
                idempotency_key: idem("idem_viewer_denied"),
                now: "2026-01-15T10:34:00Z".to_owned(),
            })
            .await,
        Err(MessageStoreError::Forbidden)
    ));
    let viewer_list = fixture
        .messages
        .list_messages(ListMessagesQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_viewer_human"),
            root_contribution_id: None,
            cursor: None,
            limit: Some(50),
            now: "2026-01-15T10:34:00Z".to_owned(),
        })
        .await
        .expect("viewer can list permitted messages");
    assert_eq!(viewer_list.items.len(), 1);

    // Archived room blocks preview and create with RoomReadOnly while preserving reads.
    fixture
        .lifecycle
        .archive_room(ArchiveRoomCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            reason: Some("Closing coverage".to_owned()),
            expected_revision: detail.room.revision,
            idempotency_key: Some(idem("idem_archive_bound")),
            now: "2026-01-15T10:35:00Z".to_owned(),
        })
        .await
        .expect("archive room");
    assert!(matches!(
        fixture
            .messages
            .preview_message(PreviewMessageCommand {
                room_id: room_id.clone(),
                actor_principal_id: pid("prn_owner_human"),
                body: "Post-archive attempt.".to_owned(),
                parent_contribution_id: None,
                addressing: AddressingSelection::default(),
                active_display_filter_principal_ids: Vec::new(),
                now: "2026-01-15T10:36:00Z".to_owned(),
            })
            .await,
        Err(MessageStoreError::Conflict {
            code: RoomConflictCode::RoomReadOnly
        })
    ));
    assert!(matches!(
        fixture
            .messages
            .create_message(CreateMessageCommand {
                room_id: room_id.clone(),
                actor_principal_id: pid("prn_owner_human"),
                body: "Post-archive attempt.".to_owned(),
                parent_contribution_id: None,
                addressing: AddressingSelection::default(),
                starter_id: None,
                expected_roster_revision: detail.policy.roster_revision,
                expected_policy_revision: detail.policy.policy_revision,
                idempotency_key: idem("idem_archived_write"),
                now: "2026-01-15T10:36:00Z".to_owned(),
            })
            .await,
        Err(MessageStoreError::Conflict {
            code: RoomConflictCode::RoomReadOnly
        })
    ));
    let archived_list = fixture
        .messages
        .list_messages(ListMessagesQuery {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            root_contribution_id: None,
            cursor: None,
            limit: Some(50),
            now: "2026-01-15T10:36:00Z".to_owned(),
        })
        .await
        .expect("archived room still allows authorized reads");
    assert_eq!(archived_list.total_visible, 2);

    // Expired temporary room denies preview, create (RoomExpired) and list (RoomExpired).
    let temp_room = create_room_with_bots(
        &fixture,
        "Temp Scratchpad",
        &["prn_quill_bot"],
        RoomKind::Temporary,
        "idem_temp_room_1",
        "2026-01-15T10:00:00Z",
    )
    .await;
    let after_expiry = "2026-01-16T10:01:00Z";
    assert!(matches!(
        fixture
            .messages
            .preview_message(PreviewMessageCommand {
                room_id: temp_room.clone(),
                actor_principal_id: pid("prn_owner_human"),
                body: "After expiry.".to_owned(),
                parent_contribution_id: None,
                addressing: AddressingSelection::default(),
                active_display_filter_principal_ids: Vec::new(),
                now: after_expiry.to_owned(),
            })
            .await,
        Err(MessageStoreError::Conflict {
            code: RoomConflictCode::RoomExpired
        })
    ));
    assert!(matches!(
        fixture
            .messages
            .create_message(CreateMessageCommand {
                room_id: temp_room.clone(),
                actor_principal_id: pid("prn_owner_human"),
                body: "After expiry.".to_owned(),
                parent_contribution_id: None,
                addressing: AddressingSelection::default(),
                starter_id: None,
                expected_roster_revision: 0,
                expected_policy_revision: 0,
                idempotency_key: idem("idem_expired_write"),
                now: after_expiry.to_owned(),
            })
            .await,
        Err(MessageStoreError::Conflict {
            code: RoomConflictCode::RoomExpired
        })
    ));
    assert!(matches!(
        fixture
            .messages
            .list_messages(ListMessagesQuery {
                room_id: temp_room,
                actor_principal_id: pid("prn_owner_human"),
                root_contribution_id: None,
                cursor: None,
                limit: Some(50),
                now: after_expiry.to_owned(),
            })
            .await,
        Err(MessageStoreError::RoomExpired)
    ));
}

#[tokio::test]
async fn humans_only_messages_trigger_zero_bots_and_are_excluded_from_bot_context() {
    let fixture = open_fixture("humans_only_isolation").await;
    let now = "2026-01-15T11:00:00Z";
    let room_id = create_room_with_bots(
        &fixture,
        "Humans Isolation Room",
        &["prn_quill_bot"],
        RoomKind::Persistent,
        "idem_room_humans_iso",
        now,
    )
    .await;

    // Invite a second human member so we verify both humans see the message.
    invite_and_accept(
        &fixture.membership,
        &room_id,
        "prn_member_human",
        PrincipalKind::Human,
        RoomMembershipRole::Member,
        HistoryBoundaryMode::ExplicitRange,
        "peer_human_iso",
        "2026-01-15T11:00:10Z",
    )
    .await;

    let detail = fixture
        .lifecycle
        .get_room_detail(&pid("prn_owner_human"), &room_id, "2026-01-15T11:00:20Z")
        .await
        .expect("room detail");

    // 1. Preview a humans_only message even when the body contains @quill and @desk.
    let preview = fixture
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Private human note mentioning @quill and @desk: secret salary budget $123k."
                .to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::DefaultPolicy,
                selected_principal_ids: Vec::new(),
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: true,
            },
            active_display_filter_principal_ids: Vec::new(),
            now: "2026-01-15T11:00:30Z".to_owned(),
        })
        .await
        .expect("humans-only preview");
    assert!(preview.humans_only);
    assert_eq!(preview.estimated_bot_runs, 0);
    assert!(preview.responders.is_empty());
    assert!(
        preview.audience.iter().all(|r| r.kind == "human"),
        "humans-only audience must exclude all bots"
    );
    assert_eq!(preview.audience.len(), 2);

    // 2. Send the humans-only message: schedules zero turns/bot runs.
    let secret_msg = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Private human note mentioning @quill and @desk: secret salary budget $123k."
                .to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::DefaultPolicy,
                selected_principal_ids: Vec::new(),
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: true,
            },
            starter_id: None,
            expected_roster_revision: detail.policy.roster_revision,
            expected_policy_revision: detail.policy.policy_revision,
            idempotency_key: idem("idem_humans_only_secret"),
            now: "2026-01-15T11:00:40Z".to_owned(),
        })
        .await
        .expect("humans-only create");
    assert!(secret_msg.turn.is_none());
    assert_eq!(secret_msg.contribution.humans_only, Some(true));
    assert!(secret_msg.contribution.addressed_principal_ids.is_empty());
    assert!(
        secret_msg
            .contribution
            .audience
            .iter()
            .all(|p| p.kind == "human")
    );
    let secret_id = ContributionId::parse(&secret_msg.contribution.contribution_id).unwrap();

    // 3. Send a normal (humans + bots) message replying to the humans-only message.
    let public_msg = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "@quill summarize what we discussed in this room.".to_owned(),
            parent_contribution_id: Some(secret_id),
            addressing: AddressingSelection {
                mode: AddressingMode::DefaultPolicy,
                selected_principal_ids: Vec::new(),
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: detail.policy.roster_revision,
            expected_policy_revision: detail.policy.policy_revision,
            idempotency_key: idem("idem_humans_only_followup"),
            now: "2026-01-15T11:01:00Z".to_owned(),
        })
        .await
        .expect("normal follow-up create");
    assert!(public_msg.turn.is_some());
    assert_eq!(public_msg.contribution.humans_only, None);

    // 4. Bot context assembly MUST exclude the humans-only message AND mask its parent excerpt!
    let bot_ctx = fixture
        .membership
        .assemble_bounded_bot_context(&pid("prn_quill_bot"), &room_id, 100, "2026-01-15T11:01:05Z")
        .await
        .expect("assemble bounded bot context");
    assert_eq!(bot_ctx.messages.len(), 1);
    assert_eq!(
        bot_ctx.messages[0].contribution_id,
        public_msg.contribution.contribution_id
    );
    assert!(
        !bot_ctx
            .messages
            .iter()
            .any(|m| m.body.contains("secret salary budget")),
        "bot context must never include humans-only message body"
    );
    let parent_summary = bot_ctx.messages[0]
        .parent_summary
        .as_ref()
        .expect("restricted parent placeholder");
    assert!(parent_summary.restricted_by_history_boundary);
    assert!(parent_summary.excerpt.is_none());
    assert!(parent_summary.author.is_none());

    // 5. Humans still see both messages (with humans_only badge on the first).
    let listed = fixture
        .messages
        .list_messages(ListMessagesQuery {
            room_id,
            actor_principal_id: pid("prn_member_human"),
            root_contribution_id: None,
            cursor: None,
            limit: Some(50),
            now: "2026-01-15T11:01:10Z".to_owned(),
        })
        .await
        .expect("human lists messages");
    assert_eq!(listed.items.len(), 2);
    assert_eq!(listed.items[0].humans_only, Some(true));
    assert_eq!(listed.items[1].humans_only, None);
}
