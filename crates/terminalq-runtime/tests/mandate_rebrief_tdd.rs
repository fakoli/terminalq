use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_domain::ids::EventId;
use terminalq_domain::room::RoomId;
use terminalq_finance::{Coverage, Horizon, MandateConfig, RiskBand};
use terminalq_runtime::night_wire_mandate::{
    FinanceRebriefGenerator, GeneratedRebriefBundle, MANDATE_CONFLICT_DETAIL,
    MANDATE_CONFLICT_TITLE, MANDATE_CONFLICT_TYPE, MandateConflictCode, MandateConflictProblem,
    MandateError, MandateUpdateCommand, MandateUpdateResult, NightWireMandateCoordinator,
    RebriefContext, RebriefContribution, RebriefGenerator, RebriefStatus, mandate_problem_instance,
};
use terminalq_store::tx::{AtomicMutationStore, MutationError, NewEvent};

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");
const DISPATCH_MIGRATION: &str =
    include_str!("../../terminalq-store/migrations/0003_event_dispatch_cursors.sql");
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TestHarness {
    store: AtomicMutationStore,
    path: PathBuf,
    coordinator: NightWireMandateCoordinator,
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.path.with_extension("sqlite3-wal"));
        let _ = std::fs::remove_file(self.path.with_extension("sqlite3-shm"));
    }
}

async fn connect_pool(path: &Path) -> sqlx::SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .expect("connect test sqlite database")
}

async fn setup_harness(label: &str) -> TestHarness {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "terminalq-mandate-rebrief-{label}-{}-{seq}.sqlite3",
        std::process::id()
    ));
    let pool = connect_pool(&path).await;
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply initial migration");
    sqlx::raw_sql(DISPATCH_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply dispatch cursor migration");

    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_owner_human', 'human', 'Demo Owner', '2026-12-22T22:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed owner principal");
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_editor_human', 'human', 'Desk Editor', '2026-12-22T22:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed editor principal");
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_outsider_human', 'human', 'Outsider', '2026-12-22T22:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed outsider principal");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at) \
         VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-12-22T22:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed room");
    sqlx::query(
        "INSERT INTO room_members (room_id, principal_id, role) \
         VALUES ('room_night_wire', 'prn_editor_human', 'member')",
    )
    .execute(&pool)
    .await
    .expect("seed editor membership");

    terminalq_store::migrations::migrate(&pool)
        .await
        .expect("migrate test store");
    let store = AtomicMutationStore::new(pool);
    store.initialize().await.expect("initialize atomic store");
    let coordinator = NightWireMandateCoordinator::new(store.clone());

    TestHarness {
        store,
        path,
        coordinator,
    }
}

fn update_cmd(
    risk_band: Option<&str>,
    horizon: Option<&str>,
    coverage: Option<&str>,
    expected_revision: Option<u64>,
    idempotency_key: Option<&str>,
) -> MandateUpdateCommand {
    MandateUpdateCommand {
        room_id: "room_night_wire".to_string(),
        actor_principal_id: "prn_owner_human".to_string(),
        risk_band: risk_band.map(str::to_string),
        horizon: horizon.map(str::to_string),
        coverage: coverage.map(str::to_string),
        expected_revision,
        idempotency_key: idempotency_key.map(str::to_string),
    }
}

