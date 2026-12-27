//! Integration TDD suite for room-profile `reply_policy` defaults (`PRD-09 D003`),
//! fail-closed `coordinator_opt_in` validation, and non-destructive row-aligned
//! `RebriefComparisonSummary` (`v(N-1) -> vN`) deltas (`terminalq-09-runtime-live-wiring:T909`).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::addressing::AddressingSelection;
use terminalq_domain::identity::{PrincipalId, PrincipalKind};
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::membership::{HistoryBoundaryMode, InvitationId, RoomMembershipRole};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomKind, RoomReplyPolicy, RoomReplyPolicyMode};
use terminalq_store::membership::{
    AcceptInvitationCommand, CreateInvitationCommand, MembershipStore,
};
use terminalq_store::messages::{
    BriefingVersionRecord, MessageStore, MessageStoreError, PreviewMessageCommand,
    PublishBriefingVersionCommand, RebriefComparisonSummaryRecord, RebriefDeltaFieldKey,
    RebriefDeltaRowRecord, compute_rebrief_comparison_summary_record,
};
use terminalq_store::room_lifecycle::{
    CreateRoomCommand, DEFAULT_NIGHT_WIRE_COORDINATOR_PRINCIPAL_ID, RoomLifecycleError,
    RoomLifecycleStore, RoomProfile, RoomReplyPolicyRecord, default_reply_policy_for_profile,
    is_contract_identifier,
};
use terminalq_store::startup;

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "terminalq-room-policy-rebrief-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create test dir");
        Self(path)
    }

    fn db_path(&self) -> PathBuf {
        self.0.join("store.sqlite3")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct StoreFixture {
    pool: SqlitePool,
    lifecycle: RoomLifecycleStore,
    membership: MembershipStore,
    messages: MessageStore,
}

async fn open_seeded_fixture(path: &Path) -> StoreFixture {
    let pool = startup::open_local(path, false)
        .await
        .expect("open migrated sqlite store");
    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Desk Owner', '2026-01-10T09:00:00Z'),
             ('prn_member_human', 'human', 'Peer Analyst', '2026-01-10T09:00:00Z'),
             ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z'),
             ('prn_atlas_bot', 'bot', 'ATLAS', '2026-01-10T09:00:00Z'),
             ('prn_mara_bot', 'bot', 'MARA', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('prn_ledger_bot', 'bot', 'LEDGER', '2026-01-10T09:00:00Z'),
             ('prn_viewer_bot', 'bot', 'OBSERVER', '2026-01-10T09:00:00Z'),
             ('prn_unlisted_bot', 'bot', 'UNLISTED', '2026-01-10T09:00:00Z');",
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
    }
}

fn pid(raw: &str) -> PrincipalId {
    PrincipalId::parse(raw).expect("valid principal id")
}

fn idem(raw: &str) -> IdempotencyKey {
    IdempotencyKey::parse(raw).expect("valid idempotency key")
}

fn night_wire_roster() -> Vec<PrincipalId> {
    vec![
        pid("prn_atlas_bot"),
        pid("prn_mara_bot"),
        pid("prn_vigil_bot"),
        pid("prn_quill_bot"),
        pid("prn_ledger_bot"),
    ]
}

#[tokio::test]
async fn room_profile_reply_policy_defaults_apply_coordinator_opt_in_for_night_wire_and_explicit_only_for_general()
 {
    let dir = TestDir::new("profile-defaults");
    let db_path = dir.db_path();
    let fx = open_seeded_fixture(&db_path).await;
    let now = "2026-12-22T22:00:00Z";

    // Pure helper matches D003 directly.
    let nw_default = default_reply_policy_for_profile(RoomProfile::NightWire, &night_wire_roster());
    assert_eq!(nw_default.mode(), RoomReplyPolicyMode::CoordinatorOptIn);
    assert_eq!(
        nw_default
            .coordinator_principal_id()
            .map(PrincipalId::as_str),
        Some(DEFAULT_NIGHT_WIRE_COORDINATOR_PRINCIPAL_ID)
    );
    let general_default =
        default_reply_policy_for_profile(RoomProfile::General, &night_wire_roster());
    assert_eq!(general_default.mode(), RoomReplyPolicyMode::ExplicitOnly);
    assert_eq!(general_default.coordinator_principal_id(), None);

    // 1. Newly created Personal Desk (`night_wire`) room defaults to `coordinator_opt_in`
    //    with `ATLAS` (`prn_atlas_bot`) as coordinator when no explicit override is supplied.
    let personal_desk = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Personal Night Wire Desk".to_owned(),
            purpose: Some("Solo portfolio briefing desk.".to_owned()),
            profile: RoomProfile::NightWire,
            room_kind: RoomKind::Persistent,
            preset_id: Some("preset_night_wire".to_owned()),
            initial_bot_principal_ids: night_wire_roster(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_nw_default_0001"),
            now: now.to_owned(),
        })
        .await
        .expect("create personal night wire desk");
    assert_eq!(personal_desk.room.profile, RoomProfile::NightWire);
    assert_eq!(personal_desk.policy.reply_policy.mode, "coordinator_opt_in");
    assert_eq!(
        personal_desk
            .policy
            .reply_policy
            .coordinator_principal_id
            .as_deref(),
        Some(DEFAULT_NIGHT_WIRE_COORDINATOR_PRINCIPAL_ID)
    );
    assert!(personal_desk.policy.reply_policy.allow_broadcast);
    assert!(personal_desk.policy.reply_policy.allow_handoffs);

    // Plain solo question in the Personal Desk convenes ATLAS automatically.
    let personal_room_id = RoomId::parse(&personal_desk.room.room_id).expect("valid room id");
    let solo_preview = fx
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: personal_room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "How exposed am I to AAPL into earnings?".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            active_display_filter_principal_ids: Vec::new(),
            now: now.to_owned(),
        })
        .await
        .expect("preview solo question");
    assert_eq!(solo_preview.responders.len(), 1);
    assert_eq!(
        solo_preview.responders[0].principal_id,
        DEFAULT_NIGHT_WIRE_COORDINATOR_PRINCIPAL_ID
    );
    assert_eq!(solo_preview.responders[0].reason, "coordinator_policy");

    // 2. Newly created Shared / General room defaults to `explicit_only` even when
    //    `ATLAS` is present in `initial_bot_principal_ids`.
    let shared_room = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Shared Investment Committee".to_owned(),
            purpose: Some("Multi-human research room.".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: night_wire_roster(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_gen_default_0001"),
            now: now.to_owned(),
        })
        .await
        .expect("create shared general room");
    assert_eq!(shared_room.room.profile, RoomProfile::General);
    assert_eq!(shared_room.policy.reply_policy.mode, "explicit_only");
    assert_eq!(
        shared_room.policy.reply_policy.coordinator_principal_id,
        None
    );

    // Unaddressed message in Shared / General room stays silent (0 bot responders).
    let shared_room_id = RoomId::parse(&shared_room.room.room_id).expect("valid room id");
    let shared_preview = fx
        .messages
        .preview_message(PreviewMessageCommand {
            room_id: shared_room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Noting Q4 margin trajectory for the team.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection::default(),
            active_display_filter_principal_ids: Vec::new(),
            now: now.to_owned(),
        })
        .await
        .expect("preview shared room note");
    assert!(shared_preview.responders.is_empty());
    assert_eq!(shared_preview.estimated_bot_runs, 0);

    // 3. Reopen from disk to prove defaults persist across restart.
    fx.pool.close().await;
    let reopened = open_seeded_fixture(&db_path).await;
    let personal_after = reopened
        .lifecycle
        .get_room_detail(&pid("prn_owner_human"), &personal_room_id, now)
        .await
        .expect("reload personal desk");
    assert_eq!(
        personal_after.policy.reply_policy.mode,
        "coordinator_opt_in"
    );
    assert_eq!(
        personal_after
            .policy
            .reply_policy
            .coordinator_principal_id
            .as_deref(),
        Some(DEFAULT_NIGHT_WIRE_COORDINATOR_PRINCIPAL_ID)
    );
    let shared_after = reopened
        .lifecycle
        .get_room_detail(&pid("prn_owner_human"), &shared_room_id, now)
        .await
        .expect("reload shared room");
    assert_eq!(shared_after.policy.reply_policy.mode, "explicit_only");
    assert_eq!(
        shared_after.policy.reply_policy.coordinator_principal_id,
        None
    );

    reopened.pool.close().await;
}

