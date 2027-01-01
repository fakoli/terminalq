//! End-to-end TDD suite for versioned mandate persistence and non-destructive
//! synthesis re-briefing (`terminalq-02-rooms:T208`, R017, D012):
//! - Unchanged mandate saves create neither a new version nor a turn nor events.
//! - Stale `expected_revision` writes fail closed without altering committed
//!   state or any in-flight turn's recorded `policy_revision` / `mandate_version_id`.
//! - Effective mandate changes create an immutable mandate version plus a
//!   linked re-brief turn preserving original synthesis, mandate, evidence and
//!   verdict verbatim alongside the new version.
//! - Re-briefing any selected historical synthesis starts a linked turn with
//!   changed inputs and side-by-side comparison without rewriting history.

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_domain::addressing::{AddressingMode, AddressingSelection};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::RoomKind;
use terminalq_finance::MandateConfig;
use terminalq_runtime::night_wire_mandate::{
    FinanceRebriefGenerator, FixedMandateClock, RebriefStatus,
};
use terminalq_runtime::rebrief::{
    MandateRebriefEngine, RebriefError, RequestRebriefCommand, SaveMandateRequest,
};
use terminalq_runtime::scheduler::{ManualSchedulerClock, SchedulerClock};
use terminalq_store::messages::{CreateMessageCommand, MessageStore};
use terminalq_store::room_lifecycle::{
    ArchiveRoomCommand, CreateRoomCommand, RoomConflictCode, RoomLifecycleStore, RoomProfile,
};
use terminalq_store::startup;
use terminalq_store::turns::{StartRunCommand, TurnStore};
use terminalq_store::tx::AtomicMutationStore;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn pid(raw: &str) -> PrincipalId {
    PrincipalId::parse(raw).expect("valid principal id")
}

fn rid(raw: &str) -> RoomId {
    RoomId::parse(raw).expect("valid room id")
}

fn idem(raw: &str) -> IdempotencyKey {
    IdempotencyKey::parse(raw).expect("valid idempotency key")
}

struct RebriefFixture {
    pool: SqlitePool,
    lifecycle: RoomLifecycleStore,
    messages: MessageStore,
    turns: TurnStore,
    engine: MandateRebriefEngine,
    clock: Arc<ManualSchedulerClock>,
    room_id: RoomId,
    root: PathBuf,
}

impl Drop for RebriefFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn setup_fixture(label: &str) -> RebriefFixture {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-rebrief-tdd-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp dir");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("open migrated store");

    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Desk Owner', '2026-01-10T09:00:00Z'),
             ('prn_member_human', 'human', 'Analyst Member', '2026-01-10T09:00:00Z'),
             ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z'),
             ('prn_quill_bot', 'bot', 'QUILL', '2026-01-10T09:00:00Z'),
             ('prn_vigil_bot', 'bot', 'VIGIL', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");

    let clock = Arc::new(ManualSchedulerClock::from_rfc3339("2026-02-02T10:00:00Z").unwrap());
    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let messages = MessageStore::new(pool.clone());
    let turns = TurnStore::new(pool.clone());
    let atomic_store = AtomicMutationStore::new(pool.clone());
    atomic_store.initialize().await.expect("init atomic store");

    let detail = lifecycle
        .create_room(CreateRoomCommand {
            actor_principal_id: pid("prn_owner_human"),
            title: "Night Wire Re-Brief Desk".to_owned(),
            purpose: Some("Versioned mandate comparison".to_owned()),
            profile: RoomProfile::NightWire,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![pid("prn_quill_bot"), pid("prn_vigil_bot")],
            reply_policy: None,
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: idem("idem_rebrief_room_create"),
            now: clock.now_rfc3339(),
        })
        .await
        .expect("create room");
    let room_id = rid(&detail.room.room_id);

    // Add a regular member to test owner-only mandate save enforcement.
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) VALUES (?, 'prn_member_human', 'member')",
    )
    .bind(room_id.as_str())
    .execute(&pool)
    .await
    .expect("insert member");
    sqlx::query(
        "INSERT OR IGNORE INTO room_member_details (room_id, principal_id, room_role, status, history_visible_from_seq, joined_at) \
         VALUES (?, 'prn_member_human', 'member', 'active', 0, ?)",
    )
    .bind(room_id.as_str())
    .bind(clock.now_rfc3339())
    .execute(&pool)
    .await
    .expect("insert member details");

    let engine = MandateRebriefEngine::with_components(
        atomic_store.clone(),
        Arc::new(FinanceRebriefGenerator),
        Arc::new(FixedMandateClock::new("2026-02-02T10:00:00Z").unwrap()),
        clock.clone(),
    )
    .with_lifecycle_store(lifecycle.clone())
    .with_turn_store(turns.clone());

    RebriefFixture {
        pool,
        lifecycle,
        messages,
        turns,
        engine,
        clock,
        room_id,
        root,
    }
}