#[tokio::test]
async fn effective_mandate_change_commits_versioned_mandate_linked_rebrief_and_ordered_durable_events()
 {
    let harness = setup_harness("effective-change").await;
    let room = RoomId::parse("room_night_wire").expect("valid room id");

    let v1 = harness
        .coordinator
        .seed_initial_mandate(
            "room_night_wire",
            "prn_owner_human",
            MandateConfig::default(),
            "seed-mandate-v1-0001",
        )
        .await
        .expect("initial v1 mandate seed succeeds");
    assert!(v1.changed);
    assert_eq!(v1.rebrief_status, RebriefStatus::Completed);
    assert_eq!(v1.superseded_artifact_id, None);
    let v1_briefing_id = v1
        .briefing_artifact_id
        .clone()
        .expect("v1 briefing artifact id");
    let v1_events = harness
        .store
        .committed_events(&room, 0)
        .await
        .expect("read v1 events");
    let v1_last_seq = v1_events
        .last()
        .expect("v1 must emit events")
        .room_sequence();

    let v1_state = harness
        .coordinator
        .room_state("room_night_wire", "prn_owner_human")
        .await
        .expect("read v1 state");
    let v1_briefing_before = v1_state.current_briefing().expect("v1 briefing").clone();

    let v2 = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("conservative"),
            None,
            None,
            Some(v1.room_revision),
            Some("mandate-update-v2-0001"),
        ))
        .await
        .expect("effective mandate change to conservative succeeds");

    assert!(v2.changed);
    assert_eq!(v2.rebrief_status, RebriefStatus::Completed);
    assert_eq!(
        v2.superseded_artifact_id.as_deref(),
        Some(v1.mandate.artifact_id.as_str())
    );
    let v2_briefing_id = v2
        .briefing_artifact_id
        .clone()
        .expect("v2 briefing artifact id");
    assert_ne!(v2_briefing_id, v1_briefing_id);
    assert_eq!(v2.mandate.risk_band, "conservative");
    assert_eq!(v2.mandate.horizon.as_deref(), Some("10y"));
    assert_eq!(v2.mandate.coverage.as_deref(), Some("usdm"));
    assert_eq!(
        v2.mandate.summary.as_deref(),
        Some("Conservative · 10% cap · 10Y · US+DM")
    );
    assert_eq!(v2.mandate.status, "current");
    assert!(v2.room_revision > v1.room_revision);

    // Inspect durable state: both mandate versions and both briefing versions preserved intact.
    let state = harness
        .coordinator
        .room_state("room_night_wire", "prn_owner_human")
        .await
        .expect("read v2 state");
    assert_eq!(state.room_revision, v2.room_revision);
    assert_eq!(state.mandates.len(), 2);
    assert_eq!(state.mandates[0].version, 1);
    assert_eq!(
        state.mandates[0].mandate.artifact_id,
        v1.mandate.artifact_id
    );
    assert_eq!(state.mandates[0].mandate.status, "superseded");
    assert_eq!(state.mandates[0].mandate.risk_band, "balanced");
    assert_eq!(state.mandates[1].version, 2);
    assert_eq!(
        state.mandates[1].mandate.artifact_id,
        v2.mandate.artifact_id
    );
    assert_eq!(state.mandates[1].mandate.status, "current");
    assert_eq!(
        state.mandates[1].supersedes.as_deref(),
        Some(v1.mandate.artifact_id.as_str())
    );

    assert_eq!(state.briefings.len(), 2);
    assert_eq!(state.briefings[0].artifact_id, v1_briefing_id);
    assert_eq!(state.briefings[0].version, 1);
    assert_eq!(state.briefings[0].status, "superseded");
    assert_eq!(state.briefings[0].lede, v1_briefing_before.lede);
    assert_eq!(state.briefings[0].title, v1_briefing_before.title);
    assert_eq!(
        state.briefings[0].contribution_ids,
        v1_briefing_before.contribution_ids
    );
    assert_eq!(state.briefings[1].artifact_id, v2_briefing_id);
    assert_eq!(state.briefings[1].version, 2);
    assert_eq!(state.briefings[1].status, "current");
    assert_eq!(
        state.briefings[1].supersedes.as_deref(),
        Some(v1_briefing_id.as_str())
    );

    // Recomputed BookArtifact: AAPL + MSFT both flagged under Conservative 10%, VTI never flagged.
    let book = state.current_book().expect("current book");
    let cap_status = book.cap_status.as_ref().expect("book cap_status");
    assert_eq!(cap_status.status, "over");
    assert_eq!(cap_status.symbol.as_deref(), Some("AAPL"));
    assert_eq!(cap_status.cap_pct, Some(10.0));
    let aapl = book
        .positions
        .iter()
        .find(|p| p.symbol == "AAPL")
        .expect("AAPL");
    let msft = book
        .positions
        .iter()
        .find(|p| p.symbol == "MSFT")
        .expect("MSFT");
    let vti = book
        .positions
        .iter()
        .find(|p| p.symbol == "VTI")
        .expect("VTI");
    assert!(aapl.cap_eligible);
    assert_eq!(aapl.flags, vec!["cap".to_string()]);
    assert!(msft.cap_eligible);
    assert_eq!(msft.flags, vec!["cap".to_string()]);
    assert!(!vti.cap_eligible);
    assert!(vti.flags.is_empty());

    // Recomputed VerdictArtifact: Conservative AAPL = CAP NOW with exact NBSP $14,750 move.
    let verdict = state.current_verdict().expect("current verdict");
    assert_eq!(verdict.stance_label.as_deref(), Some("CAP NOW"));
    assert_eq!(verdict.verdict_code, "cap_now");
    assert_eq!(
        verdict.move_summary.as_deref(),
        Some("−12.1 pts to 10% · ≈\u{00A0}$14,750")
    );
    assert_eq!(verdict.dissent.len(), 1);

    // Recomputed LedgerArtifact: baseline entries empty, conflict-first provenance with MSFT + EPS flags in top 3.
    let ledger = state.current_ledger().expect("current ledger");
    assert!(ledger.entries.is_empty());
    let prov = ledger
        .provenance_entries
        .as_ref()
        .expect("provenance entries");
    let flagged_indices: Vec<usize> = prov
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.status == "flag")
        .map(|(idx, _)| idx)
        .collect();
    assert_eq!(ledger.conflict_count, Some(2));
    assert_eq!(flagged_indices.len(), 2);
    assert!(flagged_indices.iter().all(|&idx| idx < 3));

    // Dispatches from both v1 (5) and v2 (5) are preserved with strictly monotonic order.
    assert_eq!(state.contributions.len(), 10);
    let orders: Vec<u64> = state.contributions.iter().map(|c| c.order).collect();
    assert_eq!(orders, (1..=10).collect::<Vec<_>>());

    // Ordered durable events committed in the v2 transaction: `mandate.updated` FIRST,
    // followed by `artifact.published` and `contribution.created`, with exact entity_bindings.
    let v2_events = harness
        .store
        .committed_events(&room, v1_last_seq)
        .await
        .expect("read v2 events");
    assert!(!v2_events.is_empty());
    for (idx, event) in v2_events.iter().enumerate() {
        assert_eq!(event.room_sequence(), v1_last_seq + 1 + idx as i64);
        let envelope = event.envelope().expect("valid SSE envelope");
        assert_eq!(envelope["room_seq"], event.room_sequence());
    }

    let first_event = &v2_events[0];
    assert_eq!(first_event.event_type(), "mandate.updated");
    assert_eq!(first_event.entity_id().as_str(), v2.mandate.artifact_id);
    assert_eq!(first_event.entity_revision().get(), 1);
    let mandate_payload: Value =
        serde_json::from_str(first_event.payload_json()).expect("parse mandate.updated payload");
    assert_eq!(mandate_payload["artifact_id"], v2.mandate.artifact_id);
    assert_eq!(mandate_payload["revision"], 1);
    assert_eq!(mandate_payload["risk_band"], "conservative");
    assert_eq!(mandate_payload["horizon"], "10y");
    assert_eq!(mandate_payload["coverage"], "usdm");
    assert_eq!(
        mandate_payload["summary"],
        "Conservative · 10% cap · 10Y · US+DM"
    );
    assert_eq!(mandate_payload["rebrief_status"], "completed");
    assert_eq!(
        mandate_payload["superseded_artifact_id"],
        v1.mandate.artifact_id
    );
    assert_eq!(mandate_payload["briefing_artifact_id"], v2_briefing_id);

    assert!(
        v2_events
            .iter()
            .any(|event| event.event_type() == "artifact.published"
                && event.entity_id().as_str() == v1.mandate.artifact_id
                && event.payload_json().contains("\"superseded\"")),
        "prior mandate supersession event must be emitted"
    );
    assert!(
        v2_events
            .iter()
            .any(|event| event.event_type() == "artifact.published"
                && event.entity_id().as_str() == v2_briefing_id
                && event.payload_json().contains("\"version\":2")),
        "new briefing v2 artifact.published event must be emitted"
    );
    assert_eq!(
        v2_events
            .iter()
            .filter(|event| event.event_type() == "contribution.created")
            .count(),
        5
    );
}