#[tokio::test]
async fn explicit_reply_policy_overrides_are_honored_for_both_profiles() {
    let dir = TestDir::new("explicit-overrides");
    let fx = open_seeded_fixture(&dir.db_path()).await;
    let now = "2026-12-22T22:05:00Z";

    // Explicit `explicit_only` override on a Personal Desk (`night_wire`) room.
    let quiet_desk = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Quiet Night Wire".to_owned(),
            purpose: None,
            profile: RoomProfile::NightWire,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: night_wire_roster(),
            reply_policy: Some(RoomReplyPolicy::explicit_only(false, true)),
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_override_nw_0001"),
            now: now.to_owned(),
        })
        .await
        .expect("explicit_only override on night_wire");
    assert_eq!(quiet_desk.policy.reply_policy.mode, "explicit_only");
    assert_eq!(
        quiet_desk.policy.reply_policy.coordinator_principal_id,
        None
    );
    assert!(!quiet_desk.policy.reply_policy.allow_broadcast);
    assert!(quiet_desk.policy.reply_policy.allow_handoffs);

    // Explicit `coordinator_opt_in` override on a Shared / General room.
    let coord_general = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Coordinated General Room".to_owned(),
            purpose: None,
            profile: RoomProfile::General,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot"), pid("prn_vigil_bot")],
            reply_policy: Some(
                RoomReplyPolicy::new(
                    RoomReplyPolicyMode::CoordinatorOptIn,
                    Some(pid("prn_quill_bot")),
                    true,
                    false,
                )
                .expect("valid coordinator policy"),
            ),
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_override_gen_0001"),
            now: now.to_owned(),
        })
        .await
        .expect("coordinator_opt_in override on general");
    assert_eq!(coord_general.policy.reply_policy.mode, "coordinator_opt_in");
    assert_eq!(
        coord_general
            .policy
            .reply_policy
            .coordinator_principal_id
            .as_deref(),
        Some("prn_quill_bot")
    );
    assert!(coord_general.policy.reply_policy.allow_broadcast);
    assert!(!coord_general.policy.reply_policy.allow_handoffs);

    fx.pool.close().await;
}

