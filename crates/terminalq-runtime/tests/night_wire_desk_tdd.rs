use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use terminalq_domain::room::RoomId;
use terminalq_finance::{NightWireAgent, ScenarioId, night_wire_starters_for_room};
use terminalq_runtime::night_wire::{RoomSnapshot, SnapshotArtifact, SubmissionStatus};
use terminalq_runtime::night_wire_desk::{
    DeskSubmissionCommand, NightWireDeskRuntime, extract_mentioned_principal_ids,
};
use terminalq_runtime::night_wire_mandate::{
    FixedMandateClock, MandateClock, MandateConflictCode, MandateError, MandateUpdateCommand,
    NightWireMandateCoordinator, RebriefStatus,
};
use terminalq_runtime::submission::{
    NIGHT_WIRE_STARTER_PROMPT, NightWireSubmissionService, SubmissionCommand, SubmissionError,
    SyntheticSubmissionStore,
};
use terminalq_store::tx::AtomicMutationStore;

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");
const DISPATCH_MIGRATION: &str =
    include_str!("../../terminalq-store/migrations/0003_event_dispatch_cursors.sql");
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct DeskTestHarness {
    root: PathBuf,
    store_path: PathBuf,
    live_store_path: PathBuf,
    store: AtomicMutationStore,
}

impl DeskTestHarness {
    fn desk(&self) -> NightWireDeskRuntime {
        NightWireDeskRuntime::new(self.store.clone())
    }

    fn submission_service(&self) -> NightWireSubmissionService {
        let capability = SyntheticSubmissionStore::from_isolated_paths_with_store(
            &self.store_path,
            &self.live_store_path,
            self.store.clone(),
        )
        .expect("bind synthetic submission store");
        NightWireSubmissionService::new(capability)
    }
}

impl Drop for DeskTestHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn open_sqlite_store(path: &Path) -> AtomicMutationStore {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .expect("connect test sqlite database");

    let has_schema: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'principals')",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect schema");
    if !has_schema {
        sqlx::raw_sql(INITIAL_MIGRATION)
            .execute(&pool)
            .await
            .expect("apply initial migration");
    }
    let has_dispatch: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'event_dispatch_cursors')",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect dispatch cursor schema");
    if !has_dispatch {
        sqlx::raw_sql(DISPATCH_MIGRATION)
            .execute(&pool)
            .await
            .expect("apply dispatch migration");
    }

    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_owner_human', 'human', 'Demo Owner', '2026-12-22T22:40:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed owner");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_member_human', 'human', 'Desk Reader', '2026-12-22T22:40:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed member");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_outsider_human', 'human', 'Outsider', '2026-12-22T22:40:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed outsider");
    sqlx::query(
        "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
         VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-12-22T22:40:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed room");
    sqlx::query(
        "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) \
         VALUES ('room_night_wire', 'prn_member_human', 'member')",
    )
    .execute(&pool)
    .await
    .expect("seed member role");

    terminalq_store::migrations::migrate(&pool)
        .await
        .expect("run migrations");
    let store = AtomicMutationStore::new(pool);
    store.initialize().await.expect("initialize store");
    store
}

async fn setup_harness(label: &str) -> DeskTestHarness {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-nw-desk-{label}-{}-{seq}",
        std::process::id()
    ));
    let store_path = root.join("synthetic").join("store.sqlite3");
    let live_store_path = root.join("live").join("store.sqlite3");
    std::fs::create_dir_all(store_path.parent().expect("synthetic dir"))
        .expect("create synthetic dir");
    std::fs::create_dir_all(live_store_path.parent().expect("live dir")).expect("create live dir");
    let store = open_sqlite_store(&store_path).await;
    DeskTestHarness {
        root,
        store_path,
        live_store_path,
        store,
    }
}