#[tokio::test]
async fn noop_mandate_save_creates_zero_versions_zero_work_and_zero_events() {
    let harness = setup_harness("noop").await;
    let room = RoomId::parse("room_night_wire").expect("valid room id");

    // No-op against default unseeded room creates zero versions and zero events.
    let unseeded_noop = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("balanced"),
            Some("10y"),
            Some("usdm"),
            Some(0),
            Some("noop-unseeded-0001"),
        ))
        .await
        .expect("unseeded no-op succeeds");
    assert!(!unseeded_noop.changed);
    assert_eq!(unseeded_noop.rebrief_status, RebriefStatus::Unchanged);
    assert_eq!(unseeded_noop.superseded_artifact_id, None);
    assert_eq!(unseeded_noop.briefing_artifact_id, None);
    assert_eq!(unseeded_noop.room_revision, 0);
    assert!(
        harness
            .store
            .committed_events(&room, 0)
            .await
            .expect("events")
            .is_empty()
    );

    // Seed v1 and verify both full and partial no-op saves emit zero writes/events.
    let v1 = harness
        .coordinator
        .seed_initial_mandate(
            "room_night_wire",
            "prn_owner_human",
            MandateConfig::default(),
            "seed-noop-v1-0001",
        )
        .await
        .expect("seed v1");
    let events_before = harness
        .store
        .committed_events(&room, 0)
        .await
        .expect("events before");

    let full_noop = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("balanced"),
            Some("10y"),
            Some("usdm"),
            Some(v1.room_revision),
            Some("noop-full-0002"),
        ))
        .await
        .expect("full no-op succeeds");
    assert!(!full_noop.changed);
    assert_eq!(full_noop.rebrief_status, RebriefStatus::Unchanged);
    assert_eq!(full_noop.superseded_artifact_id, None);
    assert_eq!(full_noop.briefing_artifact_id, None);
    assert_eq!(full_noop.room_revision, v1.room_revision);
    assert_eq!(full_noop.mandate.artifact_id, v1.mandate.artifact_id);

    let partial_noop = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("balanced"),
            None,
            None,
            Some(v1.room_revision),
            None,
        ))
        .await
        .expect("partial no-op succeeds");
    assert!(!partial_noop.changed);
    assert_eq!(partial_noop.rebrief_status, RebriefStatus::Unchanged);
    assert_eq!(partial_noop.room_revision, v1.room_revision);

    let events_after = harness
        .store
        .committed_events(&room, 0)
        .await
        .expect("events after");
    assert_eq!(events_after.len(), events_before.len());

    let state = harness
        .coordinator
        .room_state("room_night_wire", "prn_owner_human")
        .await
        .expect("state");
    assert_eq!(state.mandates.len(), 1);
    assert_eq!(state.briefings.len(), 1);
    assert_eq!(state.contributions.len(), 5);
}

#[tokio::test]
async fn stale_expected_revision_fails_closed_with_409_conflict_without_mutating_state() {
    let harness = setup_harness("stale-revision").await;
    let room = RoomId::parse("room_night_wire").expect("valid room id");

    let v1 = harness
        .coordinator
        .seed_initial_mandate(
            "room_night_wire",
            "prn_owner_human",
            MandateConfig::default(),
            "seed-stale-v1-0001",
        )
        .await
        .expect("seed v1");
    let events_before = harness
        .store
        .committed_events(&room, 0)
        .await
        .expect("events before");

    let expected_instance = mandate_problem_instance("room_night_wire");
    assert_eq!(expected_instance, "/api/v1/rooms/room_night_wire/mandate");
    for stale_rev in [0, v1.room_revision - 1, v1.room_revision + 5, u64::MAX] {
        let err = harness
            .coordinator
            .update_mandate(update_cmd(
                Some("conservative"),
                None,
                None,
                Some(stale_rev),
                None,
            ))
            .await
            .expect_err("stale expected_revision must fail closed");
        let problem = err
            .to_conflict_problem(&expected_instance)
            .expect("conflict must convert to MandateConflictProblem");
        assert_eq!(problem.status, 409);
        assert_eq!(problem.problem_type, MANDATE_CONFLICT_TYPE);
        assert_eq!(problem.title, MANDATE_CONFLICT_TITLE);
        assert_eq!(problem.detail, MANDATE_CONFLICT_DETAIL);
        assert_eq!(problem.code, MandateConflictCode::StaleRevision);
        assert_eq!(problem.instance, expected_instance);

        let serialized = serde_json::to_value(&problem).expect("serialize conflict problem");
        assert_eq!(serialized["instance"], expected_instance);
        assert!(serialized.get("errors").is_none());
        let roundtrip: MandateConflictProblem =
            serde_json::from_value(serialized).expect("roundtrip conflict problem with instance");
        assert_eq!(roundtrip, problem);
    }

    // Even a no-op payload with a stale expected_revision must fail closed with 409.
    let noop_stale = harness
        .coordinator
        .update_mandate(update_cmd(Some("balanced"), None, None, Some(0), None))
        .await
        .expect_err("stale no-op must fail closed");
    assert_eq!(
        noop_stale
            .to_conflict_problem(&expected_instance)
            .map(|p| p.code),
        Some(MandateConflictCode::StaleRevision)
    );

    let events_after = harness
        .store
        .committed_events(&room, 0)
        .await
        .expect("events after");
    assert_eq!(events_after.len(), events_before.len());
    let state = harness
        .coordinator
        .room_state("room_night_wire", "prn_owner_human")
        .await
        .expect("state");
    assert_eq!(state.mandates.len(), 1);
    assert_eq!(state.room_revision, v1.room_revision);
}