#[tokio::test]
async fn coordinator_opt_in_without_valid_coordinator_fails_closed_without_altering_room_state() {
    let dir = TestDir::new("fail-closed-coordinator");
    let fx = open_seeded_fixture(&dir.db_path()).await;
    let now = "2026-12-22T22:10:00Z";

    // 1. Wire-level `RoomReplyPolicyRecord::try_to_domain` fails closed on omitted,
    //    blank, and malformed coordinator IDs for `coordinator_opt_in`.
    let missing_coord = RoomReplyPolicyRecord {
        mode: "coordinator_opt_in".to_owned(),
        coordinator_principal_id: None,
        allow_broadcast: true,
        allow_handoffs: true,
    };
    let err = missing_coord
        .try_to_domain()
        .expect_err("omitted coordinator_principal_id must fail");
    match err {
        RoomLifecycleError::Validation(errs) => {
            assert_eq!(errs[0].field, "reply_policy.coordinator_principal_id");
            assert_eq!(errs[0].code, "required");
        }
        other => panic!("expected Validation error, got {other:?}"),
    }

    for invalid_coord in ["", "   ", "INVALID_UPPER", "bad id with spaces"] {
        let bad_record = RoomReplyPolicyRecord {
            mode: "coordinator_opt_in".to_owned(),
            coordinator_principal_id: Some(invalid_coord.to_owned()),
            allow_broadcast: true,
            allow_handoffs: true,
        };
        let err = bad_record
            .try_to_domain()
            .expect_err("blank or malformed coordinator must fail closed");
        match err {
            RoomLifecycleError::Validation(errs) => {
                assert_eq!(errs[0].field, "reply_policy.coordinator_principal_id");
                assert_eq!(errs[0].code, "invalid_identifier");
            }
            other => panic!("expected Validation error for {invalid_coord:?}, got {other:?}"),
        }
    }

    // 2. Create room with explicit_only default and invite a viewer-role bot to prove
    //    every invalid coordinator update leaves room state, revision, and events untouched.
    let room = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Guarded Room".to_owned(),
            purpose: Some("Immutable under invalid policy mutations.".to_owned()),
            profile: RoomProfile::General,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot")],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_guarded_create_0001"),
            now: now.to_owned(),
        })
        .await
        .expect("create guarded room");
    let room_id = RoomId::parse(&room.room.room_id).expect("valid room id");

    // Invite `prn_viewer_bot` as a viewer bot so we also verify viewers cannot be coordinator.
    let inv = fx
        .membership
        .create_invitation(CreateInvitationCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_viewer_bot"),
            invitee_kind: PrincipalKind::Bot,
            room_role: RoomMembershipRole::Viewer,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: Some(true),
            expected_roster_revision: None,
            idempotency_key: idem("idem_inv_viewer_bot_01"),
            now: now.to_owned(),
        })
        .await
        .expect("invite viewer bot");
    let inv_id = InvitationId::parse(&inv.invitation_id).expect("valid invitation id");
    fx.membership
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: inv_id,
            actor_principal_id: pid("prn_viewer_bot"),
            confirm_role_and_boundary: true,
            invitation_code: Some(inv.invitation_code),
            idempotency_key: idem("idem_acc_viewer_bot_01"),
            now: now.to_owned(),
        })
        .await
        .expect("accept viewer bot");

    let baseline = fx
        .lifecycle
        .get_room_detail(&pid("prn_owner_human"), &room_id, now)
        .await
        .expect("load baseline room detail");
    let baseline_events: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(&fx.pool)
            .await
            .expect("count baseline events");

    // Invalid coordinator updates: None, blank, malformed, human principal, non-member bot, viewer bot.
    let invalid_updates = vec![
        (None, "required"),
        (Some(String::new()), "invalid_identifier"),
        (Some("   ".to_owned()), "invalid_identifier"),
        (Some("BAD COORD".to_owned()), "invalid_identifier"),
        (Some("prn_owner_human".to_owned()), "unknown_coordinator"),
        (Some("prn_unlisted_bot".to_owned()), "unknown_coordinator"),
        (Some("prn_viewer_bot".to_owned()), "unknown_coordinator"),
    ];

    for (idx, (coord_opt, expected_code)) in invalid_updates.into_iter().enumerate() {
        let err = fx
            .lifecycle
            .update_reply_policy_record(
                room_id.clone(),
                pid("prn_owner_human"),
                RoomReplyPolicyRecord {
                    mode: "coordinator_opt_in".to_owned(),
                    coordinator_principal_id: coord_opt,
                    allow_broadcast: true,
                    allow_handoffs: true,
                },
                baseline.room.revision,
                Some(baseline.policy.policy_revision),
                Some(idem(&format!("idem_bad_coord_upd_{idx:02}"))),
                "2026-12-22T22:11:00Z".to_owned(),
            )
            .await
            .expect_err("invalid coordinator_opt_in update must fail closed");
        match err {
            RoomLifecycleError::Validation(errs) => {
                assert_eq!(errs[0].field, "reply_policy.coordinator_principal_id");
                assert_eq!(errs[0].code, expected_code);
            }
            other => panic!("expected Validation({expected_code}), got {other:?}"),
        }

        // Verify room state, revision, policy_revision, and durable_events are completely unchanged.
        let after = fx
            .lifecycle
            .get_room_detail(&pid("prn_owner_human"), &room_id, "2026-12-22T22:11:00Z")
            .await
            .expect("reload room after rejected update");
        assert_eq!(after.room.revision, baseline.room.revision);
        assert_eq!(
            after.policy.policy_revision,
            baseline.policy.policy_revision
        );
        assert_eq!(after.policy.reply_policy, baseline.policy.reply_policy);
        let events_after: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE room_id = ?")
                .bind(room_id.as_str())
                .fetch_one(&fx.pool)
                .await
                .expect("count events after rejected update");
        assert_eq!(events_after, baseline_events);
    }

    // 3. Direct SQLite CHECK constraint also blocks coordinator_opt_in with NULL coordinator.
    let sql_err = sqlx::query(
        "UPDATE room_settings \
         SET reply_policy_mode = 'coordinator_opt_in', coordinator_principal_id = NULL \
         WHERE room_id = ?",
    )
    .bind(room_id.as_str())
    .execute(&fx.pool)
    .await
    .expect_err("SQLite CHECK constraint must reject coordinator_opt_in without coordinator");
    assert!(sql_err.to_string().contains("CHECK constraint failed"));

    // 4. Creating a room with a coordinator bot not in `initial_bot_principal_ids` fails closed
    //    without inserting any room row.
    let rooms_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rooms")
        .fetch_one(&fx.pool)
        .await
        .expect("count rooms before");
    let create_err = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Invalid Coordinator Create".to_owned(),
            purpose: None,
            profile: RoomProfile::NightWire,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot")],
            reply_policy: Some(
                RoomReplyPolicy::new(
                    RoomReplyPolicyMode::CoordinatorOptIn,
                    Some(pid("prn_atlas_bot")),
                    true,
                    true,
                )
                .expect("domain policy"),
            ),
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_bad_create_coord_01"),
            now: now.to_owned(),
        })
        .await
        .expect_err("coordinator absent from initial roster must fail closed");
    assert!(matches!(create_err, RoomLifecycleError::Validation(_)));
    let rooms_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rooms")
        .fetch_one(&fx.pool)
        .await
        .expect("count rooms after");
    assert_eq!(rooms_after, rooms_before);

    fx.pool.close().await;
}