fn desk_cmd(
    prompt: &str,
    key: &str,
    starter_id: Option<&str>,
    addressed: &[&str],
    expected_revision: Option<u64>,
) -> DeskSubmissionCommand {
    DeskSubmissionCommand {
        room_id: "room_night_wire".to_string(),
        actor_principal_id: "prn_owner_human".to_string(),
        prompt: prompt.to_string(),
        idempotency_key: key.to_string(),
        expected_revision,
        starter_id: starter_id.map(str::to_string),
        addressed_principal_ids: addressed.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn assert_snapshot_integrity(snapshot: &RoomSnapshot) {
    assert_eq!(snapshot.room.profile, "night_wire");
    assert_eq!(snapshot.mode, "synthetic");
    assert!(snapshot.synthetic);
    assert_eq!(snapshot.revision, snapshot.room.revision);
    assert!(snapshot.watermark.event_seq >= 0);

    let starters = snapshot
        .starters
        .as_ref()
        .expect("Night Wire snapshot must expose starters[]");
    assert_eq!(
        starters,
        &night_wire_starters_for_room(snapshot.counts.human_participants > 1)
    );

    // All 5 Night Wire specialist bots present with contract-valid live fields.
    for agent in NightWireAgent::ALL {
        let bot = snapshot
            .participants
            .iter()
            .find(|p| p["principal_id"] == agent.principal_id())
            .unwrap_or_else(|| panic!("missing specialist {}", agent.callsign()));
        assert_eq!(bot["kind"], "bot");
        assert_eq!(bot["role"], "bot");
        assert_eq!(bot["callsign"], agent.callsign());
        assert_eq!(bot["mark"], agent.mark());
        assert_eq!(bot["handle"], agent.handle());
        assert_eq!(bot["specialty"], agent.specialty());
        let activity = bot["activity"].as_str().expect("bot activity string");
        assert!(!activity.is_empty());
        assert!(
            activity.chars().count() <= 40,
            "activity for {} exceeded 40 chars: {activity}",
            agent.callsign()
        );
        assert!(matches!(
            bot["activity_status"].as_str(),
            Some(
                "ready"
                    | "reading"
                    | "dissent"
                    | "watching"
                    | "awaiting_approval"
                    | "paused"
                    | "unavailable"
            )
        ));
    }

    // Evidence IDs unique.
    let mut evidence_ids = BTreeSet::new();
    for item in &snapshot.evidence {
        assert_eq!(item.room_id, snapshot.room.room_id);
        assert!(
            evidence_ids.insert(item.evidence_id.as_str()),
            "duplicate evidence_id {}",
            item.evidence_id
        );
    }

    // Contributions strictly ascending by order and all evidence links valid.
    let mut prev_order = 0_u64;
    let mut msg_count = 0;
    let mut disp_count = 0;
    let mut synth_count = 0;
    for contribution in &snapshot.contributions {
        let order = contribution["order"].as_u64().expect("contribution order");
        assert!(
            order > prev_order,
            "contributions must be strictly ascending: {prev_order} -> {order}"
        );
        prev_order = order;
        match contribution["kind"].as_str().expect("kind") {
            "message" => {
                msg_count += 1;
                assert!(contribution["stance"].is_null());
            }
            "dispatch" => disp_count += 1,
            "synthesis" => synth_count += 1,
            other => panic!("unexpected contribution kind {other}"),
        }
        for eid in contribution["evidence_ids"]
            .as_array()
            .expect("evidence_ids")
        {
            let eid = eid.as_str().expect("evidence_id string");
            assert!(
                evidence_ids.contains(eid),
                "contribution references unknown evidence_id {eid}"
            );
        }
    }

    // Artifact links & conflict-first ledger invariants.
    let mut dissent_count = 0;
    for artifact in &snapshot.artifacts {
        match artifact {
            SnapshotArtifact::Briefing(brief) => {
                for eid in &brief.evidence_ids {
                    assert!(
                        evidence_ids.contains(eid.as_str()),
                        "briefing references unknown evidence_id {eid}"
                    );
                }
            }
            SnapshotArtifact::Verdict(verdict) => {
                dissent_count += verdict.dissent.len();
                assert!(verdict.stance_label.is_some());
                assert!(verdict.move_summary.is_some());
                assert!(verdict.window_label.is_some());
                assert!(verdict.foot_note.is_some());
                for dissent in &verdict.dissent {
                    for eid in &dissent.evidence_ids {
                        assert!(
                            evidence_ids.contains(eid.as_str()),
                            "dissent references unknown evidence_id {eid}"
                        );
                    }
                }
            }
            SnapshotArtifact::Ledger(ledger) => {
                assert!(ledger.entries.is_empty(), "D005: entries must stay []");
                let rows = ledger
                    .provenance_entries
                    .as_ref()
                    .expect("provenance_entries");
                let flagged = rows.iter().filter(|r| r.status == "flag").count();
                assert_eq!(ledger.conflict_count, Some(flagged));
                assert!(
                    rows.iter()
                        .enumerate()
                        .all(|(idx, r)| r.status != "flag" || idx < 3),
                    "all flagged conflicts must appear in indices 0..3"
                );
                for row in rows {
                    for eid in &row.evidence_ids {
                        assert!(
                            evidence_ids.contains(eid.as_str()),
                            "ledger entry {} references unknown evidence_id {eid}",
                            row.entry_id
                        );
                    }
                }
            }
            SnapshotArtifact::Mandate(mandate) => {
                assert!(mandate.horizon.is_some());
                assert!(mandate.coverage.is_some());
                assert!(mandate.summary.is_some());
                assert!(mandate.options.is_some());
            }
            SnapshotArtifact::Book(book) => {
                assert!(book.cap_status.is_some());
                assert!(book.target_mix_display.is_some());
                for pos in &book.positions {
                    if matches!(pos.symbol.as_str(), "AAPL" | "MSFT" | "NVDA") {
                        assert!(pos.cap_eligible, "{} must be cap_eligible", pos.symbol);
                    } else {
                        assert!(!pos.cap_eligible, "{} must not be cap_eligible", pos.symbol);
                        assert!(
                            !pos.flags.iter().any(|f| f == "cap"),
                            "non-eligible {} must never carry cap flag",
                            pos.symbol
                        );
                    }
                    if pos.symbol == "CASH" {
                        assert_eq!(pos.last_price, None);
                        assert_eq!(pos.change_pct, None);
                        assert_eq!(pos.last_display, "—");
                        assert_eq!(pos.change_display, "—");
                    }
                }
            }
        }
    }

    assert_eq!(snapshot.counts.participants, snapshot.participants.len());
    assert_eq!(
        snapshot.counts.human_participants + snapshot.counts.bot_participants,
        snapshot.participants.len()
    );
    assert_eq!(snapshot.counts.bot_participants, 5);
    assert_eq!(snapshot.counts.contributions, snapshot.contributions.len());
    assert_eq!(snapshot.counts.messages, msg_count);
    assert_eq!(snapshot.counts.dispatches, disp_count);
    assert_eq!(snapshot.counts.syntheses, synth_count);
    assert_eq!(snapshot.counts.evidence_items, snapshot.evidence.len());
    assert_eq!(snapshot.counts.dissent_items, dissent_count);
}

#[tokio::test]
async fn open_room_deterministically_seeds_five_agent_desk_and_enriched_snapshot() {
    let harness = setup_harness("open-room").await;
    let desk = harness.desk();

    let first = desk
        .open_room("room_night_wire", "prn_owner_human")
        .await
        .expect("opening Night Wire desk room succeeds");
    assert_snapshot_integrity(&first);

    assert_eq!(first.counts.messages, 1);
    assert_eq!(first.counts.dispatches, 5);
    assert_eq!(first.counts.syntheses, 1);
    assert_eq!(first.counts.contributions, 7);
    assert_eq!(first.counts.dissent_items, 1);
    assert!(first.revision > 0);
    assert!(first.watermark.event_seq > 0);

    let dispatch_callsigns: Vec<&str> = first
        .contributions
        .iter()
        .filter(|c| c["kind"] == "dispatch")
        .map(|c| c["author"]["principal_id"].as_str().expect("principal_id"))
        .collect();
    assert_eq!(
        dispatch_callsigns,
        vec![
            "prn_mara_bot",
            "prn_vigil_bot",
            "prn_quill_bot",
            "prn_ledger_bot",
            "prn_atlas_bot",
        ]
    );
    let synthesis = first
        .contributions
        .iter()
        .find(|c| c["kind"] == "synthesis")
        .expect("ATLAS synthesis present");
    assert_eq!(synthesis["author"]["principal_id"], "prn_atlas_bot");

    let vigil = first
        .participants
        .iter()
        .find(|p| p["principal_id"] == "prn_vigil_bot")
        .expect("VIGIL participant");
    assert_eq!(vigil["activity_status"], "dissent");
    assert_eq!(vigil["activity"], "over cap +7.1 pts");

    let verdict = first
        .artifacts
        .iter()
        .find_map(|a| match a {
            SnapshotArtifact::Verdict(v) if v.status == "current" => Some(v),
            _ => None,
        })
        .expect("current verdict");
    assert_eq!(verdict.stance_label.as_deref(), Some("HOLD & TRIM"));
    assert_eq!(
        verdict.move_summary.as_deref(),
        Some("−7.1 pts to 15% · ≈\u{00A0}$8,650")
    );
    assert_eq!(
        verdict.window_label.as_deref(),
        Some("into strength, before 06 Jan")
    );

    let filing = first.filing.as_ref().expect("filing progress present");
    assert_eq!(filing.status, SubmissionStatus::Filed);
    assert_eq!(filing.starter_id.as_deref(), Some("str_aapl_earnings"));
    assert_eq!(filing.convened_ms, Some(69_000));

    // Re-opening is an idempotent no-op.
    let second = desk
        .open_room("room_night_wire", "prn_owner_human")
        .await
        .expect("second open_room succeeds");
    assert_eq!(second, first);

    // NightWireSubmissionService::room_snapshot automatically returns the enriched snapshot.
    let via_service = harness
        .submission_service()
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("submission service returns enriched snapshot");
    assert_eq!(via_service, first);
}

#[tokio::test]
async fn all_three_starters_across_all_three_risk_bands_persist_exact_stances() {
    let cases = [
        (
            "conservative",
            ScenarioId::AaplEarnings,
            "CAP NOW",
            "−12.1 pts to 10% · ≈\u{00A0}$14,750",
            "before 06 Jan print",
            "over",
        ),
        (
            "conservative",
            ScenarioId::PortfolioDrift,
            "CAP, THEN REBALANCE",
            "≈\u{00A0}$11,200 to BND + cap at 10%",
            "over two contributions",
            "over",
        ),
        (
            "conservative",
            ScenarioId::NvdaPrint,
            "HOLD · NO ADD",
            "no change · 8.0% weight",
            "through the print",
            "over",
        ),
        (
            "balanced",
            ScenarioId::AaplEarnings,
            "HOLD & TRIM",
            "−7.1 pts to 15% · ≈\u{00A0}$8,650",
            "into strength, before 06 Jan",
            "over",
        ),
        (
            "balanced",
            ScenarioId::PortfolioDrift,
            "REBALANCE",
            "−9.2 pts · ≈\u{00A0}$11,200 to BND",
            "next two contributions, 02–16 Jan",
            "over",
        ),
        (
            "balanced",
            ScenarioId::NvdaPrint,
            "HOLD THROUGH PRINT",
            "no change · 8.0% weight",
            "re-check after the guide",
            "over",
        ),
        (
            "active",
            ScenarioId::AaplEarnings,
            "HOLD THROUGH",
            "no forced trim · cap 22%",
            "re-check 07 Jan",
            "over",
        ),
        (
            "active",
            ScenarioId::PortfolioDrift,
            "TOLERATE DRIFT",
            "trim only above 96%",
            "re-check 02 Jan",
            "over",
        ),
        (
            "active",
            ScenarioId::NvdaPrint,
            "HOLD · ADD AFTER",
            "add only after guide · max 12%",
            "after the print",
            "over",
        ),
    ];

    for (index, (band, scenario, expected_stance, expected_move, expected_window, expected_cap)) in
        cases.into_iter().enumerate()
    {
        let harness = setup_harness(&format!("matrix-{index}")).await;
        let desk = harness.desk();

        if band != "balanced" {
            let updated = desk
                .update_mandate(MandateUpdateCommand {
                    room_id: "room_night_wire".to_string(),
                    actor_principal_id: "prn_owner_human".to_string(),
                    risk_band: Some(band.to_string()),
                    horizon: None,
                    coverage: None,
                    expected_revision: Some(0),
                    idempotency_key: Some(format!("matrix-band-{index:04}")),
                })
                .await
                .expect("set risk band");
            assert!(updated.changed);
        }

        let result = desk
            .submit(desk_cmd(
                scenario.prompt(),
                &format!("matrix-submit-{index:04}"),
                Some(scenario.as_str()),
                &[],
                None,
            ))
            .await
            .expect("starter submission succeeds");

        assert_eq!(result.status, SubmissionStatus::Filed);
        assert_eq!(result.dispatches.len(), 5);
        assert!(result.lede.as_deref().is_some_and(|s| !s.is_empty()));
        assert_eq!(result.filing.starter_id.as_deref(), Some(scenario.as_str()));

        let snapshot = desk
            .room_snapshot("room_night_wire", "prn_owner_human")
            .await
            .expect("snapshot");
        assert_snapshot_integrity(&snapshot);

        let verdict = snapshot
            .artifacts
            .iter()
            .find_map(|a| match a {
                SnapshotArtifact::Verdict(v) if v.status == "current" => Some(v),
                _ => None,
            })
            .expect("current verdict");
        assert_eq!(
            verdict.stance_label.as_deref(),
            Some(expected_stance),
            "band={band} scenario={}",
            scenario.as_str()
        );
        assert_eq!(
            verdict.move_summary.as_deref(),
            Some(expected_move),
            "band={band} scenario={}",
            scenario.as_str()
        );
        assert_eq!(
            verdict.window_label.as_deref(),
            Some(expected_window),
            "band={band} scenario={}",
            scenario.as_str()
        );

        let book = snapshot
            .artifacts
            .iter()
            .find_map(|a| match a {
                SnapshotArtifact::Book(b) if b.status == "current" => Some(b),
                _ => None,
            })
            .expect("current book");
        let cap_status = book.cap_status.as_ref().expect("book cap_status");
        assert_eq!(cap_status.status, expected_cap);
        assert_eq!(cap_status.symbol.as_deref(), Some("AAPL"));

        // Conservative band must also flag MSFT as secondary breach in top-3 ledger rows (D002).
        if band == "conservative" {
            let msft = book
                .positions
                .iter()
                .find(|p| p.symbol == "MSFT")
                .expect("MSFT position");
            assert!(msft.flags.iter().any(|f| f == "cap"));
            let ledger = snapshot
                .artifacts
                .iter()
                .find_map(|a| match a {
                    SnapshotArtifact::Ledger(l) if l.status == "current" => Some(l),
                    _ => None,
                })
                .expect("current ledger");
            let rows = ledger
                .provenance_entries
                .as_ref()
                .expect("provenance entries");
            assert!(
                rows.iter()
                    .take(3)
                    .any(|row| row.status == "flag" && row.text.contains("MSFT")),
                "Conservative ledger must surface MSFT secondary breach in top 3 rows"
            );
        }
    }
}

#[tokio::test]
async fn matching_freeform_prompts_route_and_unknown_starter_id_fails_closed() {
    let harness = setup_harness("routing").await;
    let desk = harness.desk();
    let room = RoomId::parse("room_night_wire").expect("room id");

    // Unknown starter_id fails closed with zero writes.
    let err = desk
        .submit(desk_cmd(
            "How exposed am I to AAPL?",
            "route-invalid-starter",
            Some("str_not_a_real_starter"),
            &[],
            Some(0),
        ))
        .await
        .expect_err("unknown starter_id must fail closed");
    assert!(matches!(err, SubmissionError::InvalidRequest));
    assert_eq!(harness.store.room_revision(&room).await.unwrap().get(), 0);

    // Matching free-form prompt without starter_id routes to str_nvda_print.
    let nvda = desk
        .submit(desk_cmd(
            "How exposed is my book to NVIDIA earnings?",
            "route-freeform-nvda",
            None,
            &[],
            Some(0),
        ))
        .await
        .expect("matching free-form NVDA prompt files");
    assert_eq!(nvda.status, SubmissionStatus::Filed);
    assert_eq!(nvda.dispatches.len(), 5);
    assert_eq!(nvda.filing.starter_id.as_deref(), Some("str_nvda_print"));

    // Matching free-form drift prompt without starter_id routes to str_portfolio_drift.
    let drift = desk
        .submit(desk_cmd(
            "Should I rebalance my drifted allocation?",
            "route-freeform-drift",
            None,
            &[],
            Some(nvda.revision),
        ))
        .await
        .expect("matching free-form drift prompt files");
    assert_eq!(drift.status, SubmissionStatus::Filed);
    assert_eq!(
        drift.filing.starter_id.as_deref(),
        Some("str_portfolio_drift")
    );
}

#[tokio::test]
async fn addressed_principal_ids_records_and_respects_addressing_independently_of_display_filtering()
 {
    let harness = setup_harness("addressing").await;
    let desk = harness.desk();
    let room = RoomId::parse("room_night_wire").expect("room id");

    assert_eq!(
        extract_mentioned_principal_ids("@risk @macro How exposed am I to AAPL?"),
        vec!["prn_vigil_bot".to_string(), "prn_mara_bot".to_string()]
    );

    // Duplicate addressed_principal_ids fail closed without writing.
    let dup_err = desk
        .submit(desk_cmd(
            "@risk How exposed am I to AAPL?",
            "addr-dup-0001",
            Some("str_aapl_earnings"),
            &["prn_vigil_bot", "prn_vigil_bot"],
            Some(0),
        ))
        .await
        .expect_err("duplicate addressed_principal_ids must fail closed");
    assert!(matches!(dup_err, SubmissionError::InvalidRequest));
    assert_eq!(harness.store.room_revision(&room).await.unwrap().get(), 0);

    // Unknown specialist principal fails closed without writing.
    let unknown_err = desk
        .submit(desk_cmd(
            "How exposed am I to AAPL?",
            "addr-unknown-0001",
            Some("str_aapl_earnings"),
            &["prn_nonexistent_bot"],
            Some(0),
        ))
        .await
        .expect_err("unknown addressed principal must fail closed");
    assert!(matches!(unknown_err, SubmissionError::InvalidRequest));
    assert_eq!(harness.store.room_revision(&room).await.unwrap().get(), 0);

    // Explicitly address VIGIL only.
    let vigil_only = desk
        .submit(desk_cmd(
            "@risk How exposed am I to AAPL into the earnings print?",
            "addr-vigil-0001",
            None,
            &["prn_vigil_bot"],
            Some(0),
        ))
        .await
        .expect("addressed VIGIL submission succeeds");
    assert_eq!(vigil_only.status, SubmissionStatus::Filed);
    assert_eq!(vigil_only.dispatches.len(), 1);
    assert_eq!(
        vigil_only.dispatches[0].author.principal_id,
        "prn_vigil_bot"
    );
    assert!(vigil_only.filing.steps[0].label.contains("VIGIL"));

    // Idempotency conflict if same key is reused with different addressing.
    let conflict = desk
        .submit(desk_cmd(
            "@risk How exposed am I to AAPL into the earnings print?",
            "addr-vigil-0001",
            None,
            &["prn_mara_bot"],
            Some(0),
        ))
        .await
        .expect_err("changing addressed_principal_ids on same key must conflict");
    assert!(matches!(conflict, SubmissionError::IdempotencyConflict));

    // Durable submission record preserves exact addressed_principal_ids.
    let records = desk
        .submission_records("room_night_wire", "prn_owner_human")
        .await
        .expect("read submission records");
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].addressed_principal_ids,
        vec!["prn_vigil_bot".to_string()]
    );
    assert_eq!(records[0].scenario_id, Some(ScenarioId::AaplEarnings));

    let snap_after_vigil = desk
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("snapshot after vigil-only submission");
    assert_snapshot_integrity(&snap_after_vigil);
    assert_eq!(snap_after_vigil.counts.dispatches, 1);
    assert_eq!(snap_after_vigil.counts.syntheses, 1);
    assert_eq!(snap_after_vigil.counts.dissent_items, 1);
    let mara = snap_after_vigil
        .participants
        .iter()
        .find(|p| p["principal_id"] == "prn_mara_bot")
        .expect("MARA participant");
    assert_eq!(mara["activity_status"], "watching");
    let vigil = snap_after_vigil
        .participants
        .iter()
        .find(|p| p["principal_id"] == "prn_vigil_bot")
        .expect("VIGIL participant");
    assert_eq!(vigil["activity_status"], "dissent");

    // Next, address MARA only (excluding VIGIL): only MARA files and verdict dissent is empty.
    let mara_only = desk
        .submit(desk_cmd(
            "@macro How exposed am I to AAPL into the earnings print?",
            "addr-mara-0001",
            None,
            &["prn_mara_bot"],
            Some(vigil_only.revision),
        ))
        .await
        .expect("addressed MARA submission succeeds");
    assert_eq!(mara_only.dispatches.len(), 1);
    assert_eq!(mara_only.dispatches[0].author.principal_id, "prn_mara_bot");

    let snap_after_mara = desk
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("snapshot after mara-only submission");
    assert_snapshot_integrity(&snap_after_mara);
    let current_verdict = snap_after_mara
        .artifacts
        .iter()
        .find_map(|a| match a {
            SnapshotArtifact::Verdict(v) if v.status == "current" => Some(v),
            _ => None,
        })
        .expect("current verdict");
    assert!(
        current_verdict.dissent.is_empty(),
        "when VIGIL is not addressed, current verdict carries no unaddressed VIGIL dissent"
    );
    let vigil_after = snap_after_mara
        .participants
        .iter()
        .find(|p| p["principal_id"] == "prn_vigil_bot")
        .expect("VIGIL participant");
    assert_eq!(vigil_after["activity_status"], "watching");
}