#[tokio::test]
async fn idempotency_key_replay_returns_original_result_and_conflict_fails_closed() {
    let harness = setup_harness("idempotency").await;
    let room = RoomId::parse("room_night_wire").expect("valid room id");

    let v1 = harness
        .coordinator
        .seed_initial_mandate(
            "room_night_wire",
            "prn_owner_human",
            MandateConfig::default(),
            "seed-idemp-v1-0001",
        )
        .await
        .expect("seed v1");

    let v2 = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("conservative"),
            None,
            None,
            Some(v1.room_revision),
            Some("idemp-key-v2-0001"),
        ))
        .await
        .expect("v2 commit succeeds");
    let events_after_v2 = harness
        .store
        .committed_events(&room, 0)
        .await
        .expect("events after v2");

    // Immediate identical replay returns the exact original result without duplicating versions/events.
    let replay_immediate = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("conservative"),
            None,
            None,
            Some(v1.room_revision),
            Some("idemp-key-v2-0001"),
        ))
        .await
        .expect("immediate replay succeeds");
    assert_eq!(replay_immediate, v2);
    assert_eq!(
        harness
            .store
            .committed_events(&room, 0)
            .await
            .expect("events")
            .len(),
        events_after_v2.len()
    );

    // Reusing the key with a different payload fails closed with 409 ConflictingIdempotencyKey.
    let conflict_band = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("active"),
            None,
            None,
            Some(v1.room_revision),
            Some("idemp-key-v2-0001"),
        ))
        .await
        .expect_err("reusing key with different risk_band must fail");
    let instance = mandate_problem_instance("room_night_wire");
    assert_eq!(
        conflict_band.to_conflict_problem(&instance).map(|p| p.code),
        Some(MandateConflictCode::ConflictingIdempotencyKey)
    );

    let conflict_extra_field = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("conservative"),
            Some("10y"),
            None,
            Some(v1.room_revision),
            Some("idemp-key-v2-0001"),
        ))
        .await
        .expect_err("reusing key with extra field must fail even if target matches active");
    assert_eq!(
        conflict_extra_field
            .to_conflict_problem(&instance)
            .map(|p| p.code),
        Some(MandateConflictCode::ConflictingIdempotencyKey)
    );

    // Advance to v3, then replay v2's original request: must STILL return v2's exact result!
    let v3 = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("active"),
            None,
            None,
            Some(v2.room_revision),
            Some("idemp-key-v3-0001"),
        ))
        .await
        .expect("v3 commit succeeds");
    assert_ne!(v3.mandate.artifact_id, v2.mandate.artifact_id);

    let late_replay_v2 = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("conservative"),
            None,
            None,
            Some(v1.room_revision),
            Some("idemp-key-v2-0001"),
        ))
        .await
        .expect("late replay after v3 still returns exact original v2 result");
    assert_eq!(late_replay_v2, v2);

    // Principal-scoped isolation: another room member may use the same key string independently.
    let editor_v4 = harness
        .coordinator
        .update_mandate(MandateUpdateCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_editor_human".to_string(),
            risk_band: Some("balanced".to_string()),
            horizon: None,
            coverage: None,
            expected_revision: Some(v3.room_revision),
            idempotency_key: Some("idemp-key-v2-0001".to_string()),
        })
        .await
        .expect("different principal with same idempotency_key string succeeds");
    assert!(editor_v4.changed);
    assert_eq!(editor_v4.mandate.risk_band, "balanced");

    let state = harness
        .coordinator
        .room_state("room_night_wire", "prn_owner_human")
        .await
        .expect("final state");
    assert_eq!(state.mandates.len(), 4);
    assert_eq!(state.briefings.len(), 4);
}

#[tokio::test]
async fn horizon_coverage_and_active_tolerance_chain_all_briefing_versions() {
    let harness = setup_harness("chain-versions").await;
    let v1 = harness
        .coordinator
        .seed_initial_mandate(
            "room_night_wire",
            "prn_owner_human",
            MandateConfig::default(),
            "seed-chain-v1-0001",
        )
        .await
        .expect("v1");

    // Horizon-only change (10y -> 5y)
    let v2 = harness
        .coordinator
        .update_mandate(update_cmd(
            None,
            Some("5y"),
            None,
            Some(v1.room_revision),
            Some("chain-v2-horizon"),
        ))
        .await
        .expect("v2 horizon change");
    assert_eq!(
        v2.mandate.summary.as_deref(),
        Some("Balanced · 15% cap · 5Y · US+DM")
    );

    // Coverage-only change (usdm -> global)
    let v3 = harness
        .coordinator
        .update_mandate(update_cmd(
            None,
            None,
            Some("global"),
            Some(v2.room_revision),
            Some("chain-v3-coverage"),
        ))
        .await
        .expect("v3 coverage change");
    assert_eq!(
        v3.mandate.summary.as_deref(),
        Some("Balanced · 15% cap · 5Y · GLOBAL")
    );

    // Risk band change to Active (22% cap — PRD D008 tolerance rule)
    let v4 = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("active"),
            None,
            None,
            Some(v3.room_revision),
            Some("chain-v4-active"),
        ))
        .await
        .expect("v4 active change");
    assert_eq!(
        v4.mandate.summary.as_deref(),
        Some("Active · 22% cap · 5Y · GLOBAL")
    );

    let state = harness
        .coordinator
        .room_state("room_night_wire", "prn_owner_human")
        .await
        .expect("final state");

    // Verify D008 Active AAPL tolerance: BookArtifact reports status="over" while Verdict recommends HOLD THROUGH.
    let book = state.current_book().expect("active book");
    assert_eq!(
        book.cap_status.as_ref().map(|s| s.status.as_str()),
        Some("over")
    );
    let verdict = state.current_verdict().expect("active verdict");
    assert_eq!(verdict.stance_label.as_deref(), Some("HOLD THROUGH"));
    assert_eq!(
        verdict.move_summary.as_deref(),
        Some("no forced trim · cap 22%")
    );
    assert_eq!(verdict.window_label.as_deref(), Some("re-check 07 Jan"));

    // Verify unbroken briefing supersession chain v1 -> v2 -> v3 -> v4.
    assert_eq!(state.briefings.len(), 4);
    assert_eq!(state.briefings[0].version, 1);
    assert_eq!(state.briefings[0].status, "superseded");
    assert_eq!(state.briefings[0].supersedes, None);
    for idx in 1..4 {
        assert_eq!(state.briefings[idx].version, (idx + 1) as u64);
        assert_eq!(
            state.briefings[idx].supersedes.as_deref(),
            Some(state.briefings[idx - 1].artifact_id.as_str())
        );
        let expected_status = if idx == 3 { "current" } else { "superseded" };
        assert_eq!(state.briefings[idx].status, expected_status);
    }
}