// ============================================================================
// AC3: Unchanged mandate save creates NEITHER a new version NOR a turn NOR events
// ============================================================================

#[tokio::test]
async fn unchanged_mandate_save_creates_neither_new_version_nor_turn_nor_events() {
    let fixture = setup_fixture("noop_save").await;
    let v1 = fixture
        .engine
        .seed_initial_mandate(
            &fixture.room_id,
            &pid("prn_owner_human"),
            MandateConfig::default(),
            &idem("idem_seed_v1"),
        )
        .await
        .expect("seed v1");
    assert!(v1.changed);

    let events_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE room_id = ?")
            .bind(fixture.room_id.as_str())
            .fetch_one(&fixture.pool)
            .await
            .expect("count durable events before");
    let seq_before = fixture
        .engine
        .mandate_coordinator()
        .room_state(fixture.room_id.as_str(), "prn_owner_human")
        .await
        .expect("room state before")
        .last_event_sequence;
    let versions_before = fixture
        .engine
        .list_mandate_versions(&fixture.room_id, &pid("prn_owner_human"))
        .await
        .expect("versions before");
    assert_eq!(versions_before.versions.len(), 1);
    assert!(
        fixture
            .engine
            .list_rebrief_turns(&fixture.room_id)
            .is_empty()
    );

    // Save with identical risk_band, horizon, coverage.
    let noop = fixture
        .engine
        .save_mandate(SaveMandateRequest {
            room_id: fixture.room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            risk_band: Some("balanced".to_owned()),
            horizon: Some("10y".to_owned()),
            coverage: Some("usdm".to_owned()),
            expected_revision: Some(v1.room_revision),
            idempotency_key: idem("idem_noop_save"),
            planned_bot_principal_ids: vec![pid("prn_quill_bot")],
        })
        .await
        .expect("unchanged mandate save succeeds as no-op");

    assert!(!noop.update.changed);
    assert_eq!(noop.update.rebrief_status, RebriefStatus::Unchanged);
    assert_eq!(noop.update.room_revision, v1.room_revision);
    assert!(noop.rebrief_turn.is_none());
    assert!(noop.rebrief_link.is_none());
    assert!(noop.comparison.is_none());
    assert!(noop.changed_inputs.is_empty());

    let versions_after = fixture
        .engine
        .list_mandate_versions(&fixture.room_id, &pid("prn_owner_human"))
        .await
        .expect("versions after");
    assert_eq!(versions_after.versions.len(), 1);
    assert!(
        fixture
            .engine
            .list_rebrief_turns(&fixture.room_id)
            .is_empty()
    );

    let events_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE room_id = ?")
            .bind(fixture.room_id.as_str())
            .fetch_one(&fixture.pool)
            .await
            .expect("count durable events after");
    let seq_after = fixture
        .engine
        .mandate_coordinator()
        .room_state(fixture.room_id.as_str(), "prn_owner_human")
        .await
        .expect("room state after")
        .last_event_sequence;
    assert_eq!(
        events_after, events_before,
        "unchanged mandate save must emit zero durable events"
    );
    assert_eq!(seq_after, seq_before);
}

// ============================================================================
// AC3: Stale expected_revision fails closed without altering in-flight turns
// ============================================================================