#[tokio::test]
async fn unsupported_synthetic_prompt_returns_honest_scope_explanation_and_preserves_artifacts() {
    let harness = setup_harness("unsupported").await;
    let desk = harness.desk();

    let opened = desk
        .open_room("room_night_wire", "prn_owner_human")
        .await
        .expect("open room");
    let artifacts_before = opened.artifacts.clone();
    let contributions_before = opened.contributions.clone();

    let prompt = "Should I buy Tesla calls before next week?";
    let unsupported = desk
        .submit(desk_cmd(
            prompt,
            "unsupported-tsla-0001",
            None,
            &[],
            Some(opened.revision),
        ))
        .await
        .expect("unsupported prompt returns controlled outcome");

    assert_eq!(unsupported.status, SubmissionStatus::Unsupported);
    assert!(unsupported.lede.is_none());
    assert!(unsupported.dispatches.is_empty());
    assert!(unsupported.artifact_ids.is_empty());
    assert_eq!(unsupported.filing.status, SubmissionStatus::Unsupported);
    assert!(unsupported.filing.starter_id.is_none());
    assert!(unsupported.filing.completed_at.is_none());

    let explanation = unsupported
        .scope_explanation
        .as_deref()
        .expect("honest scope explanation");
    assert_eq!(
        unsupported.filing.scope_explanation.as_deref(),
        Some(explanation)
    );
    for expected_token in [
        "str_aapl_earnings",
        "str_portfolio_drift",
        "str_nvda_print",
        "ATLAS",
        "MARA",
        "VIGIL",
        "QUILL",
        "LEDGER",
    ] {
        assert!(
            explanation.contains(expected_token),
            "scope_explanation missing {expected_token}: {explanation}"
        );
    }
    assert!(
        !explanation.to_ascii_lowercase().contains("tesla"),
        "scope_explanation must never echo user prompt text"
    );

    // Replay returns identical result without advancing revision.
    let replayed = desk
        .submit(desk_cmd(
            prompt,
            "unsupported-tsla-0001",
            None,
            &[],
            Some(opened.revision),
        ))
        .await
        .expect("idempotent replay");
    assert_eq!(replayed, unsupported);

    // Conflicting key reuse fails closed.
    let conflict = desk
        .submit(desk_cmd(
            "Compare AAPL vs NVDA",
            "unsupported-tsla-0001",
            None,
            &[],
            Some(unsupported.revision),
        ))
        .await
        .expect_err("different prompt on same key must conflict");
    assert!(matches!(conflict, SubmissionError::IdempotencyConflict));

    // Existing artifacts and contributions remain preserved intact.
    let after = desk
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("snapshot after unsupported");
    assert_snapshot_integrity(&after);
    assert_eq!(after.revision, unsupported.revision);
    assert_eq!(after.artifacts, artifacts_before);
    assert_eq!(after.contributions, contributions_before);
    assert_eq!(after.filing.as_ref(), Some(&unsupported.filing));
}