#[tokio::test]
async fn validation_and_authorization_fail_closed_without_mutating_store() {
    let harness = setup_harness("validation-auth").await;
    let room = RoomId::parse("room_night_wire").expect("room");

    // Empty patch (all fields None)
    assert!(matches!(
        harness
            .coordinator
            .update_mandate(update_cmd(None, None, None, None, None))
            .await,
        Err(MandateError::Validation(_))
    ));

    // Invalid vocabulary values (unknown or non-canonical casing)
    for bad_cmd in [
        update_cmd(Some("aggressive"), None, None, None, None),
        update_cmd(Some("Balanced"), None, None, None, None),
        update_cmd(None, Some("99y"), None, None, None),
        update_cmd(None, None, Some("mars"), None, None),
        update_cmd(Some("conservative"), None, None, None, Some("short")),
    ] {
        assert!(matches!(
            harness.coordinator.update_mandate(bad_cmd).await,
            Err(MandateError::Validation(_))
        ));
    }

    // Nonexistent room fails closed with RoomNotFound
    assert!(matches!(
        harness
            .coordinator
            .update_mandate(MandateUpdateCommand {
                room_id: "room_missing".to_string(),
                actor_principal_id: "prn_owner_human".to_string(),
                risk_band: Some("conservative".to_string()),
                horizon: None,
                coverage: None,
                expected_revision: None,
                idempotency_key: None,
            })
            .await,
        Err(MandateError::RoomNotFound)
    ));

    // Non-member actor fails closed with ActorNotRoomMember
    assert!(matches!(
        harness
            .coordinator
            .update_mandate(MandateUpdateCommand {
                room_id: "room_night_wire".to_string(),
                actor_principal_id: "prn_outsider_human".to_string(),
                risk_band: Some("conservative".to_string()),
                horizon: None,
                coverage: None,
                expected_revision: None,
                idempotency_key: None,
            })
            .await,
        Err(MandateError::ActorNotRoomMember)
    ));

    assert!(
        harness
            .store
            .committed_events(&room, 0)
            .await
            .expect("events")
            .is_empty()
    );
}

#[tokio::test]
async fn concurrent_mandate_updates_serialize_cleanly() {
    let harness = setup_harness("concurrency").await;
    let v1 = harness
        .coordinator
        .seed_initial_mandate(
            "room_night_wire",
            "prn_owner_human",
            MandateConfig::default(),
            "seed-conc-v1-0001",
        )
        .await
        .expect("seed v1");

    // 1. Two concurrent guarded updates racing on the same expected_revision: exactly one wins.
    let c1 = harness.coordinator.clone();
    let c2 = harness.coordinator.clone();
    let (r1, r2) = tokio::join!(
        c1.update_mandate(update_cmd(
            Some("conservative"),
            None,
            None,
            Some(v1.room_revision),
            Some("conc-guard-key-01"),
        )),
        c2.update_mandate(update_cmd(
            Some("active"),
            None,
            None,
            Some(v1.room_revision),
            Some("conc-guard-key-02"),
        )),
    );
    let (winner, loser) = match (r1, r2) {
        (Ok(win), Err(lose)) | (Err(lose), Ok(win)) => (win, lose),
        (Ok(_), Ok(_)) => panic!("only one guarded concurrent writer may win"),
        (Err(e1), Err(e2)) => panic!("expected one winner, got errors: {e1}; {e2}"),
    };
    assert_eq!(
        loser
            .to_conflict_problem(mandate_problem_instance("room_night_wire"))
            .map(|p| p.code),
        Some(MandateConflictCode::StaleRevision)
    );
    assert!(winner.changed);

    // 2. Two concurrent identical idempotent retries converge on one committed version.
    let target_band = if winner.mandate.risk_band == "conservative" {
        "active"
    } else {
        "conservative"
    };
    let c3 = harness.coordinator.clone();
    let c4 = harness.coordinator.clone();
    let (rep1, rep2) = tokio::join!(
        c3.update_mandate(update_cmd(
            Some(target_band),
            None,
            None,
            Some(winner.room_revision),
            Some("conc-idemp-shared-01"),
        )),
        c4.update_mandate(update_cmd(
            Some(target_band),
            None,
            None,
            Some(winner.room_revision),
            Some("conc-idemp-shared-01"),
        )),
    );
    let rep1 = rep1.expect("first concurrent idempotent call succeeds");
    let rep2 = rep2.expect("second concurrent idempotent call succeeds");
    assert_eq!(rep1, rep2);

    // 3. Two concurrent unguarded distinct updates serialize cleanly via internal CAS retries.
    let c5 = harness.coordinator.clone();
    let c6 = harness.coordinator.clone();
    let (u1, u2) = tokio::join!(
        c5.update_mandate(update_cmd(None, Some("5y"), None, None, None)),
        c6.update_mandate(update_cmd(None, None, Some("global"), None, None)),
    );
    u1.expect("first unguarded update succeeds");
    u2.expect("second unguarded update succeeds");

    let state = harness
        .coordinator
        .room_state("room_night_wire", "prn_owner_human")
        .await
        .expect("final state");
    assert_eq!(state.mandates.len(), 5);
    assert_eq!(state.briefings.len(), 5);
    let current_count = state
        .mandates
        .iter()
        .filter(|m| m.mandate.status == "current")
        .count();
    assert_eq!(current_count, 1, "exactly one mandate may remain current");
    let current_briefings = state
        .briefings
        .iter()
        .filter(|b| b.status == "current")
        .count();
    assert_eq!(
        current_briefings, 1,
        "exactly one briefing may remain current"
    );
    for idx in 1..state.briefings.len() {
        assert_eq!(
            state.briefings[idx].supersedes.as_deref(),
            Some(state.briefings[idx - 1].artifact_id.as_str())
        );
    }
}