#[tokio::test]
async fn rebrief_comparison_summary_computes_row_aligned_deltas_and_preserves_prior_briefings_immutably()
 {
    let dir = TestDir::new("rebrief-deltas");
    let db_path = dir.db_path();
    let fx = open_seeded_fixture(&db_path).await;

    let room = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Night Wire Re-Brief Desk".to_owned(),
            purpose: Some("Mandate re-brief delta tracking.".to_owned()),
            profile: RoomProfile::NightWire,
            room_kind: RoomKind::Persistent,
            preset_id: Some("preset_night_wire".to_owned()),
            initial_bot_principal_ids: night_wire_roster(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_rebrief_desk_0001"),
            now: "2026-12-22T22:00:00Z".to_owned(),
        })
        .await
        .expect("create night wire room");
    let room_id = RoomId::parse(&room.room.room_id).expect("valid room id");

    // 1. Publish v1 briefing under Balanced (15% cap · 10Y · US+DM).
    let v1 = fx
        .messages
        .publish_briefing_version(PublishBriefingVersionCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            artifact_id: "brief_nw_0001".to_owned(),
            mandate_artifact_id: "mandate_nw_0001".to_owned(),
            mandate_summary: "Balanced · 15% cap · 10Y · US+DM".to_owned(),
            risk_band: Some("balanced".to_owned()),
            stance_label: "HOLD & TRIM".to_owned(),
            move_summary: "trim ≈ $17,200".to_owned(),
            window_label: "into strength, before 06 Jan".to_owned(),
            cap_breach_summary: "AAPL 22.1% — 7.1 pts over 15% cap".to_owned(),
            cap_over_tenths_pct: Some(71),
            dissent_summary:
                "VIGIL dissents — Trim before the print rather than waiting for strength."
                    .to_owned(),
            now: "2026-12-22T22:15:00Z".to_owned(),
        })
        .await
        .expect("publish v1 briefing");
    assert_eq!(v1.briefing.version, 1);
    assert_eq!(v1.briefing.supersedes_briefing_artifact_id, None);
    assert!(v1.comparison.is_none());

    // 2. Publish v2 briefing after Risk Band change (Balanced -> Conservative · 10% cap).
    let v2 = fx
        .messages
        .publish_briefing_version(PublishBriefingVersionCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            artifact_id: "brief_nw_0002".to_owned(),
            mandate_artifact_id: "mandate_nw_0002".to_owned(),
            mandate_summary: "Conservative · 10% cap · 10Y · US+DM".to_owned(),
            risk_band: Some("conservative".to_owned()),
            stance_label: "CAP NOW".to_owned(),
            move_summary: "trim ≈ $29,350".to_owned(),
            window_label: "before 06 Jan print".to_owned(),
            cap_breach_summary: "AAPL 22.1% — 12.1 pts over 10% cap".to_owned(),
            cap_over_tenths_pct: Some(121),
            dissent_summary:
                "VIGIL dissents — Execute the full $29,350 trim immediately; MSFT also breaches 10%."
                    .to_owned(),
            now: "2026-12-22T22:30:00Z".to_owned(),
        })
        .await
        .expect("publish v2 briefing");
    assert_eq!(v2.briefing.version, 2);
    assert_eq!(
        v2.briefing.supersedes_briefing_artifact_id.as_deref(),
        Some("brief_nw_0001")
    );

    let cmp_v1_v2 = v2
        .comparison
        .as_ref()
        .expect("v2 re-brief must emit RebriefComparisonSummary");
    assert!(is_contract_identifier(&cmp_v1_v2.comparison_id));
    assert!(cmp_v1_v2.comparison_id.starts_with("cmp_v1_v2_"));
    assert_eq!(cmp_v1_v2.room_id, room_id.as_str());
    assert_eq!(cmp_v1_v2.previous_briefing_artifact_id, "brief_nw_0001");
    assert_eq!(cmp_v1_v2.current_briefing_artifact_id, "brief_nw_0002");
    assert_eq!(cmp_v1_v2.previous_version, 1);
    assert_eq!(cmp_v1_v2.current_version, 2);
    assert_eq!(cmp_v1_v2.mandate_artifact_id, "mandate_nw_0002");
    assert_eq!(cmp_v1_v2.created_at, "2026-12-22T22:30:00Z");

    // Exact canonical 6-row alignment matching `contracts/openapi.yaml`.
    let keys: Vec<RebriefDeltaFieldKey> = cmp_v1_v2.rows.iter().map(|r| r.field_key).collect();
    assert_eq!(keys, RebriefDeltaFieldKey::ALL);
    assert_eq!(cmp_v1_v2.changed_field_keys(), RebriefDeltaFieldKey::ALL);
    assert!(cmp_v1_v2.has_changes());

    let mandate_row = cmp_v1_v2
        .row(RebriefDeltaFieldKey::Mandate)
        .expect("mandate row");
    assert_eq!(mandate_row.field_label, "Mandate");
    assert_eq!(
        mandate_row.previous_value,
        "Balanced · 15% cap · 10Y · US+DM"
    );
    assert_eq!(
        mandate_row.current_value,
        "Conservative · 10% cap · 10Y · US+DM"
    );
    assert!(mandate_row.changed);
    assert_eq!(mandate_row.delta_badge.as_deref(), Some("tighter cap"));

    let stance_row = cmp_v1_v2
        .row(RebriefDeltaFieldKey::Stance)
        .expect("stance row");
    assert_eq!(stance_row.previous_value, "HOLD & TRIM");
    assert_eq!(stance_row.current_value, "CAP NOW");
    assert!(stance_row.changed);
    assert_eq!(stance_row.delta_badge.as_deref(), Some("stance shifted"));

    let move_row = cmp_v1_v2.row(RebriefDeltaFieldKey::Move).expect("move row");
    assert_eq!(move_row.previous_value, "trim ≈ $17,200");
    assert_eq!(move_row.current_value, "trim ≈ $29,350");
    assert!(move_row.changed);
    assert_eq!(move_row.delta_badge.as_deref(), Some("sizing updated"));

    let cap_row = cmp_v1_v2
        .row(RebriefDeltaFieldKey::CapBreach)
        .expect("cap_breach row");
    assert_eq!(cap_row.previous_value, "AAPL 22.1% — 7.1 pts over 15% cap");
    assert_eq!(cap_row.current_value, "AAPL 22.1% — 12.1 pts over 10% cap");
    assert!(cap_row.changed);
    assert_eq!(cap_row.delta_badge.as_deref(), Some("+5.0 pts"));

    // Wire JSON matches `contracts/openapi.yaml` field names strictly.
    let wire_json = serde_json::to_value(cmp_v1_v2).expect("serialize comparison summary");
    assert_eq!(wire_json["previous_version"], 1);
    assert_eq!(wire_json["current_version"], 2);
    assert_eq!(wire_json["rows"][0]["field_key"], "mandate");
    assert_eq!(wire_json["rows"][4]["field_key"], "cap_breach");
    assert_eq!(wire_json["rows"][4]["delta_badge"], "+5.0 pts");

    // Pure recomputation helper produces bit-identical output.
    let recomputed = compute_rebrief_comparison_summary_record(
        &v1.briefing,
        &v2.briefing,
        "2026-12-22T22:30:00Z",
    )
    .expect("recompute comparison");
    assert_eq!(&recomputed, cmp_v1_v2);

    // 3. Publish v3 briefing with Horizon-only change (10Y -> 5Y):
    //    only `mandate` changes; unchanged rows have `changed == false` and `delta_badge == None`.
    let v3 = fx
        .messages
        .publish_briefing_version(PublishBriefingVersionCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            artifact_id: "brief_nw_0003".to_owned(),
            mandate_artifact_id: "mandate_nw_0003".to_owned(),
            mandate_summary: "Conservative · 10% cap · 5Y · US+DM".to_owned(),
            risk_band: Some("conservative".to_owned()),
            stance_label: "CAP NOW".to_owned(),
            move_summary: "trim ≈ $29,350".to_owned(),
            window_label: "before 06 Jan print".to_owned(),
            cap_breach_summary: "AAPL 22.1% — 12.1 pts over 10% cap".to_owned(),
            cap_over_tenths_pct: Some(121),
            dissent_summary:
                "VIGIL dissents — Execute the full $29,350 trim immediately; MSFT also breaches 10%."
                    .to_owned(),
            now: "2026-12-22T22:45:00Z".to_owned(),
        })
        .await
        .expect("publish v3 briefing");
    let cmp_v2_v3 = v3
        .comparison
        .as_ref()
        .expect("v3 re-brief emits v2->v3 comparison");
    assert_eq!(cmp_v2_v3.previous_version, 2);
    assert_eq!(cmp_v2_v3.current_version, 3);
    assert_eq!(
        cmp_v2_v3.changed_field_keys(),
        vec![RebriefDeltaFieldKey::Mandate]
    );
    assert_eq!(
        cmp_v2_v3
            .row(RebriefDeltaFieldKey::Mandate)
            .and_then(|r| r.delta_badge.as_deref()),
        Some("mandate updated")
    );
    for unchanged_key in [
        RebriefDeltaFieldKey::Stance,
        RebriefDeltaFieldKey::Move,
        RebriefDeltaFieldKey::Window,
        RebriefDeltaFieldKey::CapBreach,
        RebriefDeltaFieldKey::Dissent,
    ] {
        let row = cmp_v2_v3.row(unchanged_key).expect("unchanged row");
        assert!(!row.changed, "{unchanged_key:?} must be unchanged");
        assert_eq!(row.delta_badge, None);
    }

    // 4. Attempting to overwrite immutable prior briefing `brief_nw_0001` fails closed.
    let overwrite_err = fx
        .messages
        .publish_briefing_version(PublishBriefingVersionCommand {
            room_id: room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            artifact_id: "brief_nw_0001".to_owned(),
            mandate_artifact_id: "mandate_nw_0004".to_owned(),
            mandate_summary: "Tampered v1".to_owned(),
            risk_band: Some("active".to_owned()),
            stance_label: "TAMPERED".to_owned(),
            move_summary: "none".to_owned(),
            window_label: "never".to_owned(),
            cap_breach_summary: "none".to_owned(),
            cap_over_tenths_pct: None,
            dissent_summary: "none".to_owned(),
            now: "2026-12-22T22:50:00Z".to_owned(),
        })
        .await
        .expect_err("overwriting v1 briefing must fail closed");
    assert!(matches!(overwrite_err, MessageStoreError::Validation(_)));

    // 5. Verify v1, v2, v3 and both comparisons survive a full restart verbatim.
    fx.pool.close().await;
    let reopened = open_seeded_fixture(&db_path).await;
    let preserved_v1 = reopened
        .messages
        .get_briefing_version(
            &room_id,
            &pid("prn_owner_human"),
            "brief_nw_0001",
            "2026-12-22T23:00:00Z",
        )
        .await
        .expect("v1 briefing must remain preserved verbatim");
    assert_eq!(preserved_v1, v1.briefing);

    let all_briefings = reopened
        .messages
        .list_briefing_versions(&room_id, &pid("prn_owner_human"), "2026-12-22T23:00:00Z")
        .await
        .expect("list all briefings");
    assert_eq!(all_briefings, vec![v1.briefing, v2.briefing, v3.briefing]);

    let all_comparisons = reopened
        .messages
        .list_rebrief_comparisons(&room_id, &pid("prn_owner_human"), "2026-12-22T23:00:00Z")
        .await
        .expect("list all comparisons");
    assert_eq!(all_comparisons, vec![cmp_v1_v2.clone(), cmp_v2_v3.clone()]);

    // 6. Outsiders cannot read briefings or re-brief comparisons.
    assert!(matches!(
        reopened
            .messages
            .list_rebrief_comparisons(&room_id, &pid("prn_outsider_human"), "2026-12-22T23:00:00Z")
            .await,
        Err(MessageStoreError::Forbidden)
    ));

    reopened.pool.close().await;
}