#[tokio::test]
async fn stale_expected_revision_fails_closed_without_altering_inflight_turn_policy_version() {
    let fixture = setup_fixture("stale_revision").await;
    let v1 = fixture
        .engine
        .seed_initial_mandate(
            &fixture.room_id,
            &pid("prn_owner_human"),
            MandateConfig::default(),
            &idem("idem_stale_seed_v1"),
        )
        .await
        .expect("seed v1");

    // Start an in-flight turn in SQLite TurnStore capturing current policy_revision.
    fixture.clock.advance(Duration::from_secs(5));
    let msg = fixture
        .messages
        .create_message(CreateMessageCommand {
            room_id: fixture.room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            body: "Review Q4 holdings under current mandate.".to_owned(),
            parent_contribution_id: None,
            addressing: AddressingSelection {
                mode: AddressingMode::ExplicitSelection,
                selected_principal_ids: vec![pid("prn_quill_bot")],
                mention_handles: Vec::new(),
                broadcast_confirmed: false,
                desk_convened: false,
                humans_only: false,
            },
            starter_id: None,
            expected_roster_revision: 0,
            expected_policy_revision: 0,
            idempotency_key: idem("idem_inflight_msg"),
            now: fixture.clock.now_rfc3339(),
        })
        .await
        .expect("create inflight turn");
    let inflight_turn = msg.turn.expect("scheduled turn");
    let inflight_run_id = inflight_turn.runs[0].run_id.clone();

    fixture
        .turns
        .start_run(StartRunCommand {
            room_id: fixture.room_id.clone(),
            run_id: inflight_run_id,
            expected_execution_generation: Some(1),
            disclosure: None,
            now: fixture.clock.now_rfc3339(),
        })
        .await
        .expect("start inflight run");

    let before_policy_snapshot = fixture
        .engine
        .inspect_turn_policy_snapshot(&fixture.room_id, &inflight_turn.turn_id)
        .await
        .expect("inspect inflight turn before stale write");

    // Attempt stale expected_revision save (using old revision 0 instead of current).
    let stale_save_err = fixture
        .engine
        .save_mandate(SaveMandateRequest {
            room_id: fixture.room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            risk_band: Some("conservative".to_owned()),
            horizon: None,
            coverage: None,
            expected_revision: Some(0),
            idempotency_key: idem("idem_stale_save_attempt"),
            planned_bot_principal_ids: vec![pid("prn_quill_bot")],
        })
        .await
        .expect_err("stale expected_revision must fail closed");
    assert_eq!(
        stale_save_err.conflict_code(),
        Some(RoomConflictCode::StaleRevision)
    );

    // Attempt stale expected_revision on request_rebrief too.
    let stale_rebrief_err = fixture
        .engine
        .request_rebrief(RequestRebriefCommand {
            room_id: fixture.room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            source_briefing_artifact_id: v1.briefing_artifact_id.clone().unwrap(),
            mandate_artifact_id: None,
            expected_revision: Some(0),
            idempotency_key: idem("idem_stale_rebrief_attempt"),
            planned_bot_principal_ids: vec![pid("prn_quill_bot")],
        })
        .await
        .expect_err("stale expected_revision on rebrief must fail closed");
    assert_eq!(
        stale_rebrief_err.conflict_code(),
        Some(RoomConflictCode::StaleRevision)
    );

    // Non-owner cannot save a mandate.
    let non_owner_err = fixture
        .engine
        .save_mandate(SaveMandateRequest {
            room_id: fixture.room_id.clone(),
            actor_principal_id: pid("prn_member_human"),
            risk_band: Some("conservative".to_owned()),
            horizon: None,
            coverage: None,
            expected_revision: None,
            idempotency_key: idem("idem_non_owner_save"),
            planned_bot_principal_ids: Vec::new(),
        })
        .await
        .expect_err("non-owner mandate save must be forbidden");
    assert!(matches!(non_owner_err, RebriefError::Forbidden(_)));

    // Confirm zero new mandate versions, zero re-brief turns, and ZERO change
    // to the in-flight turn's recorded policy_revision / mandate_version_id.
    let versions = fixture
        .engine
        .list_mandate_versions(&fixture.room_id, &pid("prn_owner_human"))
        .await
        .unwrap();
    assert_eq!(versions.versions.len(), 1);
    assert!(
        fixture
            .engine
            .list_rebrief_turns(&fixture.room_id)
            .is_empty()
    );

    let after_policy_snapshot = fixture
        .engine
        .inspect_turn_policy_snapshot(&fixture.room_id, &inflight_turn.turn_id)
        .await
        .expect("inspect inflight turn after stale write");
    assert_eq!(after_policy_snapshot, before_policy_snapshot);

    // Even AFTER an effective mandate save creates v2, the already-in-flight
    // turn STILL retains its original recorded policy_revision & mandate_version_id!
    let current_rev = fixture
        .engine
        .mandate_coordinator()
        .room_state(fixture.room_id.as_str(), "prn_owner_human")
        .await
        .unwrap()
        .room_revision;
    let v2 = fixture
        .engine
        .save_mandate(SaveMandateRequest {
            room_id: fixture.room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            risk_band: Some("conservative".to_owned()),
            horizon: None,
            coverage: None,
            expected_revision: Some(current_rev),
            idempotency_key: idem("idem_effective_v2_after_inflight"),
            planned_bot_principal_ids: vec![pid("prn_quill_bot")],
        })
        .await
        .expect("effective v2 save succeeds");
    assert!(v2.update.changed);

    let after_v2_policy_snapshot = fixture
        .engine
        .inspect_turn_policy_snapshot(&fixture.room_id, &inflight_turn.turn_id)
        .await
        .expect("inspect inflight turn after v2");
    assert_eq!(
        after_v2_policy_snapshot, before_policy_snapshot,
        "in-flight turn's recorded policy version must remain immutable"
    );
}