#[tokio::test]
async fn reopening_sqlite_store_after_restart_preserves_mandates_briefings_and_events() {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "terminalq-mandate-restart-{}-{seq}.sqlite3",
        std::process::id()
    ));

    let (expected_v1, expected_v2) = {
        let pool = connect_pool(&path).await;
        sqlx::raw_sql(INITIAL_MIGRATION)
            .execute(&pool)
            .await
            .expect("initial");
        sqlx::raw_sql(DISPATCH_MIGRATION)
            .execute(&pool)
            .await
            .expect("dispatch");
        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at) \
             VALUES ('prn_owner_human', 'human', 'Demo Owner', '2026-12-22T22:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("owner");
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at) \
             VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-12-22T22:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("room");
        terminalq_store::migrations::migrate(&pool)
            .await
            .expect("migrate");
        let store = AtomicMutationStore::new(pool);
        store.initialize().await.expect("init");
        let coordinator = NightWireMandateCoordinator::new(store);

        let v1 = coordinator
            .seed_initial_mandate(
                "room_night_wire",
                "prn_owner_human",
                MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::UsDm),
                "restart-seed-v1-0001",
            )
            .await
            .expect("seed v1");
        let v2 = coordinator
            .update_mandate(update_cmd(
                Some("conservative"),
                Some("20y"),
                Some("us"),
                Some(v1.room_revision),
                Some("restart-update-v2-0001"),
            ))
            .await
            .expect("update v2");
        (v1, v2)
    };

    // Reopen fresh SQLite connection pool from disk.
    let reopened_pool = connect_pool(&path).await;
    let reopened_store = AtomicMutationStore::new(reopened_pool);
    reopened_store.initialize().await.expect("re-init");
    let reopened_coordinator = NightWireMandateCoordinator::new(reopened_store.clone());

    let mandates = reopened_coordinator
        .mandate_history("room_night_wire", "prn_owner_human")
        .await
        .expect("mandate history after restart");
    assert_eq!(mandates.len(), 2);
    assert_eq!(
        mandates[0].mandate.artifact_id,
        expected_v1.mandate.artifact_id
    );
    assert_eq!(mandates[0].mandate.status, "superseded");
    assert_eq!(
        mandates[1].mandate.artifact_id,
        expected_v2.mandate.artifact_id
    );
    assert_eq!(mandates[1].mandate.status, "current");
    assert_eq!(
        mandates[1].mandate.summary.as_deref(),
        Some("Conservative · 10% cap · 15Y+ · US")
    );

    let briefings = reopened_coordinator
        .briefing_history("room_night_wire", "prn_owner_human")
        .await
        .expect("briefing history after restart");
    assert_eq!(briefings.len(), 2);
    assert_eq!(briefings[0].status, "superseded");
    assert_eq!(briefings[1].status, "current");
    assert_eq!(
        briefings[1].supersedes.as_deref(),
        Some(briefings[0].artifact_id.as_str())
    );

    let room = RoomId::parse("room_night_wire").expect("room");
    let events = reopened_store
        .committed_events(&room, 0)
        .await
        .expect("replay durable events including mandate.updated after restart");
    assert_eq!(
        events
            .iter()
            .filter(|e| e.event_type() == "mandate.updated")
            .count(),
        2
    );

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("sqlite3-wal"));
    let _ = std::fs::remove_file(path.with_extension("sqlite3-shm"));
}

#[test]
fn mandate_updated_event_contract_validation_fails_closed() {
    // Unknown fields rejected
    let unknown_field = NewEvent::new(
        EventId::parse("evt_mandate.0001").unwrap(),
        "mandate.updated",
        serde_json::json!({
            "artifact_id": "mandate_nw_0001",
            "revision": 1,
            "risk_band": "conservative",
            "horizon": "10y",
            "coverage": "usdm",
            "summary": "Conservative · 10% cap · 10Y · US+DM",
            "rebrief_status": "completed",
            "extra": true
        })
        .to_string(),
        "2026-12-22T22:45:00Z",
    );
    assert!(matches!(
        unknown_field,
        Err(MutationError::InvalidMutation(_))
    ));

    // `unchanged` is NOT allowed on durable `mandate.updated` events (only `queued` | `completed`)
    let unchanged_status = NewEvent::new(
        EventId::parse("evt_mandate.0002").unwrap(),
        "mandate.updated",
        serde_json::json!({
            "artifact_id": "mandate_nw_0001",
            "revision": 1,
            "risk_band": "conservative",
            "horizon": "10y",
            "coverage": "usdm",
            "summary": "Conservative · 10% cap · 10Y · US+DM",
            "rebrief_status": "unchanged"
        })
        .to_string(),
        "2026-12-22T22:45:00Z",
    );
    assert!(matches!(
        unchanged_status,
        Err(MutationError::InvalidMutation(_))
    ));

    // Revision 0 rejected
    let zero_rev = NewEvent::new(
        EventId::parse("evt_mandate.0003").unwrap(),
        "mandate.updated",
        serde_json::json!({
            "artifact_id": "mandate_nw_0001",
            "revision": 0,
            "risk_band": "conservative",
            "horizon": "10y",
            "coverage": "usdm",
            "summary": "Conservative · 10% cap · 10Y · US+DM",
            "rebrief_status": "completed"
        })
        .to_string(),
        "2026-12-22T22:45:00Z",
    );
    assert!(matches!(zero_rev, Err(MutationError::InvalidMutation(_))));

    // Invalid superseded_artifact_id rejected
    let bad_superseded = NewEvent::new(
        EventId::parse("evt_mandate.0004").unwrap(),
        "mandate.updated",
        serde_json::json!({
            "artifact_id": "mandate_nw_0001",
            "revision": 1,
            "risk_band": "conservative",
            "horizon": "10y",
            "coverage": "usdm",
            "summary": "Conservative · 10% cap · 10Y · US+DM",
            "rebrief_status": "completed",
            "superseded_artifact_id": "INVALID ID"
        })
        .to_string(),
        "2026-12-22T22:45:00Z",
    );
    assert!(matches!(
        bad_superseded,
        Err(MutationError::InvalidMutation(_))
    ));
}