#[tokio::test]
async fn mandate_rebrief_after_scenario_submission_preserves_history_and_updates_active_scenario() {
    let harness = setup_harness("mandate-rebrief").await;
    let desk = harness.desk();
    let room = RoomId::parse("room_night_wire").expect("room id");

    // 1. Submit Portfolio Drift under default Balanced mandate.
    let drift_v1 = desk
        .submit(desk_cmd(
            ScenarioId::PortfolioDrift.prompt(),
            "drift-v1-0001",
            Some("str_portfolio_drift"),
            &[],
            Some(0),
        ))
        .await
        .expect("initial drift filing");
    assert_eq!(drift_v1.status, SubmissionStatus::Filed);

    let snap_v1 = desk
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("v1 snapshot");
    assert_snapshot_integrity(&snap_v1);
    let brief_v1 = snap_v1
        .artifacts
        .iter()
        .find_map(|a| match a {
            SnapshotArtifact::Briefing(b) if b.status == "current" => Some(b.clone()),
            _ => None,
        })
        .expect("briefing v1");
    assert_eq!(brief_v1.version, 1);

    // 2. No-op mandate save creates zero new versions and zero events.
    let events_before_noop = harness
        .store
        .committed_events(&room, 0)
        .await
        .unwrap()
        .len();
    let noop = desk
        .update_mandate(MandateUpdateCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_owner_human".to_string(),
            risk_band: Some("balanced".to_string()),
            horizon: Some("10y".to_string()),
            coverage: Some("usdm".to_string()),
            expected_revision: Some(snap_v1.revision),
            idempotency_key: Some("mandate-noop-0001".to_string()),
        })
        .await
        .expect("no-op mandate save");
    assert!(!noop.changed);
    assert_eq!(noop.rebrief_status, RebriefStatus::Unchanged);
    assert_eq!(noop.room_revision, snap_v1.revision);
    assert_eq!(
        harness
            .store
            .committed_events(&room, 0)
            .await
            .unwrap()
            .len(),
        events_before_noop
    );

    // 3. Effective mandate update to Conservative re-briefs Portfolio Drift -> CAP, THEN REBALANCE.
    let v2 = desk
        .update_mandate(MandateUpdateCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_owner_human".to_string(),
            risk_band: Some("conservative".to_string()),
            horizon: None,
            coverage: None,
            expected_revision: Some(snap_v1.revision),
            idempotency_key: Some("mandate-cons-0001".to_string()),
        })
        .await
        .expect("effective mandate update succeeds");
    assert!(v2.changed);
    assert_eq!(v2.rebrief_status, RebriefStatus::Completed);
    assert!(v2.superseded_artifact_id.is_some());
    let brief_v2_id = v2.briefing_artifact_id.clone().expect("v2 briefing id");

    // Stale expected_revision fails closed with MandateConflictCode::StaleRevision.
    let stale_err = desk
        .update_mandate(MandateUpdateCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_owner_human".to_string(),
            risk_band: Some("active".to_string()),
            horizon: None,
            coverage: None,
            expected_revision: Some(snap_v1.revision),
            idempotency_key: Some("mandate-stale-0001".to_string()),
        })
        .await
        .expect_err("stale revision must fail closed");
    assert!(matches!(
        stale_err,
        MandateError::Conflict {
            code: MandateConflictCode::StaleRevision,
            ..
        }
    ));

    let snap_v2 = desk
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("v2 snapshot");
    assert_snapshot_integrity(&snap_v2);
    assert!(snap_v2.watermark.event_seq > snap_v1.watermark.event_seq);

    // Verify preserved v1 briefing + linked v2 briefing.
    let briefings: Vec<_> = snap_v2
        .artifacts
        .iter()
        .filter_map(|a| match a {
            SnapshotArtifact::Briefing(b) => Some(b),
            _ => None,
        })
        .collect();
    assert_eq!(briefings.len(), 2);
    assert_eq!(briefings[0].artifact_id, brief_v1.artifact_id);
    assert_eq!(briefings[0].version, 1);
    assert_eq!(briefings[0].status, "superseded");
    assert_eq!(briefings[0].lede, brief_v1.lede);
    assert_eq!(briefings[1].artifact_id, brief_v2_id);
    assert_eq!(briefings[1].version, 2);
    assert_eq!(briefings[1].status, "current");
    assert_eq!(
        briefings[1].supersedes.as_deref(),
        Some(brief_v1.artifact_id.as_str())
    );

    // Verify Portfolio Drift × Conservative stance (D001) and live VIGIL activity update.
    let verdict_v2 = snap_v2
        .artifacts
        .iter()
        .find_map(|a| match a {
            SnapshotArtifact::Verdict(v) if v.status == "current" => Some(v),
            _ => None,
        })
        .expect("current verdict v2");
    assert_eq!(
        verdict_v2.stance_label.as_deref(),
        Some("CAP, THEN REBALANCE")
    );
    assert_eq!(
        verdict_v2.move_summary.as_deref(),
        Some("≈\u{00A0}$11,200 to BND + cap at 10%")
    );

    let vigil = snap_v2
        .participants
        .iter()
        .find(|p| p["principal_id"] == "prn_vigil_bot")
        .expect("VIGIL participant");
    assert_eq!(vigil["activity_status"], "dissent");
    assert!(
        vigil["activity"]
            .as_str()
            .is_some_and(|text| text.contains("12.1") || text.contains("cap")),
        "VIGIL live activity must reflect conservative band: {vigil}"
    );

    // Verify ordered durable events after commit: mandate.updated precedes re-brief artifacts & dispatches.
    let new_events = harness
        .store
        .committed_events(&room, snap_v1.watermark.event_seq)
        .await
        .expect("new mandate events");
    assert_eq!(new_events[0].event_type(), "mandate.updated");
    assert!(
        new_events
            .iter()
            .any(|e| e.event_type() == "artifact.published")
    );
    assert!(
        new_events
            .iter()
            .any(|e| e.event_type() == "contribution.created")
    );
}