#[tokio::test]
async fn comparison_id_parity_cross_room_collision_long_diff_history_boundary_and_persist_validation()
 {
    let dir = TestDir::new("rebrief-hardening");
    let fx = open_seeded_fixture(&dir.db_path()).await;
    let now = "2026-12-22T22:00:00Z";

    // 1. Cross-crate SHA-256 `comparison_id` parity with `terminalq-finance::scenarios`.
    let golden_v1 = BriefingVersionRecord {
        artifact_id: "brief_nw_0001".to_owned(),
        room_id: "room_night_wire".to_owned(),
        version: 1,
        mandate_artifact_id: "mandate_nw_0001".to_owned(),
        supersedes_briefing_artifact_id: None,
        mandate_summary: "Balanced · 15% cap · 10Y · US+DM".to_owned(),
        risk_band: Some("balanced".to_owned()),
        stance_label: "HOLD & TRIM".to_owned(),
        move_summary: "trim ≈ $17,200".to_owned(),
        window_label: "into strength, before 06 Jan".to_owned(),
        cap_breach_summary: "AAPL 22.1% — 7.1 pts over 15% cap".to_owned(),
        cap_over_tenths_pct: Some(71),
        dissent_summary: "VIGIL dissents — trim now.".to_owned(),
        created_at: "2026-12-22T22:15:00Z".to_owned(),
    };
    let mut golden_v2 = golden_v1.clone();
    golden_v2.artifact_id = "brief_nw_0002".to_owned();
    golden_v2.version = 2;
    golden_v2.mandate_artifact_id = "mandate_nw_0002".to_owned();
    golden_v2.supersedes_briefing_artifact_id = Some("brief_nw_0001".to_owned());
    golden_v2.mandate_summary = "Conservative · 10% cap · 10Y · US+DM".to_owned();
    golden_v2.risk_band = Some("conservative".to_owned());
    let golden_cmp =
        compute_rebrief_comparison_summary_record(&golden_v1, &golden_v2, "2026-12-22T22:45:00Z")
            .expect("golden comparison");
    assert_eq!(golden_cmp.comparison_id, "cmp_v1_v2_9eba841f8e831b3a");

    // 2. Create two rooms to test cross-room duplicate `artifact_id` rejection (F-002).
    let room_a = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Room Alpha".to_owned(),
            purpose: None,
            profile: RoomProfile::NightWire,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: night_wire_roster(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_room_alpha_0001"),
            now: now.to_owned(),
        })
        .await
        .expect("create room A");
    let room_b = fx
        .lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Room Beta".to_owned(),
            purpose: None,
            profile: RoomProfile::NightWire,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: night_wire_roster(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_room_beta_0001"),
            now: now.to_owned(),
        })
        .await
        .expect("create room B");
    let room_a_id = RoomId::parse(&room_a.room.room_id).expect("room A id");
    let room_b_id = RoomId::parse(&room_b.room.room_id).expect("room B id");

    // 3. Publish >400-char v1 & v2 differing only past char 399 (F-004).
    let shared_prefix = "p".repeat(399);
    let long_dissent_v1 = format!("{shared_prefix}TAIL-ONE-V1-DIFF");
    let long_dissent_v2 = format!("{shared_prefix}TAIL-TWO-V2-DIFF");

    let v1 = fx
        .messages
        .publish_briefing_version(PublishBriefingVersionCommand {
            room_id: room_a_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            artifact_id: "brief_shared_0001".to_owned(),
            mandate_artifact_id: "mandate_a_0001".to_owned(),
            mandate_summary: "Balanced · 15% cap · 10Y · US+DM".to_owned(),
            risk_band: Some("balanced".to_owned()),
            stance_label: "HOLD & TRIM".to_owned(),
            move_summary: "trim ≈ $17,200".to_owned(),
            window_label: "before 06 Jan".to_owned(),
            cap_breach_summary: "AAPL 22.1% — 7.1 pts over 15% cap".to_owned(),
            cap_over_tenths_pct: Some(71),
            dissent_summary: long_dissent_v1.clone(),
            now: "2026-12-22T22:01:00Z".to_owned(),
        })
        .await
        .expect("publish v1 in room A");
    assert_eq!(v1.briefing.dissent_summary, long_dissent_v1);

    // Cross-room reuse of `brief_shared_0001` in Room B fails closed with Validation("artifact_id").
    let cross_room_err = fx
        .messages
        .publish_briefing_version(PublishBriefingVersionCommand {
            room_id: room_b_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            artifact_id: "brief_shared_0001".to_owned(),
            mandate_artifact_id: "mandate_b_0001".to_owned(),
            mandate_summary: "Balanced · 15% cap · 10Y · US+DM".to_owned(),
            risk_band: Some("balanced".to_owned()),
            stance_label: "HOLD & TRIM".to_owned(),
            move_summary: "trim ≈ $17,200".to_owned(),
            window_label: "before 06 Jan".to_owned(),
            cap_breach_summary: "AAPL 22.1% — 7.1 pts over 15% cap".to_owned(),
            cap_over_tenths_pct: Some(71),
            dissent_summary: "VIGIL dissents.".to_owned(),
            now: "2026-12-22T22:02:00Z".to_owned(),
        })
        .await
        .expect_err("cross-room duplicate artifact_id must fail with Validation");
    match cross_room_err {
        MessageStoreError::Validation(errs) => {
            assert_eq!(errs[0].field, "artifact_id");
            assert_eq!(errs[0].code, "duplicate_artifact");
        }
        other => panic!("expected Validation(duplicate_artifact), got {other:?}"),
    }

    // Publish v2 in Room A differing ONLY beyond char 399 of `dissent_summary`.
    let v2 = fx
        .messages
        .publish_briefing_version(PublishBriefingVersionCommand {
            room_id: room_a_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            artifact_id: "brief_a_0002".to_owned(),
            mandate_artifact_id: "mandate_a_0002".to_owned(),
            mandate_summary: "Balanced · 15% cap · 10Y · US+DM".to_owned(),
            risk_band: Some("balanced".to_owned()),
            stance_label: "HOLD & TRIM".to_owned(),
            move_summary: "trim ≈ $17,200".to_owned(),
            window_label: "before 06 Jan".to_owned(),
            cap_breach_summary: "AAPL 22.1% — 7.1 pts over 15% cap".to_owned(),
            cap_over_tenths_pct: Some(71),
            dissent_summary: long_dissent_v2.clone(),
            now: "2026-12-22T22:03:00Z".to_owned(),
        })
        .await
        .expect("publish v2 in room A");
    assert_eq!(v2.briefing.dissent_summary, long_dissent_v2);
    let cmp_long = v2.comparison.as_ref().expect("v1->v2 comparison");
    let dissent_row = cmp_long
        .row(RebriefDeltaFieldKey::Dissent)
        .expect("dissent row");
    assert!(
        dissent_row.changed,
        "values differing past char 399 must still be marked changed"
    );
    assert_eq!(dissent_row.delta_badge.as_deref(), Some("dissent updated"));
    assert_eq!(dissent_row.previous_value.chars().count(), 400);
    assert_eq!(dissent_row.current_value.chars().count(), 400);

    // 4. `future_only` invitee cannot read pre-join briefings or comparisons,
    //    sees post-join briefings, never sees comparisons referencing a pre-join briefing,
    //    and DOES see comparisons where both briefings are post-join (F-006).
    let inv = fx
        .membership
        .create_invitation(CreateInvitationCommand {
            room_id: room_a_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            invitee_principal_id: pid("prn_member_human"),
            invitee_kind: PrincipalKind::Human,
            room_role: RoomMembershipRole::Member,
            history_mode: HistoryBoundaryMode::FutureOnly,
            history_visible_from_seq: None,
            history_visible_through_seq: None,
            expires_in_hours: Some(24),
            confirm_bot_disclosure: None,
            expected_roster_revision: None,
            idempotency_key: idem("idem_inv_future_member_01"),
            now: "2026-12-22T22:04:00Z".to_owned(),
        })
        .await
        .expect("create future_only invitation");
    let inv_id = InvitationId::parse(&inv.invitation_id).expect("inv id");
    fx.membership
        .accept_invitation(AcceptInvitationCommand {
            invitation_id: inv_id,
            actor_principal_id: pid("prn_member_human"),
            confirm_role_and_boundary: true,
            invitation_code: Some(inv.invitation_code),
            idempotency_key: idem("idem_acc_future_member_01"),
            now: "2026-12-22T22:05:00Z".to_owned(),
        })
        .await
        .expect("accept future_only invitation");

    assert!(matches!(
        fx.messages
            .get_briefing_version(
                &room_a_id,
                &pid("prn_member_human"),
                "brief_shared_0001",
                "2026-12-22T22:06:00Z",
            )
            .await,
        Err(MessageStoreError::NotFound)
    ));
    assert!(
        fx.messages
            .list_briefing_versions(&room_a_id, &pid("prn_member_human"), "2026-12-22T22:06:00Z")
            .await
            .expect("list pre-join briefings")
            .is_empty()
    );
    assert!(
        fx.messages
            .list_rebrief_comparisons(&room_a_id, &pid("prn_member_human"), "2026-12-22T22:06:00Z")
            .await
            .expect("list pre-join comparisons")
            .is_empty()
    );

    // Publish post-join v3 -> member sees v3, does NOT see cmp(v2->v3) since v2 was pre-join.
    let v3 = fx
        .messages
        .publish_briefing_version(PublishBriefingVersionCommand {
            room_id: room_a_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            artifact_id: "brief_a_0003".to_owned(),
            mandate_artifact_id: "mandate_a_0003".to_owned(),
            mandate_summary: "Conservative · 10% cap · 10Y · US+DM".to_owned(),
            risk_band: Some("conservative".to_owned()),
            stance_label: "CAP NOW".to_owned(),
            move_summary: "trim ≈ $29,350".to_owned(),
            window_label: "before 06 Jan print".to_owned(),
            cap_breach_summary: "AAPL 22.1% — 12.1 pts over 10% cap".to_owned(),
            cap_over_tenths_pct: Some(121),
            dissent_summary: "VIGIL dissents — trim immediately.".to_owned(),
            now: "2026-12-22T22:07:00Z".to_owned(),
        })
        .await
        .expect("publish post-join v3");
    let member_v3 = fx
        .messages
        .get_briefing_version(
            &room_a_id,
            &pid("prn_member_human"),
            "brief_a_0003",
            "2026-12-22T22:08:00Z",
        )
        .await
        .expect("member reads post-join v3");
    assert_eq!(member_v3, v3.briefing);
    assert!(
        fx.messages
            .list_rebrief_comparisons(&room_a_id, &pid("prn_member_human"), "2026-12-22T22:08:00Z")
            .await
            .expect("comparisons with pre-join source hidden")
            .is_empty()
    );

    // Publish post-join v4 -> member sees [v3, v4] and [cmp(v3->v4)].
    let v4 = fx
        .messages
        .publish_briefing_version(PublishBriefingVersionCommand {
            room_id: room_a_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            artifact_id: "brief_a_0004".to_owned(),
            mandate_artifact_id: "mandate_a_0004".to_owned(),
            mandate_summary: "Active · 22% cap · 10Y · US+DM".to_owned(),
            risk_band: Some("active".to_owned()),
            stance_label: "HOLD THROUGH".to_owned(),
            move_summary: "within tolerance".to_owned(),
            window_label: "re-check 07 Jan".to_owned(),
            cap_breach_summary: "AAPL 22.1% — 0.1 pts over 22% cap".to_owned(),
            cap_over_tenths_pct: Some(1),
            dissent_summary: "VIGIL dissents — keep watch.".to_owned(),
            now: "2026-12-22T22:09:00Z".to_owned(),
        })
        .await
        .expect("publish post-join v4");
    let member_briefings = fx
        .messages
        .list_briefing_versions(&room_a_id, &pid("prn_member_human"), "2026-12-22T22:10:00Z")
        .await
        .expect("member lists post-join briefings");
    assert_eq!(
        member_briefings,
        vec![v3.briefing.clone(), v4.briefing.clone()]
    );
    let member_cmps = fx
        .messages
        .list_rebrief_comparisons(&room_a_id, &pid("prn_member_human"), "2026-12-22T22:10:00Z")
        .await
        .expect("member lists post-join comparisons");
    assert_eq!(
        member_cmps,
        vec![v4.comparison.clone().expect("v3->v4 comparison")]
    );

    // 5. `persist_rebrief_comparison` rejects invalid per-field IDs, duplicate field_keys,
    //    inconsistent changed/delta_badge, unknown briefing refs, and duplicate comparison_id (F-007 & F-002).
    let valid_external = RebriefComparisonSummaryRecord {
        comparison_id: "cmp_external_v3_v4".to_owned(),
        room_id: room_a_id.as_str().to_owned(),
        previous_briefing_artifact_id: "brief_a_0003".to_owned(),
        current_briefing_artifact_id: "brief_a_0004".to_owned(),
        previous_version: 3,
        current_version: 4,
        mandate_artifact_id: "mandate_a_0004".to_owned(),
        rows: vec![RebriefDeltaRowRecord {
            field_key: RebriefDeltaFieldKey::Mandate,
            field_label: "Mandate".to_owned(),
            previous_value: "Conservative · 10% cap · 10Y · US+DM".to_owned(),
            current_value: "Active · 22% cap · 10Y · US+DM".to_owned(),
            changed: true,
            delta_badge: Some("wider cap".to_owned()),
        }],
        created_at: "2026-12-22T22:11:00Z".to_owned(),
    };

    // Per-field invalid identifier errors report exact field names.
    let mut bad_prev_id = valid_external.clone();
    bad_prev_id.previous_briefing_artifact_id = "BAD!".to_owned();
    let err = fx
        .messages
        .persist_rebrief_comparison(
            &room_a_id,
            &pid("prn_owner_human"),
            &bad_prev_id,
            "2026-12-22T22:11:00Z",
        )
        .await
        .expect_err("invalid previous_briefing_artifact_id must fail");
    match err {
        MessageStoreError::Validation(errs) => {
            assert_eq!(errs[0].field, "previous_briefing_artifact_id");
            assert_eq!(errs[0].code, "invalid_identifier");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let mut bad_mandate_id = valid_external.clone();
    bad_mandate_id.mandate_artifact_id = "BAD!".to_owned();
    let err = fx
        .messages
        .persist_rebrief_comparison(
            &room_a_id,
            &pid("prn_owner_human"),
            &bad_mandate_id,
            "2026-12-22T22:11:00Z",
        )
        .await
        .expect_err("invalid mandate_artifact_id must fail");
    match err {
        MessageStoreError::Validation(errs) => {
            assert_eq!(errs[0].field, "mandate_artifact_id");
            assert_eq!(errs[0].code, "invalid_identifier");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Duplicate field_key fails closed.
    let mut dup_key = valid_external.clone();
    dup_key.rows.push(dup_key.rows[0].clone());
    let err = fx
        .messages
        .persist_rebrief_comparison(
            &room_a_id,
            &pid("prn_owner_human"),
            &dup_key,
            "2026-12-22T22:11:00Z",
        )
        .await
        .expect_err("duplicate field_key must fail");
    match err {
        MessageStoreError::Validation(errs) => {
            assert_eq!(errs[0].field, "rows.field_key");
            assert_eq!(errs[0].code, "duplicate_field_key");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // `!changed` with differing values fails closed.
    let mut inconsistent_flag = valid_external.clone();
    inconsistent_flag.rows[0].changed = false;
    inconsistent_flag.rows[0].delta_badge = None;
    let err = fx
        .messages
        .persist_rebrief_comparison(
            &room_a_id,
            &pid("prn_owner_human"),
            &inconsistent_flag,
            "2026-12-22T22:11:00Z",
        )
        .await
        .expect_err("inconsistent changed flag must fail");
    match err {
        MessageStoreError::Validation(errs) => {
            assert_eq!(errs[0].field, "rows.changed");
            assert_eq!(errs[0].code, "inconsistent_change_flag");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // `!changed` with non-null delta_badge fails closed.
    let mut badge_without_change = valid_external.clone();
    badge_without_change.rows[0].current_value =
        badge_without_change.rows[0].previous_value.clone();
    badge_without_change.rows[0].changed = false;
    let err = fx
        .messages
        .persist_rebrief_comparison(
            &room_a_id,
            &pid("prn_owner_human"),
            &badge_without_change,
            "2026-12-22T22:11:00Z",
        )
        .await
        .expect_err("unchanged row with badge must fail");
    match err {
        MessageStoreError::Validation(errs) => {
            assert_eq!(errs[0].field, "rows.delta_badge");
            assert_eq!(errs[0].code, "badge_requires_change");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Referencing a non-existent briefing artifact in the room fails closed.
    let mut missing_ref = valid_external.clone();
    missing_ref.current_briefing_artifact_id = "brief_nonexistent_9999".to_owned();
    let err = fx
        .messages
        .persist_rebrief_comparison(
            &room_a_id,
            &pid("prn_owner_human"),
            &missing_ref,
            "2026-12-22T22:11:00Z",
        )
        .await
        .expect_err("unknown briefing artifact ref must fail");
    match err {
        MessageStoreError::Validation(errs) => {
            assert_eq!(errs[0].field, "current_briefing_artifact_id");
            assert_eq!(errs[0].code, "unknown_briefing_artifact");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Valid external comparison persists once, then duplicate `comparison_id` fails closed with field `comparison_id`.
    let persisted = fx
        .messages
        .persist_rebrief_comparison(
            &room_a_id,
            &pid("prn_owner_human"),
            &valid_external,
            "2026-12-22T22:11:00Z",
        )
        .await
        .expect("valid external comparison persists");
    assert_eq!(persisted, valid_external);

    let dup_cmp_err = fx
        .messages
        .persist_rebrief_comparison(
            &room_a_id,
            &pid("prn_owner_human"),
            &valid_external,
            "2026-12-22T22:12:00Z",
        )
        .await
        .expect_err("duplicate comparison_id must fail");
    match dup_cmp_err {
        MessageStoreError::Validation(errs) => {
            assert_eq!(errs[0].field, "comparison_id");
            assert_eq!(errs[0].code, "duplicate_artifact");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    fx.pool.close().await;
}