#[tokio::test]
async fn concurrent_unkeyed_requests_with_same_resolved_target_never_collide_on_auto_key() {
    let harness = setup_harness("auto-key-concurrency").await;
    let v1 = harness
        .coordinator
        .seed_initial_mandate(
            "room_night_wire",
            "prn_owner_human",
            MandateConfig::default(),
            "seed-autokey-v1-0001",
        )
        .await
        .expect("seed v1");

    // Two concurrent requests with `idempotency_key: None` from the same actor that have
    // different raw payloads (`(Some("conservative"), None, None)` vs
    // `(Some("conservative"), Some("10y"), None)`) yet resolve to the exact same target mandate.
    let c1 = harness.coordinator.clone();
    let c2 = harness.coordinator.clone();
    let (r1, r2) = tokio::join!(
        c1.update_mandate(update_cmd(Some("conservative"), None, None, None, None)),
        c2.update_mandate(update_cmd(
            Some("conservative"),
            Some("10y"),
            None,
            None,
            None,
        )),
    );
    let r1 = r1.expect("first unkeyed concurrent call must not hit ConflictingIdempotencyKey");
    let r2 = r2.expect("second unkeyed concurrent call must not hit ConflictingIdempotencyKey");
    assert_ne!(
        r1.changed, r2.changed,
        "one concurrent call must commit v2 and the other must short-circuit as unchanged no-op"
    );

    // Concurrent unkeyed requests differing only in `expected_revision` (Some(cur) vs None)
    // must never collide with ConflictingIdempotencyKey.
    let latest_rev = r1.room_revision.max(r2.room_revision);
    assert!(latest_rev > v1.room_revision);
    let c3 = harness.coordinator.clone();
    let c4 = harness.coordinator.clone();
    let (r3, r4) = tokio::join!(
        c3.update_mandate(update_cmd(
            Some("active"),
            None,
            None,
            Some(latest_rev),
            None,
        )),
        c4.update_mandate(update_cmd(Some("active"), None, None, None, None)),
    );
    for outcome in [&r3, &r4] {
        if let Err(err) = outcome {
            assert_eq!(
                err.to_conflict_problem(mandate_problem_instance("room_night_wire"))
                    .map(|p| p.code),
                Some(MandateConflictCode::StaleRevision),
                "guarded loser may only see StaleRevision, never ConflictingIdempotencyKey"
            );
        }
    }
    assert!(
        r3.is_ok() || r4.is_ok(),
        "at least one concurrent active-mandate writer must succeed"
    );
}

#[derive(Debug)]
struct CrossRoomCorruptGenerator;

impl RebriefGenerator for CrossRoomCorruptGenerator {
    fn generate(&self, ctx: &RebriefContext) -> Result<GeneratedRebriefBundle, MandateError> {
        let mut bundle = FinanceRebriefGenerator.generate(ctx)?;
        bundle.book.room_id = "room_other".to_string();
        Ok(bundle)
    }
}

#[tokio::test]
async fn custom_generator_bundle_integrity_and_non_null_dissent_deserialization_fail_closed() {
    let harness = setup_harness("bundle-validation").await;
    let corrupt_coord = harness
        .coordinator
        .clone()
        .with_generator(std::sync::Arc::new(CrossRoomCorruptGenerator));
    let err = corrupt_coord
        .update_mandate(update_cmd(Some("conservative"), None, None, Some(0), None))
        .await
        .expect_err("cross-room book in generated bundle must fail closed");
    assert!(matches!(err, MandateError::CorruptState(_)));

    let room = RoomId::parse("room_night_wire").expect("room");
    assert!(
        harness
            .store
            .committed_events(&room, 0)
            .await
            .expect("events")
            .is_empty(),
        "failed bundle validation must persist zero events"
    );

    // RebriefContribution.dissent rejects explicit JSON `null`, accepts omitted/true/false.
    let base_contribution = serde_json::json!({
        "contribution_id": "ctb_nw_test",
        "room_id": "room_night_wire",
        "order": 1,
        "author": {
            "principal_id": "prn_vigil_bot",
            "kind": "bot",
            "display_name": "Vigil",
            "handle": "@risk"
        },
        "kind": "dispatch",
        "title": "Cap audit",
        "summary": "Summary",
        "body": "Body",
        "status": "filed",
        "stance": "challenges",
        "revision": 1,
        "created_at": "2026-12-22T22:45:00Z",
        "evidence_ids": ["evd_local_positions"]
    });
    let omitted: RebriefContribution =
        serde_json::from_value(base_contribution.clone()).expect("omitted dissent allowed");
    assert_eq!(omitted.dissent, None);

    let mut with_true = base_contribution.clone();
    with_true["dissent"] = serde_json::json!(true);
    let parsed_true: RebriefContribution =
        serde_json::from_value(with_true).expect("boolean dissent allowed");
    assert_eq!(parsed_true.dissent, Some(true));

    let mut with_null = base_contribution;
    with_null["dissent"] = serde_json::Value::Null;
    assert!(
        serde_json::from_value::<RebriefContribution>(with_null).is_err(),
        "explicit JSON null for non-nullable dissent field must fail closed"
    );
}

#[derive(Debug)]
struct MaxOrderCorruptGenerator;

impl RebriefGenerator for MaxOrderCorruptGenerator {
    fn generate(&self, ctx: &RebriefContext) -> Result<GeneratedRebriefBundle, MandateError> {
        let mut bundle = FinanceRebriefGenerator.generate(ctx)?;
        bundle.contributions[0].order = u64::MAX;
        bundle.contributions[1].order = u64::MAX;
        Ok(bundle)
    }
}

#[derive(Debug)]
struct DuplicateEvidenceCorruptGenerator;

impl RebriefGenerator for DuplicateEvidenceCorruptGenerator {
    fn generate(&self, ctx: &RebriefContext) -> Result<GeneratedRebriefBundle, MandateError> {
        let mut bundle = FinanceRebriefGenerator.generate(ctx)?;
        let dup = bundle.evidence[0].clone();
        bundle.evidence.push(dup);
        Ok(bundle)
    }
}