#[tokio::test]
async fn restart_reproduces_identical_snapshot_preserved_briefings_and_monotonic_watermarks() {
    let harness = setup_harness("restart").await;
    let store_path = harness.store_path.clone();
    let live_store_path = harness.live_store_path.clone();
    let room = RoomId::parse("room_night_wire").expect("room id");

    let (before_snapshot, before_records, before_event_count) = {
        let desk = harness.desk();
        let opened = desk
            .open_room("room_night_wire", "prn_owner_human")
            .await
            .expect("open room");
        let nvda = desk
            .submit(desk_cmd(
                ScenarioId::NvdaPrint.prompt(),
                "restart-nvda-0001",
                Some("str_nvda_print"),
                &[],
                Some(opened.revision),
            ))
            .await
            .expect("nvda submission");
        let mandate_v2 = desk
            .update_mandate(MandateUpdateCommand {
                room_id: "room_night_wire".to_string(),
                actor_principal_id: "prn_owner_human".to_string(),
                risk_band: Some("active".to_string()),
                horizon: Some("20y".to_string()),
                coverage: Some("global".to_string()),
                expected_revision: Some(nvda.revision),
                idempotency_key: Some("restart-mandate-0001".to_string()),
            })
            .await
            .expect("mandate update");
        let _unsupported = desk
            .submit(desk_cmd(
                "What is Bitcoin trading at?",
                "restart-unsupported-0001",
                None,
                &[],
                Some(mandate_v2.room_revision),
            ))
            .await
            .expect("unsupported submission");

        let snapshot = desk
            .room_snapshot("room_night_wire", "prn_owner_human")
            .await
            .expect("pre-restart snapshot");
        assert_snapshot_integrity(&snapshot);
        let records = desk
            .submission_records("room_night_wire", "prn_owner_human")
            .await
            .expect("pre-restart records");
        let events = harness.store.committed_events(&room, 0).await.unwrap();
        (snapshot, records, events.len())
    };

    // Simulate process restart by opening a brand-new SQLite pool against the same store file.
    let reopened_store = open_sqlite_store(&store_path).await;
    let reopened_desk = NightWireDeskRuntime::new(reopened_store.clone());
    let after_snapshot = reopened_desk
        .open_room("room_night_wire", "prn_owner_human")
        .await
        .expect("reopen room after restart");
    let after_records = reopened_desk
        .submission_records("room_night_wire", "prn_owner_human")
        .await
        .expect("post-restart records");
    let after_events = reopened_store.committed_events(&room, 0).await.unwrap();

    assert_eq!(after_snapshot, before_snapshot);
    assert_eq!(after_records, before_records);
    assert_eq!(after_events.len(), before_event_count);

    // Also verify NightWireSubmissionService reopened from disk produces the identical snapshot.
    let reopened_service = NightWireSubmissionService::new(
        SyntheticSubmissionStore::from_isolated_paths_with_store(
            &store_path,
            &live_store_path,
            reopened_store,
        )
        .expect("rebind synthetic store"),
    );
    let via_service = reopened_service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("service snapshot after restart");
    assert_eq!(via_service, before_snapshot);

    // Verify all 3 briefing versions preserved with intact supersedes chain.
    let briefings: Vec<_> = after_snapshot
        .artifacts
        .iter()
        .filter_map(|a| match a {
            SnapshotArtifact::Briefing(b) => Some(b),
            _ => None,
        })
        .collect();
    assert_eq!(briefings.len(), 3);
    assert_eq!(briefings[0].version, 1);
    assert_eq!(briefings[0].status, "superseded");
    assert_eq!(briefings[0].supersedes, None);
    assert_eq!(briefings[1].version, 2);
    assert_eq!(briefings[1].status, "superseded");
    assert_eq!(
        briefings[1].supersedes.as_deref(),
        Some(briefings[0].artifact_id.as_str())
    );
    assert_eq!(briefings[2].version, 3);
    assert_eq!(briefings[2].status, "current");
    assert_eq!(
        briefings[2].supersedes.as_deref(),
        Some(briefings[1].artifact_id.as_str())
    );

    // Verify event sequences are strictly contiguous 1..=N and match snapshot watermark.
    for (idx, event) in after_events.iter().enumerate() {
        assert_eq!(event.room_sequence(), i64::try_from(idx + 1).unwrap());
    }
    assert_eq!(
        after_snapshot.watermark.event_seq,
        i64::try_from(after_events.len()).unwrap()
    );
}

#[tokio::test]
async fn concurrent_open_room_and_unguarded_desk_submissions_preserve_strict_monotonic_invariants()
{
    let harness = setup_harness("concurrency").await;
    let desk = harness.desk();

    // Concurrent room openers produce exactly one initial v1 briefing.
    let mut open_tasks = Vec::new();
    for actor in ["prn_owner_human", "prn_member_human", "prn_owner_human"] {
        let desk = desk.clone();
        open_tasks.push(tokio::spawn(async move {
            desk.open_room("room_night_wire", actor).await
        }));
    }
    for task in open_tasks {
        let snap = task
            .await
            .expect("open task completes")
            .expect("concurrent open succeeds");
        assert_snapshot_integrity(&snap);
    }
    let after_open = desk
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("snapshot after concurrent open");
    let initial_briefings = after_open
        .artifacts
        .iter()
        .filter(|a| matches!(a, SnapshotArtifact::Briefing(_)))
        .count();
    assert_eq!(
        initial_briefings, 1,
        "concurrent open_room must seed exactly one v1 briefing"
    );

    // Concurrent unguarded submissions commit with strictly monotonic briefing versions and orders.
    let scenarios = [
        ScenarioId::PortfolioDrift,
        ScenarioId::NvdaPrint,
        ScenarioId::AaplEarnings,
    ];
    let mut submit_tasks = Vec::new();
    for (idx, scenario) in scenarios.into_iter().enumerate() {
        let desk = desk.clone();
        submit_tasks.push(tokio::spawn(async move {
            desk.submit(desk_cmd(
                scenario.prompt(),
                &format!("concurrent-desk-{idx:04}"),
                Some(scenario.as_str()),
                &[],
                None,
            ))
            .await
        }));
    }

    let mut revisions = BTreeSet::new();
    for task in submit_tasks {
        let res = task
            .await
            .expect("submit task completes")
            .expect("concurrent desk submission succeeds");
        assert_eq!(res.status, SubmissionStatus::Filed);
        revisions.insert(res.revision);
    }
    assert_eq!(revisions.len(), 3);

    let final_snap = desk
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("final snapshot");
    assert_snapshot_integrity(&final_snap);
    let briefing_versions: Vec<u64> = final_snap
        .artifacts
        .iter()
        .filter_map(|a| match a {
            SnapshotArtifact::Briefing(b) => Some(b.version),
            _ => None,
        })
        .collect();
    assert_eq!(briefing_versions, vec![1, 2, 3, 4]);
    let current_briefings = final_snap
        .artifacts
        .iter()
        .filter(|a| matches!(a, SnapshotArtifact::Briefing(b) if b.status == "current"))
        .count();
    assert_eq!(current_briefings, 1);

    // Outsider fails closed with ActorNotRoomMember.
    let unauthorized = desk
        .room_snapshot("room_night_wire", "prn_outsider_human")
        .await
        .expect_err("outsider must fail closed");
    assert!(matches!(unauthorized, SubmissionError::ActorNotRoomMember));
}