// ============================================================================
// AC3: Effective mandate change + selected-synthesis re-brief preserve original
//      synthesis, mandate, evidence, and verdict intact alongside new version
// ============================================================================

#[tokio::test]
async fn effective_mandate_change_and_selected_synthesis_rebrief_preserve_original_history() {
    let fixture = setup_fixture("effective_and_selected").await;

    // 1. Seed v1 (Balanced · 15% cap · 10Y · US+DM).
    let v1 = fixture
        .engine
        .seed_initial_mandate(
            &fixture.room_id,
            &pid("prn_owner_human"),
            MandateConfig::default(),
            &idem("idem_eff_seed_v1"),
        )
        .await
        .expect("seed v1");
    let v1_brief_id = v1.briefing_artifact_id.clone().expect("v1 briefing id");
    let v1_state = fixture
        .engine
        .mandate_coordinator()
        .room_state(fixture.room_id.as_str(), "prn_owner_human")
        .await
        .unwrap();
    let v1_brief_orig = v1_state.current_briefing().unwrap().clone();
    let v1_verdict_orig = v1_state.current_verdict().unwrap().clone();
    let v1_mandate_orig = v1_state.current_mandate().unwrap().mandate.clone();
    let v1_evidence_orig = v1_state.evidence.clone();
    assert_eq!(v1_verdict_orig.verdict_code, "hold_and_trim");

    // 2. Owner saves effective change -> Conservative (10% cap) + 5Y horizon.
    fixture.clock.advance(Duration::from_secs(10));
    let v2 = fixture
        .engine
        .save_mandate(SaveMandateRequest {
            room_id: fixture.room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            risk_band: Some("conservative".to_owned()),
            horizon: Some("5y".to_owned()),
            coverage: None,
            expected_revision: Some(v1.room_revision),
            idempotency_key: idem("idem_eff_save_v2"),
            planned_bot_principal_ids: vec![pid("prn_quill_bot"), pid("prn_vigil_bot")],
        })
        .await
        .expect("effective mandate save succeeds");

    assert!(v2.update.changed);
    assert_eq!(v2.update.rebrief_status, RebriefStatus::Completed);
    assert_eq!(v2.mandate_version.version, 2);
    assert_eq!(
        v2.mandate_version.supersedes_artifact_id.as_deref(),
        Some(v1.mandate.artifact_id.as_str())
    );
    assert_eq!(
        v2.mandate_version.changed_fields,
        vec!["risk_band".to_owned(), "horizon".to_owned()]
    );
    assert_eq!(v2.changed_inputs.len(), 2);
    assert!(v2.changed_inputs[0].contains("balanced"));
    assert!(v2.changed_inputs[0].contains("conservative"));
    assert!(v2.changed_inputs[1].contains("10y -> 5y"));

    // Linked re-brief turn created under v2 referencing original v1 briefing!
    let turn_v2 = v2
        .rebrief_turn
        .as_ref()
        .expect("effective save must create linked re-brief turn");
    assert_eq!(
        turn_v2.mandate_version_id.as_deref(),
        Some(v2.update.mandate.artifact_id.as_str())
    );
    assert_eq!(
        turn_v2.rebrief_of_artifact_id.as_deref(),
        Some(v1_brief_id.as_str())
    );
    assert_eq!(
        turn_v2.planned_bot_principal_ids,
        vec!["prn_quill_bot", "prn_vigil_bot"]
    );

    // Side-by-side comparison shows BOTH original and revised with changed inputs & conclusions.
    let cmp = v2.comparison.as_ref().expect("comparison must be present");
    assert_eq!(cmp.original.briefing_artifact_id, v1_brief_id);
    assert_eq!(cmp.original.briefing_status, "superseded");
    assert_eq!(cmp.original.title, v1_brief_orig.title);
    assert_eq!(cmp.original.lede, v1_brief_orig.lede);
    assert_eq!(
        cmp.original.mandate_artifact_id,
        v1_mandate_orig.artifact_id
    );
    assert_eq!(cmp.original.risk_band, "balanced");
    assert_eq!(cmp.original.verdict_code.as_deref(), Some("hold_and_trim"));
    assert_eq!(
        cmp.original.verdict.as_deref(),
        Some(v1_verdict_orig.verdict.as_str())
    );
    assert_eq!(cmp.original.evidence.len(), v1_evidence_orig.len());

    assert_eq!(
        cmp.revised.briefing_artifact_id,
        v2.update.briefing_artifact_id.as_deref().unwrap()
    );
    assert_eq!(cmp.revised.briefing_status, "current");
    assert_eq!(
        cmp.revised.supersedes_briefing_id.as_deref(),
        Some(v1_brief_id.as_str())
    );
    assert_eq!(cmp.revised.risk_band, "conservative");
    assert_eq!(cmp.revised.verdict_code.as_deref(), Some("cap_now"));
    assert!(
        cmp.changed_conclusions
            .iter()
            .any(|line| line.contains("hold_and_trim -> cap_now"))
    );

    // 3. List immutable mandate versions in descending order (v2, v1).
    let version_list = fixture
        .engine
        .list_mandate_versions(&fixture.room_id, &pid("prn_owner_human"))
        .await
        .expect("list mandate versions");
    assert_eq!(version_list.versions.len(), 2);
    assert_eq!(version_list.versions[0].version, 2);
    assert_eq!(version_list.versions[0].status, "current");
    assert_eq!(version_list.versions[1].version, 1);
    assert_eq!(version_list.versions[1].status, "superseded");
    assert_eq!(
        version_list.current_artifact_id.as_deref(),
        Some(v2.update.mandate.artifact_id.as_str())
    );

    // 4. Request an explicit re-brief against the selected v1 synthesis under v2 mandate.
    fixture.clock.advance(Duration::from_secs(5));
    let rebrief_cmd = RequestRebriefCommand {
        room_id: fixture.room_id.clone(),
        actor_principal_id: pid("prn_owner_human"),
        source_briefing_artifact_id: v1_brief_id.clone(),
        mandate_artifact_id: Some(v2.update.mandate.artifact_id.clone()),
        expected_revision: Some(v2.update.room_revision),
        idempotency_key: idem("idem_explicit_rebrief_v1"),
        planned_bot_principal_ids: vec![pid("prn_quill_bot")],
    };
    let rebrief_res = fixture
        .engine
        .request_rebrief(rebrief_cmd.clone())
        .await
        .expect("explicit re-brief succeeds");
    assert!(!rebrief_res.idempotent_replay);
    assert_eq!(rebrief_res.source_briefing_artifact_id, v1_brief_id);
    assert_eq!(
        rebrief_res.mandate_artifact_id,
        v2.update.mandate.artifact_id
    );
    assert_eq!(
        rebrief_res.turn.rebrief_of_artifact_id.as_deref(),
        Some(v1_brief_id.as_str())
    );
    assert_eq!(
        rebrief_res.turn.mandate_version_id.as_deref(),
        Some(v2.update.mandate.artifact_id.as_str())
    );
    assert_eq!(rebrief_res.changed_inputs.len(), 2);

    // Idempotent replay returns exact same turn; conflicting payload fails closed.
    let replayed = fixture
        .engine
        .request_rebrief(rebrief_cmd.clone())
        .await
        .expect("rebrief replay succeeds");
    assert!(replayed.idempotent_replay);
    assert_eq!(replayed.turn.turn_id, rebrief_res.turn.turn_id);

    let mut conflicting = rebrief_cmd;
    conflicting.mandate_artifact_id = Some(v1.mandate.artifact_id.clone());
    let conflict_err = fixture
        .engine
        .request_rebrief(conflicting)
        .await
        .expect_err("conflicting rebrief idempotency key must fail");
    assert_eq!(
        conflict_err.conflict_code(),
        Some(RoomConflictCode::ConflictingIdempotencyKey)
    );

    // 5. Re-read full durable state and confirm original v1 synthesis, mandate,
    //    evidence, and verdict were NEVER rewritten!
    let post_state = fixture
        .engine
        .mandate_coordinator()
        .room_state(fixture.room_id.as_str(), "prn_owner_human")
        .await
        .unwrap();
    let v1_brief_after = post_state
        .briefings
        .iter()
        .find(|b| b.artifact_id == v1_brief_id)
        .unwrap();
    assert_eq!(v1_brief_after.title, v1_brief_orig.title);
    assert_eq!(v1_brief_after.lede, v1_brief_orig.lede);
    assert_eq!(
        v1_brief_after.contribution_ids,
        v1_brief_orig.contribution_ids
    );

    let v1_verdict_after = post_state
        .verdicts
        .iter()
        .find(|v| v.artifact_id == v1_verdict_orig.artifact_id)
        .unwrap();
    assert_eq!(v1_verdict_after.verdict, v1_verdict_orig.verdict);
    assert_eq!(v1_verdict_after.verdict_code, v1_verdict_orig.verdict_code);
    assert_eq!(v1_verdict_after.dissent, v1_verdict_orig.dissent);

    let v1_mandate_after = &post_state.mandates[0].mandate;
    assert_eq!(v1_mandate_after.mandate_text, v1_mandate_orig.mandate_text);
    assert_eq!(v1_mandate_after.risk_band, v1_mandate_orig.risk_band);
    assert_eq!(v1_mandate_after.horizon, v1_mandate_orig.horizon);
    assert_eq!(v1_mandate_after.coverage, v1_mandate_orig.coverage);
    for orig_ev in &v1_evidence_orig {
        let kept = post_state
            .evidence
            .iter()
            .find(|e| e.evidence_id == orig_ev.evidence_id)
            .expect("original evidence must remain intact");
        assert_eq!(kept, orig_ev);
    }

    // 5b. Direct compare_syntheses works for any authorized member & unknown briefing fails NotFound.
    let direct_cmp = fixture
        .engine
        .compare_syntheses(
            &fixture.room_id,
            &pid("prn_member_human"),
            &v1_brief_id,
            v2.update.briefing_artifact_id.as_deref().unwrap(),
        )
        .await
        .expect("member can compare synthesis versions");
    assert_eq!(direct_cmp.original.briefing_artifact_id, v1_brief_id);
    assert_eq!(
        direct_cmp.revised.briefing_artifact_id,
        v2.update.briefing_artifact_id.as_deref().unwrap()
    );
    let missing_err = fixture
        .engine
        .request_rebrief(RequestRebriefCommand {
            room_id: fixture.room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            source_briefing_artifact_id: "brief_missing_999".to_owned(),
            mandate_artifact_id: None,
            expected_revision: None,
            idempotency_key: idem("idem_missing_brief"),
            planned_bot_principal_ids: Vec::new(),
        })
        .await
        .expect_err("unknown source briefing must return NotFound");
    assert!(matches!(missing_err, RebriefError::NotFound(_)));

    // 6. Archived room rejects new mandate saves and re-briefs with RoomReadOnly.
    fixture
        .lifecycle
        .archive_room(ArchiveRoomCommand {
            room_id: fixture.room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            reason: Some("Close desk".to_owned()),
            expected_revision: v2.update.room_revision,
            idempotency_key: Some(idem("idem_archive_rebrief_room")),
            now: fixture.clock.now_rfc3339(),
        })
        .await
        .expect("archive room");
    let ro_err = fixture
        .engine
        .save_mandate(SaveMandateRequest {
            room_id: fixture.room_id.clone(),
            actor_principal_id: pid("prn_owner_human"),
            risk_band: Some("active".to_owned()),
            horizon: None,
            coverage: None,
            expected_revision: None,
            idempotency_key: idem("idem_ro_save"),
            planned_bot_principal_ids: Vec::new(),
        })
        .await
        .expect_err("archived room must reject mandate save");
    assert_eq!(ro_err.conflict_code(), Some(RoomConflictCode::RoomReadOnly));
}