#[derive(Debug)]
struct DanglingDissentEvidenceCorruptGenerator;

impl RebriefGenerator for DanglingDissentEvidenceCorruptGenerator {
    fn generate(&self, ctx: &RebriefContext) -> Result<GeneratedRebriefBundle, MandateError> {
        let mut bundle = FinanceRebriefGenerator.generate(ctx)?;
        bundle.verdict.dissent[0].evidence_ids = vec!["evd_missing_999".to_string()];
        Ok(bundle)
    }
}

#[tokio::test]
async fn unkeyed_synthetic_runs_reproduce_identical_ids_and_guards_handle_overflow_and_schema_bounds()
 {
    // 1. Two independent stores running identical unkeyed updates in the same process
    // must produce identical artifact IDs, contribution IDs, and durable event IDs (F-002).
    let h1 = setup_harness("det-unkeyed-a").await;
    let h2 = setup_harness("det-unkeyed-b").await;
    let room = RoomId::parse("room_night_wire").expect("room");

    let r1 = h1
        .coordinator
        .update_mandate(update_cmd(Some("conservative"), None, None, Some(0), None))
        .await
        .expect("run 1 succeeds");
    let r2 = h2
        .coordinator
        .update_mandate(update_cmd(Some("conservative"), None, None, Some(0), None))
        .await
        .expect("run 2 succeeds");
    assert_eq!(r1, r2);
    let e1: Vec<String> = h1
        .store
        .committed_events(&room, 0)
        .await
        .expect("events 1")
        .into_iter()
        .map(|e| e.event_id().to_string())
        .collect();
    let e2: Vec<String> = h2
        .store
        .committed_events(&room, 0)
        .await
        .expect("events 2")
        .into_iter()
        .map(|e| e.event_id().to_string())
        .collect();
    assert_eq!(e1, e2);

    // 2. Overflow / duplicate u64::MAX order, duplicate evidence_id, and dangling nested evidence_id fail closed (F-003, F-004).
    let h3 = setup_harness("overflow-and-evidence").await;
    for generator in [
        std::sync::Arc::new(MaxOrderCorruptGenerator) as std::sync::Arc<dyn RebriefGenerator>,
        std::sync::Arc::new(DuplicateEvidenceCorruptGenerator),
        std::sync::Arc::new(DanglingDissentEvidenceCorruptGenerator),
    ] {
        let coord = h3.coordinator.clone().with_generator(generator);
        let err = coord
            .update_mandate(update_cmd(Some("conservative"), None, None, Some(0), None))
            .await
            .expect_err("corrupt custom generator bundle must fail closed");
        assert!(matches!(err, MandateError::CorruptState(_)));
    }
    assert!(
        h3.store
            .committed_events(&room, 0)
            .await
            .expect("events")
            .is_empty()
    );

    // 3. Problem.instance obeys OpenAPI maxLength: 240 and oversized room_id fails validation (F-005).
    let long_room = format!("room_{}", "a".repeat(230));
    assert!(mandate_problem_instance(&long_room).chars().count() <= 240);
    assert!(matches!(
        h3.coordinator
            .update_mandate(MandateUpdateCommand {
                room_id: long_room,
                actor_principal_id: "prn_owner_human".to_string(),
                risk_band: Some("conservative".to_string()),
                horizon: None,
                coverage: None,
                expected_revision: None,
                idempotency_key: None,
            })
            .await,
        Err(MandateError::Validation(_))
    ));

    // 4. MandateUpdateResult deserializes cleanly when optional nullable fields are omitted (F-006).
    let mut minimal_result = serde_json::to_value(&r1).expect("serialize result");
    let obj = minimal_result.as_object_mut().expect("object");
    obj.remove("superseded_artifact_id");
    obj.remove("briefing_artifact_id");
    let parsed: MandateUpdateResult =
        serde_json::from_value(minimal_result).expect("omitted optional nullable fields allowed");
    assert_eq!(parsed.superseded_artifact_id, None);
    assert_eq!(parsed.briefing_artifact_id, None);
}

#[tokio::test]
async fn consecutive_mandate_updates_preserve_prior_rebrief_comparisons_on_supersede() {
    let harness = setup_harness("preserve-comparisons").await;
    let room = RoomId::parse("room_night_wire").unwrap();
    let actor = terminalq_domain::identity::PrincipalId::parse("prn_owner_human").unwrap();

    // Seed v1 (moderate).
    harness
        .coordinator
        .seed_initial_mandate(
            "room_night_wire",
            "prn_owner_human",
            MandateConfig::default(),
            "seed-preserve-cmp-v1",
        )
        .await
        .expect("seed v1");

    // Update v1 -> v2 (conservative).
    let v2 = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("conservative"),
            None,
            None,
            None,
            Some("preserve-cmp-v2-0001"),
        ))
        .await
        .expect("update v2");
    assert!(v2.changed);

    // Update v2 -> v3 (active): superseding v2 must preserve v2's comparison!
    let v3 = harness
        .coordinator
        .update_mandate(update_cmd(
            Some("active"),
            None,
            None,
            None,
            Some("preserve-cmp-v3-0001"),
        ))
        .await
        .expect("update v3");
    assert!(v3.changed);

    // Inspect persisted night_wire_mandate resource states directly: both v2 and v3
    // must retain their persisted RebriefComparisonSummary.
    let snapshot = harness
        .store
        .authorized_room_snapshot(&room, &actor)
        .await
        .expect("room snapshot");
    let mut persisted_comparisons = Vec::new();
    for resource in snapshot.resources() {
        let value: serde_json::Value =
            serde_json::from_str(resource.state_json()).expect("valid resource json");
        if value.get("kind").and_then(serde_json::Value::as_str) == Some("night_wire_mandate") {
            if let Some(cmp) = value.get("comparison").filter(|c| !c.is_null()) {
                persisted_comparisons.push((
                    cmp["previous_version"].as_u64().unwrap(),
                    cmp["current_version"].as_u64().unwrap(),
                ));
            }
        }
    }
    persisted_comparisons.sort();
    assert_eq!(persisted_comparisons, vec![(1, 2), (2, 3)]);
}