#[tokio::test]
async fn durable_events_match_sse_entity_bindings_and_payload_contracts() {
    let harness = setup_harness("events-contract").await;
    let desk = harness.desk();
    let room = RoomId::parse("room_night_wire").expect("room id");

    let _ = desk
        .open_room("room_night_wire", "prn_owner_human")
        .await
        .expect("open room");

    let events = harness
        .store
        .committed_events(&room, 0)
        .await
        .expect("read durable events");
    assert!(!events.is_empty());

    for event in &events {
        let payload: Value =
            serde_json::from_str(event.payload_json()).expect("valid JSON event payload");
        match event.event_type() {
            "submission.filing" => {
                assert_eq!(
                    payload["submission_id"].as_str(),
                    Some(event.entity_id().as_str())
                );
                assert!(matches!(
                    payload["status"].as_str(),
                    Some("pending" | "active" | "complete" | "skipped")
                ));
            }
            "contribution.created" => {
                assert_eq!(
                    payload["contribution_id"].as_str(),
                    Some(event.entity_id().as_str())
                );
                assert!(matches!(
                    payload["contribution_kind"].as_str(),
                    Some("message" | "dispatch" | "synthesis")
                ));
            }
            "artifact.published" => {
                assert_eq!(
                    payload["artifact_id"].as_str(),
                    Some(event.entity_id().as_str())
                );
                assert_eq!(
                    payload["revision"].as_u64(),
                    Some(event.entity_revision().get())
                );
                assert!(matches!(
                    payload["artifact_kind"].as_str(),
                    Some("briefing" | "mandate" | "book" | "ledger" | "verdict" | "watchlist")
                ));
            }
            "mandate.updated" => {
                assert_eq!(
                    payload["artifact_id"].as_str(),
                    Some(event.entity_id().as_str())
                );
                assert_eq!(
                    payload["revision"].as_u64(),
                    Some(event.entity_revision().get())
                );
                assert_eq!(payload["rebrief_status"], "completed");
            }
            other => panic!("unexpected durable event type: {other}"),
        }
    }
}

#[derive(Debug)]
struct SteppingClock {
    timestamps: Vec<&'static str>,
    index: AtomicU64,
}

impl SteppingClock {
    fn new(timestamps: Vec<&'static str>) -> Self {
        Self {
            timestamps,
            index: AtomicU64::new(0),
        }
    }
}

impl MandateClock for SteppingClock {
    fn now_utc(&self) -> String {
        let idx = usize::try_from(self.index.fetch_add(1, Ordering::Relaxed)).unwrap_or(0);
        let clamped = idx.min(self.timestamps.len() - 1);
        self.timestamps[clamped].to_string()
    }
}

#[tokio::test]
async fn concurrent_scenario_switch_and_unguarded_mandate_update_never_commit_stale_scenario() {
    // Regression for F1: an unguarded mandate update racing against a scenario switch
    // (AAPL -> NVDA) must commit a re-brief matching the exact scenario active at commit.
    for iteration in 0..8 {
        let harness = setup_harness(&format!("f1-race-{iteration}")).await;
        let desk = harness.desk();
        let _ = desk
            .open_room("room_night_wire", "prn_owner_human")
            .await
            .expect("open room with AAPL");

        let desk_a = desk.clone();
        let desk_b = desk.clone();
        let nvda_task = tokio::spawn(async move {
            desk_a
                .submit(desk_cmd(
                    ScenarioId::NvdaPrint.prompt(),
                    &format!("f1-nvda-{iteration:04}"),
                    Some("str_nvda_print"),
                    &[],
                    None,
                ))
                .await
        });
        let mandate_task = tokio::spawn(async move {
            desk_b
                .update_mandate(MandateUpdateCommand {
                    room_id: "room_night_wire".to_string(),
                    actor_principal_id: "prn_owner_human".to_string(),
                    risk_band: Some("conservative".to_string()),
                    horizon: None,
                    coverage: None,
                    expected_revision: None,
                    idempotency_key: Some(format!("f1-mandate-{iteration:04}")),
                })
                .await
        });

        let nvda_res = nvda_task
            .await
            .expect("nvda join")
            .expect("nvda submission succeeds");
        let mandate_res = mandate_task
            .await
            .expect("mandate join")
            .expect("mandate update succeeds");

        let snap = desk
            .room_snapshot("room_night_wire", "prn_owner_human")
            .await
            .expect("snapshot");
        assert_snapshot_integrity(&snap);

        let current_verdict = snap
            .artifacts
            .iter()
            .find_map(|a| match a {
                SnapshotArtifact::Verdict(v) if v.status == "current" => Some(v),
                _ => None,
            })
            .expect("current verdict");

        // Whichever order serialized inside SQLite, the final current verdict MUST be
        // Conservative NVDA (`HOLD · NO ADD`):
        // - If mandate committed first (rev < nvda_res.revision), NVDA ran under Conservative.
        // - If NVDA committed first (nvda_res.revision < mandate_res.room_revision), the
        //   mandate CAS retry MUST have re-read NVDA as the active scenario.
        assert_eq!(
            current_verdict.stance_label.as_deref(),
            Some("HOLD · NO ADD"),
            "iteration={iteration} nvda_rev={} mandate_rev={}",
            nvda_res.revision,
            mandate_res.room_revision
        );
    }
}

#[tokio::test]
async fn legacy_submission_history_is_preserved_after_desk_submission_in_same_room() {
    // Regression for F2: filing via legacy service.submit and then submitting via
    // submit_desk (unsupported or filed) must preserve all legacy contributions,
    // briefings, verdicts, evidence, and participants.
    let harness = setup_harness("f2-legacy-merge").await;
    let service = harness.submission_service();

    let legacy = service
        .submit(SubmissionCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_owner_human".to_string(),
            prompt: NIGHT_WIRE_STARTER_PROMPT.to_string(),
            idempotency_key: "f2-legacy-0001".to_string(),
            expected_revision: Some(0),
        })
        .await
        .expect("legacy submission succeeds");
    let legacy_snap = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("legacy snapshot");
    assert_eq!(legacy_snap.contributions.len(), 1);
    assert_eq!(legacy_snap.artifacts.len(), 2);
    assert_eq!(legacy_snap.evidence.len(), 1);

    let unsupported = service
        .submit_desk(desk_cmd(
            "What is Bitcoin doing today?",
            "f2-desk-unsupported-0001",
            None,
            &[],
            Some(legacy.revision),
        ))
        .await
        .expect("unsupported desk submission succeeds");
    assert_eq!(unsupported.status, SubmissionStatus::Unsupported);

    let merged = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("enriched snapshot preserves legacy history");
    assert_eq!(merged.filing.as_ref(), Some(&unsupported.filing));
    assert_eq!(
        merged.contributions.len(),
        1,
        "legacy contribution must remain visible"
    );
    assert_eq!(
        merged.contributions[0]["contribution_id"],
        legacy.dispatches[0].contribution_id
    );
    assert_eq!(
        merged.evidence.len(),
        1,
        "legacy evidence must remain visible"
    );
    assert!(merged.artifacts.iter().any(|a| matches!(
        a,
        SnapshotArtifact::Briefing(b) if legacy.artifact_ids.contains(&b.artifact_id)
    )));
    assert!(merged.artifacts.iter().any(|a| matches!(
        a,
        SnapshotArtifact::Verdict(v) if legacy.artifact_ids.contains(&v.artifact_id)
    )));
    assert!(merged.starters.is_some());

    let legacy_briefing_id = merged
        .artifacts
        .iter()
        .find_map(|a| match a {
            SnapshotArtifact::Briefing(b) if b.status == "current" => Some(b.artifact_id.clone()),
            _ => None,
        })
        .expect("single current legacy briefing");
    // Before any desk briefing has been filed, preset bots keep honest idle "ready" activities
    // rather than fabricating AAPL/Balanced VIGIL dissent.
    let vigil_before = merged
        .participants
        .iter()
        .find(|p| p["principal_id"] == "prn_vigil_bot")
        .expect("VIGIL preset participant");
    assert_eq!(vigil_before["activity_status"], "ready");

    // Now file a full 5-agent desk scenario: contribution orders stay strictly ascending,
    // legacy briefing & verdict become superseded, and v2 briefing links via supersedes.
    let filed = service
        .submit_desk(desk_cmd(
            ScenarioId::AaplEarnings.prompt(),
            "f2-desk-filed-0001",
            Some("str_aapl_earnings"),
            &[],
            Some(unsupported.revision),
        ))
        .await
        .expect("desk filed submission after legacy succeeds");
    assert_eq!(filed.status, SubmissionStatus::Filed);

    let after_filed = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("merged snapshot after filed desk");
    assert_eq!(after_filed.contributions.len(), 8);
    assert!(
        after_filed
            .contributions
            .windows(2)
            .all(|w| { w[0]["order"].as_u64().unwrap() < w[1]["order"].as_u64().unwrap() })
    );
    let briefings: Vec<_> = after_filed
        .artifacts
        .iter()
        .filter_map(|a| match a {
            SnapshotArtifact::Briefing(b) => Some(b),
            _ => None,
        })
        .collect();
    assert_eq!(briefings.len(), 2);
    assert_eq!(
        briefings.iter().filter(|b| b.status == "current").count(),
        1,
        "must have exactly one current briefing after legacy -> desk transition"
    );
    let superseded_brief = briefings
        .iter()
        .find(|b| b.artifact_id == legacy_briefing_id)
        .expect("legacy briefing preserved");
    assert_eq!(superseded_brief.status, "superseded");
    assert_eq!(superseded_brief.revision, 2);
    let current_brief = briefings
        .iter()
        .find(|b| b.status == "current")
        .expect("new desk briefing current");
    assert_eq!(current_brief.version, 2);
    assert_eq!(
        current_brief.supersedes.as_deref(),
        Some(legacy_briefing_id.as_str())
    );

    let verdicts: Vec<_> = after_filed
        .artifacts
        .iter()
        .filter_map(|a| match a {
            SnapshotArtifact::Verdict(v) => Some(v),
            _ => None,
        })
        .collect();
    assert_eq!(verdicts.len(), 2);
    assert_eq!(
        verdicts.iter().filter(|v| v.status == "current").count(),
        1,
        "must have exactly one current verdict after legacy -> desk transition"
    );
    assert_eq!(
        verdicts.iter().filter(|v| v.status == "superseded").count(),
        1
    );
}

#[tokio::test]
async fn open_room_on_pure_legacy_room_seeds_desk_supersedes_legacy_and_matches_room_snapshot() {
    // Regression for R3 F1: calling open_room directly on a pure legacy room (without any
    // prior desk submission) must seed the 5-agent desk, supersede the legacy briefing &
    // verdict cleanly with intact supersedes linkage, persist Mandate/Book/Ledger artifacts,
    // and match NightWireSubmissionService::room_snapshot verbatim.
    let harness = setup_harness("f1-r3-open-pure-legacy").await;
    let service = harness.submission_service();

    let legacy = service
        .submit(SubmissionCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_owner_human".to_string(),
            prompt: NIGHT_WIRE_STARTER_PROMPT.to_string(),
            idempotency_key: "f1-r3-legacy-0001".to_string(),
            expected_revision: Some(0),
        })
        .await
        .expect("legacy submission succeeds");
    let legacy_snap = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("pure legacy snapshot");
    let legacy_briefing_id = legacy_snap
        .artifacts
        .iter()
        .find_map(|a| match a {
            SnapshotArtifact::Briefing(b) => Some(b.artifact_id.clone()),
            _ => None,
        })
        .expect("legacy briefing id");

    let opened = service
        .open_night_wire_desk("room_night_wire", "prn_owner_human")
        .await
        .expect("open_room on pure legacy room seeds desk cleanly");
    assert!(opened.revision > legacy.revision);

    let via_snapshot = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("room_snapshot after open_room");
    assert_eq!(
        opened, via_snapshot,
        "open_room and service.room_snapshot must agree verbatim"
    );

    // Backing Mandate, Book, and Ledger artifacts must exist alongside v2 Briefing & Verdict.
    assert!(
        opened
            .artifacts
            .iter()
            .any(|a| matches!(a, SnapshotArtifact::Mandate(m) if m.status == "current"))
    );
    assert!(
        opened
            .artifacts
            .iter()
            .any(|a| matches!(a, SnapshotArtifact::Book(b) if b.status == "current"))
    );
    assert!(
        opened
            .artifacts
            .iter()
            .any(|a| matches!(a, SnapshotArtifact::Ledger(l) if l.status == "current"))
    );

    let briefings: Vec<_> = opened
        .artifacts
        .iter()
        .filter_map(|a| match a {
            SnapshotArtifact::Briefing(b) => Some(b),
            _ => None,
        })
        .collect();
    assert_eq!(briefings.len(), 2);
    assert_eq!(
        briefings.iter().filter(|b| b.status == "current").count(),
        1
    );
    let current_brief = briefings
        .iter()
        .find(|b| b.status == "current")
        .expect("current v2 briefing");
    assert_eq!(current_brief.version, 2);
    assert_eq!(
        current_brief.supersedes.as_deref(),
        Some(legacy_briefing_id.as_str())
    );
    let legacy_brief = briefings
        .iter()
        .find(|b| b.artifact_id == legacy_briefing_id)
        .expect("preserved legacy briefing");
    assert_eq!(legacy_brief.status, "superseded");
    assert_eq!(legacy_brief.revision, 2);

    let verdicts: Vec<_> = opened
        .artifacts
        .iter()
        .filter_map(|a| match a {
            SnapshotArtifact::Verdict(v) => Some(v),
            _ => None,
        })
        .collect();
    assert_eq!(verdicts.len(), 2);
    assert_eq!(verdicts.iter().filter(|v| v.status == "current").count(), 1);
    assert_eq!(
        verdicts.iter().filter(|v| v.status == "superseded").count(),
        1
    );

    // Second open_room is an exact idempotent no-op.
    let opened_again = service
        .open_night_wire_desk("room_night_wire", "prn_owner_human")
        .await
        .expect("second open_room is idempotent");
    assert_eq!(opened_again, opened);
}

#[tokio::test]
async fn mandate_update_on_legacy_room_supersedes_legacy_briefing_and_verdict() {
    // Regression for R2 F1: updating the mandate directly in a room that only had a
    // legacy submission must supersede the legacy briefing & verdict and link supersedes.
    let harness = setup_harness("f1-r2-legacy-mandate").await;
    let service = harness.submission_service();

    let legacy = service
        .submit(SubmissionCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_owner_human".to_string(),
            prompt: NIGHT_WIRE_STARTER_PROMPT.to_string(),
            idempotency_key: "f1-r2-legacy-0001".to_string(),
            expected_revision: Some(0),
        })
        .await
        .expect("legacy submission succeeds");
    let legacy_snap = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("legacy snapshot");
    let legacy_briefing_id = legacy_snap
        .artifacts
        .iter()
        .find_map(|a| match a {
            SnapshotArtifact::Briefing(b) => Some(b.artifact_id.clone()),
            _ => None,
        })
        .expect("legacy briefing");

    let updated = service
        .update_mandate(MandateUpdateCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_owner_human".to_string(),
            risk_band: Some("conservative".to_string()),
            horizon: None,
            coverage: None,
            expected_revision: Some(legacy.revision),
            idempotency_key: Some("f1-r2-mandate-0001".to_string()),
        })
        .await
        .expect("mandate update on legacy room succeeds");
    assert!(updated.changed);

    let snap = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("snapshot after mandate update");
    let briefings: Vec<_> = snap
        .artifacts
        .iter()
        .filter_map(|a| match a {
            SnapshotArtifact::Briefing(b) => Some(b),
            _ => None,
        })
        .collect();
    assert_eq!(briefings.len(), 2);
    assert_eq!(
        briefings.iter().filter(|b| b.status == "current").count(),
        1
    );
    let current_brief = briefings
        .iter()
        .find(|b| b.status == "current")
        .expect("current briefing");
    assert_eq!(current_brief.version, 2);
    assert_eq!(
        current_brief.supersedes.as_deref(),
        Some(legacy_briefing_id.as_str())
    );
    let verdicts: Vec<_> = snap
        .artifacts
        .iter()
        .filter_map(|a| match a {
            SnapshotArtifact::Verdict(v) => Some(v),
            _ => None,
        })
        .collect();
    assert_eq!(verdicts.len(), 2);
    assert_eq!(verdicts.iter().filter(|v| v.status == "current").count(), 1);
    assert_eq!(
        verdicts.iter().filter(|v| v.status == "superseded").count(),
        1
    );
}

#[tokio::test]
async fn concurrent_identical_guarded_retries_replay_instead_of_returning_stale_revision() {
    // Regression for F3: concurrent identical requests with expected_revision Some(R)
    // and the same idempotency_key must all return the identical committed result.
    let harness = setup_harness("f3-guarded-replay").await;
    let desk = harness.desk();

    let mut submit_tasks = Vec::new();
    for _ in 0..8 {
        let desk = desk.clone();
        submit_tasks.push(tokio::spawn(async move {
            desk.submit(desk_cmd(
                ScenarioId::AaplEarnings.prompt(),
                "f3-guarded-submit-key",
                Some("str_aapl_earnings"),
                &[],
                Some(0),
            ))
            .await
        }));
    }
    let mut first_submit = None;
    for task in submit_tasks {
        let res = task
            .await
            .expect("submit join")
            .expect("guarded identical retry must replay, not return StaleRevision");
        if let Some(ref expected) = first_submit {
            assert_eq!(&res, expected);
        } else {
            first_submit = Some(res);
        }
    }
    let rev_after_submit = first_submit.expect("at least one result").revision;

    let mut mandate_tasks = Vec::new();
    for _ in 0..8 {
        let desk = desk.clone();
        mandate_tasks.push(tokio::spawn(async move {
            desk.update_mandate(MandateUpdateCommand {
                room_id: "room_night_wire".to_string(),
                actor_principal_id: "prn_owner_human".to_string(),
                risk_band: Some("conservative".to_string()),
                horizon: None,
                coverage: None,
                expected_revision: Some(rev_after_submit),
                idempotency_key: Some("f3-guarded-mandate-key".to_string()),
            })
            .await
        }));
    }
    let mut first_mandate = None;
    for task in mandate_tasks {
        let res = task
            .await
            .expect("mandate join")
            .expect("guarded identical mandate retry must replay, not return StaleRevision");
        if let Some(ref expected) = first_mandate {
            assert_eq!(&res, expected);
        } else {
            first_mandate = Some(res);
        }
    }
}

#[tokio::test]
async fn corrupt_desk_resource_fails_closed_on_update_mandate_without_aapl_fallback() {
    // Regression for F4: a corrupt desk resource in SQLite must return CorruptState
    // instead of silently substituting AAPL on mandate update.
    let harness = setup_harness("f4-fail-closed").await;
    let desk = harness.desk();
    let _ = desk
        .open_room("room_night_wire", "prn_owner_human")
        .await
        .expect("open room");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&harness.store_path))
        .await
        .expect("connect direct sqlite");
    sqlx::query(
        "UPDATE resource_states SET state_json = '{\"kind\":\"night_wire_desk_submission\",\"corrupt\":true}' \
         WHERE resource_id LIKE 'sub_nw_%'",
    )
    .execute(&pool)
    .await
    .expect("inject corrupt desk state");
    pool.close().await;

    let err = desk
        .update_mandate(MandateUpdateCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_owner_human".to_string(),
            risk_band: Some("conservative".to_string()),
            horizon: None,
            coverage: None,
            expected_revision: None,
            idempotency_key: Some("f4-fail-closed-0001".to_string()),
        })
        .await
        .expect_err("corrupt desk state must fail closed");
    assert!(matches!(err, MandateError::CorruptState(_)));
}

#[tokio::test]
async fn snapshot_timestamps_advance_after_mandate_update_with_advancing_clock() {
    // Regression for F5: after a submission at T1 and a mandate update at T2 > T1,
    // both snapshot.generated_at and snapshot.watermark.captured_at must reflect T2.
    let harness = setup_harness("f5-timestamps").await;
    let clock = Arc::new(SteppingClock::new(vec![
        "2026-12-22T22:45:00Z",
        "2026-12-22T22:51:30Z",
    ]));
    let desk = NightWireDeskRuntime::new(harness.store.clone()).with_clock(clock);

    let sub = desk
        .submit(desk_cmd(
            ScenarioId::AaplEarnings.prompt(),
            "f5-submit-t1",
            Some("str_aapl_earnings"),
            &[],
            Some(0),
        ))
        .await
        .expect("T1 submission");
    assert_eq!(sub.generated_at, "2026-12-22T22:45:00Z");

    let upd = desk
        .update_mandate(MandateUpdateCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_owner_human".to_string(),
            risk_band: Some("conservative".to_string()),
            horizon: None,
            coverage: None,
            expected_revision: Some(sub.revision),
            idempotency_key: Some("f5-mandate-t2".to_string()),
        })
        .await
        .expect("T2 mandate update");
    assert_eq!(upd.mandate.created_at, "2026-12-22T22:51:30Z");

    let snap = desk
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("snapshot after T2");
    assert_snapshot_integrity(&snap);
    assert_eq!(snap.generated_at, "2026-12-22T22:51:30Z");
    assert_eq!(snap.watermark.captured_at, "2026-12-22T22:51:30Z");
}

#[tokio::test]
async fn preexisting_bot_room_member_retains_membership_metadata_and_gains_night_wire_fields() {
    // Regression for F6: when prn_vigil_bot is already in room_members, the enriched
    // snapshot must merge Night Wire callsign/mark/activity fields without duplicating it.
    let harness = setup_harness("f6-existing-bot").await;
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&harness.store_path))
        .await
        .expect("connect direct sqlite");
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_vigil_bot', 'bot', 'Stored Vigil', '2026-12-20T10:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed vigil principal");
    sqlx::query(
        "INSERT INTO room_members (room_id, principal_id, role) \
         VALUES ('room_night_wire', 'prn_vigil_bot', 'member')",
    )
    .execute(&pool)
    .await
    .expect("seed vigil membership");
    pool.close().await;

    let desk = harness.desk();
    let snap = desk
        .open_room("room_night_wire", "prn_owner_human")
        .await
        .expect("open room with pre-existing vigil member");
    assert_snapshot_integrity(&snap);

    let vigils: Vec<_> = snap
        .participants
        .iter()
        .filter(|p| p["principal_id"] == "prn_vigil_bot")
        .collect();
    assert_eq!(vigils.len(), 1, "prn_vigil_bot must not be duplicated");
    assert_eq!(vigils[0]["joined_at"], "2026-12-20T10:00:00Z");
    assert_eq!(vigils[0]["callsign"], "VIGIL");
    assert_eq!(vigils[0]["mark"], "V");
    assert_eq!(vigils[0]["handle"], "@risk");
    assert_eq!(vigils[0]["specialty"], "risk officer");
    assert_eq!(vigils[0]["activity_status"], "dissent");
}

#[tokio::test]
async fn desk_persisted_resources_round_trip_cleanly_through_mandate_coordinator() {
    // Regression for F8/F9: verify strict schema interoperability between NightWireDeskRuntime
    // and NightWireMandateCoordinator::room_state across submissions and mandate updates.
    let harness = setup_harness("f8-interop").await;
    let clock = Arc::new(FixedMandateClock::new("2026-12-22T22:45:00Z").expect("clock"));
    let desk = NightWireDeskRuntime::new(harness.store.clone()).with_clock(clock);

    let opened = desk
        .open_room("room_night_wire", "prn_owner_human")
        .await
        .expect("open room");
    let _ = desk
        .update_mandate(MandateUpdateCommand {
            room_id: "room_night_wire".to_string(),
            actor_principal_id: "prn_owner_human".to_string(),
            risk_band: Some("active".to_string()),
            horizon: Some("20y".to_string()),
            coverage: Some("global".to_string()),
            expected_revision: Some(opened.revision),
            idempotency_key: Some("f8-interop-mandate-0001".to_string()),
        })
        .await
        .expect("update mandate");

    let coordinator = NightWireMandateCoordinator::new(harness.store.clone());
    let state = coordinator
        .room_state("room_night_wire", "prn_owner_human")
        .await
        .expect("NightWireMandateCoordinator must decode all desk-persisted resources");
    assert_eq!(state.mandates.len(), 2);
    assert_eq!(state.briefings.len(), 2);
    assert_eq!(state.books.len(), 2);
    assert_eq!(state.verdicts.len(), 2);
    assert_eq!(state.ledgers.len(), 2);
    assert_eq!(state.current_mandate().unwrap().mandate.risk_band, "active");
}
