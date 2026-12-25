use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::room::RoomId;
use terminalq_runtime::submission::{
    NIGHT_WIRE_STARTER_PROMPT, NightWireSubmissionService, ProgressSchedule, SubmissionCommand,
    SubmissionError, SyntheticSubmissionStore,
};
use terminalq_store::tx::AtomicMutationStore;

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");
const EVENT_DISPATCH_MIGRATION: &str =
    include_str!("../../terminalq-store/migrations/0003_event_dispatch_cursors.sql");
const CONTRACT_EXAMPLE: &str = include_str!("../../../contracts/examples/submission.json");
static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestStore {
    store: AtomicMutationStore,
    store_path: PathBuf,
    live_store_path: PathBuf,
    root: PathBuf,
}

impl TestStore {
    fn service(&self) -> NightWireSubmissionService {
        let capability =
            SyntheticSubmissionStore::from_isolated_paths(&self.store_path, &self.live_store_path)
                .expect("bind configured synthetic store");
        NightWireSubmissionService::new(capability)
    }
}

fn test_root(label: &str, mode: &str) -> (PathBuf, PathBuf) {
    let nonce = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-night-wire-{label}-{}-{nonce}",
        std::process::id()
    ));
    let store_path = root.join(mode).join("store.sqlite3");
    std::fs::create_dir_all(store_path.parent().expect("mode directory"))
        .expect("create scratch directory");
    (root, store_path)
}

async fn initialized_store(label: &str, initial_revision: u64) -> TestStore {
    let (root, store_path) = test_root(label, "synthetic");
    let live_store_path = root.join("live").join("store.sqlite3");
    std::fs::create_dir_all(live_store_path.parent().expect("live mode directory"))
        .expect("create live mode directory");
    let store = initialize_path(&store_path, initial_revision).await;
    TestStore {
        store,
        store_path,
        live_store_path,
        root,
    }
}

async fn initialize_path(path: &Path, initial_revision: u64) -> AtomicMutationStore {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .expect("open isolated Night Wire database");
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
            .expect("apply schema");
    }
    let has_dispatch_cursor: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'event_dispatch_cursors')",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect dispatch cursor schema");
    if !has_dispatch_cursor {
        sqlx::raw_sql(EVENT_DISPATCH_MIGRATION)
            .execute(&pool)
            .await
            .expect("apply event dispatch schema");
    }
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed owner");
    sqlx::query(
        "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
         VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed room");
    terminalq_store::migrations::migrate(&pool)
        .await
        .expect("migrate test store");
    if initial_revision > 0 {
        sqlx::query(
            "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence) \
             VALUES ('room_night_wire', ?, 0) \
             ON CONFLICT(room_id) DO UPDATE SET revision = excluded.revision, last_event_sequence = 0",
        )
        .bind(i64::try_from(initial_revision).expect("test revision"))
        .execute(&pool)
        .await
        .expect("seed room revision");
    }
    let store = AtomicMutationStore::new(pool);
    store.initialize().await.expect("initialize store");
    store
}

fn command(prompt: &str, key: &str, expected_revision: Option<u64>) -> SubmissionCommand {
    SubmissionCommand {
        room_id: "room_night_wire".to_string(),
        actor_principal_id: "prn_owner_human".to_string(),
        prompt: prompt.to_string(),
        idempotency_key: key.to_string(),
        expected_revision,
    }
}

#[tokio::test]
async fn supported_submission_matches_the_frozen_result_shape_and_progress_stream() {
    let test_store = initialized_store("shape", 0).await;
    let result = test_store
        .service()
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:0001",
            Some(0),
        ))
        .await
        .expect("supported scripted submission succeeds");

    let actual = serde_json::to_value(&result).expect("serialize submission result");
    let expected: Value = serde_json::from_str(CONTRACT_EXAMPLE).expect("parse contract example");
    let actual_keys = actual
        .as_object()
        .expect("result object")
        .keys()
        .collect::<Vec<_>>();
    let expected_keys = expected
        .as_object()
        .expect("example object")
        .keys()
        .collect::<Vec<_>>();
    assert_eq!(
        actual_keys, expected_keys,
        "top-level schema must stay exact"
    );
    assert!(
        actual["submission_id"]
            .as_str()
            .is_some_and(|value| value.starts_with("sub_"))
    );
    assert_eq!(actual["room_id"], "room_night_wire");
    assert_eq!(actual["status"], "filed");
    assert_eq!(actual["revision"], 5);
    assert!(actual["scope_explanation"].is_null());
    assert!(actual["lede"].as_str().is_some_and(|lede| !lede.is_empty()));
    assert_eq!(actual["dispatches"].as_array().map(Vec::len), Some(1));
    assert_eq!(actual["artifact_ids"].as_array().map(Vec::len), Some(2));

    let room = RoomId::parse("room_night_wire").expect("room id");
    let events = test_store
        .store
        .committed_events(&room, 0)
        .await
        .expect("durable events");
    assert_eq!(events.len(), 12);
    let transitions = events
        .iter()
        .take(9)
        .map(|event| {
            let payload: Value = serde_json::from_str(event.payload_json()).expect("event payload");
            (
                payload["step_id"].as_str().expect("step id").to_string(),
                payload["status"].as_str().expect("status").to_string(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        transitions
            .iter()
            .map(|(_, status)| status.as_str())
            .collect::<Vec<_>>(),
        [
            "pending", "active", "complete", "pending", "active", "complete", "pending", "active",
            "complete",
        ]
    );
    assert_eq!(transitions[0].0, transitions[1].0);
    assert_eq!(transitions[1].0, transitions[2].0);
    assert_eq!(transitions[3].0, transitions[4].0);
    assert_eq!(transitions[4].0, transitions[5].0);
    assert_eq!(transitions[6].0, transitions[7].0);
    assert_eq!(transitions[7].0, transitions[8].0);
    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn progress_subscriber_and_snapshot_observe_active_filing_before_final_completion() {
    let test_store = initialized_store("observable-progress", 0).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    let capability = SyntheticSubmissionStore::from_isolated_paths(
        &test_store.store_path,
        &test_store.live_store_path,
    )
    .expect("bind configured synthetic store");
    let service = NightWireSubmissionService::with_progress_schedule(
        capability,
        ProgressSchedule::Gate(Arc::clone(&gate)),
    );
    let submission_service = service.clone();
    let room = RoomId::parse("room_night_wire").expect("room id");
    let submission = tokio::spawn(async move {
        submission_service
            .submit(command(
                NIGHT_WIRE_STARTER_PROMPT,
                "night-wire:observable",
                Some(0),
            ))
            .await
    });

    let mut active_snapshot = None;
    for _ in 0..1000 {
        let events = test_store
            .store
            .committed_events(&room, 0)
            .await
            .expect("poll committed progress");
        let has_active = events.iter().any(|event| {
            let payload: Value = serde_json::from_str(event.payload_json()).expect("event payload");
            payload["status"] == "active"
        });
        if has_active {
            active_snapshot = Some(
                service
                    .room_snapshot("room_night_wire", "prn_owner_human")
                    .await
                    .expect("active authoritative snapshot"),
            );
            break;
        }
        if submission.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    let active_snapshot = active_snapshot.expect("active progress was externally observable");
    assert!(
        !submission.is_finished(),
        "deterministic progress gate must hold finalization until observation completes"
    );
    gate.notify_one();
    let result = submission
        .await
        .expect("submission task")
        .expect("submission succeeds");
    let active_filing = active_snapshot
        .filing
        .expect("active progress is represented in the snapshot");
    assert_eq!(active_filing.submission_id, result.submission_id);
    assert_eq!(active_filing.room_id, "room_night_wire");
    assert!(active_filing.completed_at.is_none());
    assert!(
        active_filing
            .steps
            .iter()
            .any(|step| step.status == "active")
    );
    assert!(active_snapshot.watermark.event_seq > 0);
    assert_eq!(result.revision, 5);
    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn startup_reconciliation_finalizes_orphaned_staged_progress() {
    let test_store = initialized_store("reconcile-orphan", 0).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    let capability = SyntheticSubmissionStore::from_isolated_paths(
        &test_store.store_path,
        &test_store.live_store_path,
    )
    .expect("bind configured synthetic store");
    let service = NightWireSubmissionService::with_progress_schedule(
        capability,
        ProgressSchedule::Gate(Arc::clone(&gate)),
    );
    let submission_service = service.clone();
    let room = RoomId::parse("room_night_wire").expect("room id");
    let submission = tokio::spawn(async move {
        submission_service
            .submit(command(
                NIGHT_WIRE_STARTER_PROMPT,
                "night-wire:orphan",
                Some(0),
            ))
            .await
    });

    let mut staged_active = false;
    for _ in 0..1000 {
        let events = test_store
            .store
            .committed_events(&room, 0)
            .await
            .expect("poll committed progress");
        if events.iter().any(|event| {
            let payload: Value = serde_json::from_str(event.payload_json()).expect("event payload");
            payload["status"] == "active"
        }) {
            staged_active = true;
            break;
        }
        if submission.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        staged_active,
        "staged progress must be durable before reconciliation"
    );
    assert!(!submission.is_finished());
    submission.abort();
    let _ = submission.await;

    let recovery = test_store.service();
    let reconciled = recovery
        .reconcile_orphaned_progress()
        .await
        .expect("startup reconciliation finalizes orphaned progress");
    assert_eq!(reconciled, 1);
    let snapshot = recovery
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("authoritative snapshot after reconciliation");
    assert_eq!(snapshot.revision, 5);
    let filing = snapshot.filing.expect("reconciled filing state");
    assert!(
        filing.completed_at.is_some(),
        "reconciled filing must be complete"
    );
    let events = test_store
        .store
        .committed_events(&room, 0)
        .await
        .expect("finalized durable events");
    assert_eq!(events.len(), 12);
    assert_eq!(
        recovery
            .reconcile_orphaned_progress()
            .await
            .expect("reconciliation is idempotent"),
        0
    );
    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn committed_revision_uses_the_final_receipt_and_replay_keeps_the_original_revision() {
    let test_store = initialized_store("revision", 3).await;
    let service = test_store.service();
    let first = service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:revision-first",
            Some(3),
        ))
        .await
        .expect("first filing");
    assert_eq!(first.revision, 8);

    let second = service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:revision-second",
            Some(8),
        ))
        .await
        .expect("fresh-key filing after an existing filing");
    assert_eq!(second.revision, 13);
    assert_ne!(second.submission_id, first.submission_id);
    assert_ne!(second.artifact_ids, first.artifact_ids);

    let replay = service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:revision-first",
            Some(3),
        ))
        .await
        .expect("first request replays after a later commit");
    assert_eq!(replay, first);
    let room = RoomId::parse("room_night_wire").expect("room id");
    assert_eq!(
        test_store
            .store
            .room_revision(&room)
            .await
            .expect("revision")
            .get(),
        13
    );
    assert_eq!(
        test_store
            .store
            .committed_events(&room, 0)
            .await
            .expect("events")
            .len(),
        24
    );
    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn omitted_revision_allows_concurrent_fresh_keys_while_explicit_stale_revision_is_guarded() {
    const SUBMISSION_COUNT: usize = 32;
    let test_store = initialized_store("unguarded-concurrency", 0).await;
    let service = test_store.service();
    let mut tasks = Vec::with_capacity(SUBMISSION_COUNT);
    for index in 0..SUBMISSION_COUNT {
        let service = service.clone();
        tasks.push(tokio::spawn(async move {
            service
                .submit(command(
                    NIGHT_WIRE_STARTER_PROMPT,
                    &format!("night-wire:concurrent-{index:02}"),
                    None,
                ))
                .await
        }));
    }

    let mut revisions = BTreeSet::new();
    let mut submission_ids = BTreeSet::new();
    for task in tasks {
        let result = task
            .await
            .expect("submission task completes")
            .expect("omitted revision stays unguarded");
        revisions.insert(result.revision);
        submission_ids.insert(result.submission_id);
    }
    assert_eq!(revisions.len(), SUBMISSION_COUNT);
    assert_eq!(submission_ids.len(), SUBMISSION_COUNT);
    assert!(revisions.iter().all(|revision| *revision > 0));
    assert!(
        revisions.iter().all(
            |revision| *revision <= u64::try_from(SUBMISSION_COUNT * 5).expect("test revision")
        )
    );

    let stale = service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:explicit-stale",
            Some(0),
        ))
        .await
        .expect_err("explicit stale revision remains a CAS guard");
    assert!(matches!(
        stale,
        SubmissionError::StaleRevision {
            expected: 0,
            actual
        } if actual ==        u64::try_from(SUBMISSION_COUNT * 5).expect("test revision")
    ));
    let room = RoomId::parse("room_night_wire").expect("room id");
    assert_eq!(
        test_store
            .store
            .room_revision(&room)
            .await
            .expect("room revision")
            .get(),
        u64::try_from(SUBMISSION_COUNT * 5).expect("test revision")
    );
    drop(service);
    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn restart_reconstructs_the_authoritative_lede_evidence_and_dissent() {
    let test_store = initialized_store("restart", 0).await;
    let first_service = test_store.service();
    let result = first_service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:0002",
            Some(0),
        ))
        .await
        .expect("initial submission");
    let before = first_service
        .snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("read persisted snapshot");
    drop(first_service);
    drop(test_store.store);

    let reopened = initialize_path(&test_store.store_path, 0).await;
    drop(reopened);
    let after = NightWireSubmissionService::new(
        SyntheticSubmissionStore::from_isolated_paths(
            &test_store.store_path,
            &test_store.live_store_path,
        )
        .expect("rebind synthetic store"),
    )
    .snapshot_for_submission("room_night_wire", "prn_owner_human", &result.submission_id)
    .await
    .expect("reconstruct after restart");

    assert_eq!(after, before);
    assert!(!after.result.lede.as_deref().unwrap_or_default().is_empty());
    assert_eq!(after.evidence.len(), 1);
    assert!(after.evidence[0].locator.starts_with("synthetic://"));
    assert_eq!(after.verdict.dissent.len(), 1);
    assert_eq!(
        after.verdict.dissent[0].evidence_ids,
        after
            .evidence
            .iter()
            .map(|item| item.evidence_id.clone())
            .collect::<Vec<_>>()
    );
    let dissent_json = serde_json::to_value(&after.verdict.dissent[0]).expect("serialize dissent");
    assert!(dissent_json.get("linked_contribution_ids").is_none());
    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn unsupported_outcome_is_persisted_replayed_and_conflicts_before_prompt_branching() {
    let test_store = initialized_store("unsupported", 0).await;
    let service = test_store.service();
    let unsupported_prompt = "Should I buy a live security at today's market price?";
    let first = service
        .submit(command(unsupported_prompt, "night-wire:scope", Some(0)))
        .await
        .expect("unsupported prompts are controlled outcomes");

    assert_eq!(
        first.status,
        terminalq_runtime::night_wire::SubmissionStatus::Unsupported
    );
    assert_eq!(first.revision, 1);
    assert!(first.dispatches.is_empty());
    assert!(first.artifact_ids.is_empty());
    assert!(first.lede.is_none());
    let explanation = first
        .scope_explanation
        .as_deref()
        .expect("unsupported outcome explains scope");
    assert!(explanation.contains("deterministic Night Wire demonstration"));
    assert!(explanation.contains("does not provide live market or trading analysis"));
    assert!(!explanation.contains("buy"));
    assert!(!explanation.contains("security"));

    let replay = service
        .submit(command(unsupported_prompt, "night-wire:scope", Some(0)))
        .await
        .expect("unsupported result replays");
    assert_eq!(replay, first);
    let conflict = service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:scope",
            Some(1),
        ))
        .await
        .expect_err("key reuse with a different prompt must conflict");
    assert!(matches!(conflict, SubmissionError::IdempotencyConflict));

    let room = RoomId::parse("room_night_wire").expect("room id");
    assert_eq!(
        test_store
            .store
            .room_revision(&room)
            .await
            .expect("revision")
            .get(),
        1
    );
    let events = test_store
        .store
        .committed_events(&room, 0)
        .await
        .expect("events");
    assert_eq!(events.len(), 1);
    let payload: Value = serde_json::from_str(events[0].payload_json()).expect("event payload");
    assert_eq!(payload["status"], "skipped");
    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn live_store_path_cannot_form_a_synthetic_capability_and_remains_unchanged() {
    let (root, live_path) = test_root("live-mode", "live");
    let store = initialize_path(&live_path, 0).await;
    let error = SyntheticSubmissionStore::from_isolated_paths(
        root.join("synthetic/store.sqlite3"),
        &live_path,
    )
    .expect_err("live store path must not form a synthetic capability");
    assert!(matches!(error, SubmissionError::SyntheticModeRequired));

    let room = RoomId::parse("room_night_wire").expect("room id");
    assert_eq!(
        store
            .room_revision(&room)
            .await
            .expect("room revision")
            .get(),
        0
    );
    assert!(
        store
            .committed_events(&room, 0)
            .await
            .expect("events")
            .is_empty()
    );
    drop(store);
    std::fs::remove_dir_all(root).expect("remove scratch directory");
}

#[cfg(unix)]
fn make_symlink(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(source, destination)
}

#[cfg(unix)]
fn make_hardlink(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::hard_link(source, destination)
}

#[cfg(unix)]
#[tokio::test]
async fn synthetic_capability_rejects_symlink_and_hardlink_aliases_of_the_live_store() {
    for (label, link_store) in [
        (
            "symlink-alias",
            make_symlink as fn(&Path, &Path) -> std::io::Result<()>,
        ),
        (
            "hardlink-alias",
            make_hardlink as fn(&Path, &Path) -> std::io::Result<()>,
        ),
    ] {
        let (root, live_path) = test_root(label, "live");
        let live_store = initialize_path(&live_path, 0).await;
        let synthetic_path = root.join("synthetic/store.sqlite3");
        std::fs::create_dir_all(synthetic_path.parent().expect("synthetic directory"))
            .expect("create synthetic directory");
        link_store(&live_path, &synthetic_path).expect("create store alias");

        let error = SyntheticSubmissionStore::from_isolated_paths(&synthetic_path, &live_path)
            .expect_err("an alias of the live store must not form a synthetic capability");
        assert!(matches!(error, SubmissionError::SyntheticModeRequired));
        let room = RoomId::parse("room_night_wire").expect("room id");
        assert_eq!(
            live_store
                .room_revision(&room)
                .await
                .expect("live revision")
                .get(),
            0
        );
        assert!(
            live_store
                .committed_events(&room, 0)
                .await
                .expect("live events")
                .is_empty()
        );
        drop(live_store);
        std::fs::remove_dir_all(root).expect("remove scratch directory");
    }
}

#[tokio::test]
async fn conflicting_supported_key_reuse_does_not_write() {
    let test_store = initialized_store("supported-conflict", 0).await;
    let service = test_store.service();
    service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:0004",
            Some(0),
        ))
        .await
        .expect("first submission");
    let error = service
        .submit(command(
            "  REVIEW THE SYNTHETIC BOOK AGAINST THE MANDATE AND HIGHLIGHT DISSENT.  ",
            "night-wire:0004",
            Some(0),
        ))
        .await
        .expect_err("same key with modified prompt text must conflict");
    assert!(matches!(error, SubmissionError::IdempotencyConflict));

    let room = RoomId::parse("room_night_wire").expect("room id");
    assert_eq!(
        test_store.store.room_revision(&room).await.unwrap().get(),
        5
    );
    assert_eq!(
        test_store
            .store
            .committed_events(&room, 0)
            .await
            .unwrap()
            .len(),
        12
    );
    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn fresh_and_unsupported_rooms_return_authoritative_non_filed_snapshots() {
    let test_store = initialized_store("empty-snapshots", 0).await;
    let service = test_store.service();

    let fresh = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("fresh existing room has an empty authoritative snapshot");
    assert_eq!(fresh.revision, 0);
    assert_eq!(fresh.watermark.event_seq, 0);
    assert_eq!(fresh.participants.len(), 1);
    assert_eq!(fresh.participants[0]["principal_id"], "prn_owner_human");
    assert!(fresh.contributions.is_empty());
    assert!(fresh.artifacts.is_empty());
    assert!(fresh.evidence.is_empty());
    assert_eq!(fresh.counts.participants, 1);
    assert_eq!(fresh.counts.human_participants, 1);
    assert_eq!(fresh.counts.bot_participants, 0);
    assert_eq!(fresh.counts.contributions, 0);
    assert_eq!(fresh.counts.dispatches, 0);
    assert!(fresh.filing.is_none());

    let unsupported = service
        .submit(command(
            "Give me live investment advice.",
            "night-wire:empty-unsupported",
            Some(0),
        ))
        .await
        .expect("unsupported result is persisted");
    let snapshot = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("unsupported-only room remains readable");
    assert_eq!(snapshot.revision, unsupported.revision);
    assert!(snapshot.contributions.is_empty());
    assert!(snapshot.artifacts.is_empty());
    assert!(snapshot.evidence.is_empty());
    assert_eq!(snapshot.counts.contributions, 0);
    assert_eq!(snapshot.counts.messages, 0);
    assert_eq!(snapshot.counts.dispatches, 0);
    assert_eq!(snapshot.counts.syntheses, 0);
    assert_eq!(snapshot.counts.evidence_items, 0);
    assert_eq!(snapshot.counts.dissent_items, 0);
    assert_eq!(snapshot.filing.as_ref(), Some(&unsupported.filing));

    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn filed_snapshot_reconstructs_participants_dispatch_and_latest_submission_status() {
    let test_store = initialized_store("complete-snapshot", 0).await;
    let service = test_store.service();
    let filed = service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:snapshot-filed",
            Some(0),
        ))
        .await
        .expect("filed submission");

    let snapshot = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("filed snapshot");
    assert_eq!(snapshot.revision, filed.revision);
    assert_eq!(snapshot.participants.len(), 3);
    assert_eq!(snapshot.counts.participants, 3);
    assert_eq!(snapshot.counts.human_participants, 1);
    assert_eq!(snapshot.counts.bot_participants, 2);
    let risk_bot = snapshot
        .participants
        .iter()
        .find(|participant| participant["principal_id"] == "prn_risk_bot")
        .expect("dissent contributor participates in the snapshot");
    assert_eq!(risk_bot["kind"], "bot");
    assert_eq!(risk_bot["display_name"], "Risk Desk");
    assert_eq!(risk_bot["handle"], "@risk");
    assert_eq!(risk_bot["role"], "bot");
    assert_eq!(snapshot.contributions.len(), 1);
    assert_eq!(snapshot.contributions[0]["kind"], "dispatch");
    assert_eq!(
        snapshot.contributions[0]["contribution_id"],
        filed.dispatches[0].contribution_id
    );
    assert_eq!(snapshot.counts.contributions, 1);
    assert_eq!(snapshot.counts.messages, 0);
    assert_eq!(snapshot.counts.dispatches, 1);
    assert_eq!(snapshot.counts.syntheses, 0);
    assert_eq!(snapshot.counts.evidence_items, 1);
    assert_eq!(snapshot.counts.dissent_items, 1);
    assert_eq!(snapshot.filing.as_ref(), Some(&filed.filing));

    let unsupported = service
        .submit(command(
            "Use a live quote instead.",
            "night-wire:snapshot-latest-unsupported",
            Some(filed.revision),
        ))
        .await
        .expect("later unsupported result");
    let after = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("snapshot after unsupported result");
    assert_eq!(after.revision, unsupported.revision);
    assert_eq!(after.filing.as_ref(), Some(&unsupported.filing));
    assert_eq!(after.contributions, snapshot.contributions);
    assert_eq!(after.artifacts, snapshot.artifacts);
    assert_eq!(after.evidence, snapshot.evidence);

    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn snapshot_aggregates_every_retained_filing_in_contract_order() {
    let test_store = initialized_store("aggregate-snapshots", 0).await;
    let service = test_store.service();
    let first = service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:aggregate-first",
            Some(0),
        ))
        .await
        .expect("first filed submission");
    let second = service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:aggregate-second",
            Some(first.revision),
        ))
        .await
        .expect("second filed submission");

    let snapshot = service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("aggregate authoritative snapshot");
    assert_eq!(snapshot.revision, second.revision);
    assert_eq!(snapshot.filing.as_ref(), Some(&second.filing));
    assert_eq!(snapshot.contributions.len(), 2);
    assert_eq!(snapshot.artifacts.len(), 4);
    assert_eq!(snapshot.evidence.len(), 2);
    assert_eq!(snapshot.counts.contributions, 2);
    assert_eq!(snapshot.counts.dispatches, 2);
    assert_eq!(snapshot.counts.evidence_items, 2);
    assert_eq!(snapshot.counts.dissent_items, 2);
    assert_eq!(
        snapshot
            .contributions
            .iter()
            .map(|contribution| contribution["contribution_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![
            first.dispatches[0].contribution_id.as_str(),
            second.dispatches[0].contribution_id.as_str(),
        ]
    );
    assert!(snapshot.contributions.windows(2).all(|window| {
        window[0]["order"].as_u64().unwrap() <= window[1]["order"].as_u64().unwrap()
    }));
    for artifact_id in first.artifact_ids.iter().chain(&second.artifact_ids) {
        assert!(snapshot.artifacts.iter().any(|artifact| {
            serde_json::to_value(artifact).expect("artifact JSON")["artifact_id"] == *artifact_id
        }));
    }

    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn revision_above_sqlite_range_is_a_well_formed_stale_guard() {
    let test_store = initialized_store("wide-revision", 0).await;
    let error = test_store
        .service()
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:wide-revision",
            Some(9_223_372_036_854_775_808),
        ))
        .await
        .expect_err("an unmatchable wide revision is stale, not invalid");
    assert!(matches!(
        error,
        SubmissionError::StaleRevision {
            expected: 9_223_372_036_854_775_808,
            actual: 0
        }
    ));
    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[tokio::test]
async fn wide_revision_key_reuse_conflict_matches_in_range_precedence() {
    let test_store = initialized_store("wide-revision-reuse", 0).await;
    let service = test_store.service();
    let first = service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:wide-reuse",
            Some(0),
        ))
        .await
        .expect("initial submission");
    assert_eq!(first.revision, 5);

    for expected in [1_u64, 9_223_372_036_854_775_808] {
        let error = service
            .submit(command(
                NIGHT_WIRE_STARTER_PROMPT,
                "night-wire:wide-reuse",
                Some(expected),
            ))
            .await
            .expect_err("reused idempotency key must conflict before revision checks");
        assert!(
            matches!(error, SubmissionError::IdempotencyConflict),
            "expected {expected} produced {error:?}"
        );
    }
    let room = RoomId::parse("room_night_wire").expect("room id");
    assert_eq!(
        test_store
            .store
            .room_revision(&room)
            .await
            .expect("room revision")
            .get(),
        5
    );
    assert_eq!(
        test_store
            .store
            .committed_events(&room, 0)
            .await
            .expect("committed events")
            .len(),
        12
    );
    std::fs::remove_dir_all(test_store.root).expect("remove scratch directory");
}

#[cfg(unix)]
fn make_private_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path).expect("create private directory");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .expect("make directory private");
}

#[cfg(not(unix))]
fn make_private_dir(path: &Path) {
    std::fs::create_dir_all(path).expect("create private directory");
}

#[tokio::test]
async fn setup_before_start_and_no_setup_produce_identical_night_wire_snapshots() {
    let (setup_root, setup_store) = test_root("setup-snapshot", "synthetic");
    make_private_dir(setup_store.parent().expect("synthetic root"));
    let setup_live_root = setup_root.join("live");
    make_private_dir(&setup_live_root);
    let setup_live_store = setup_live_root.join("store.sqlite3");
    terminalq_store::provision::provision_night_wire_store(&setup_store)
        .await
        .expect("setup provisions deterministic synthetic store");
    let setup_pool = terminalq_store::startup::open_local(&setup_store, true)
        .await
        .expect("startup opens provisioned store");
    setup_pool.close().await;
    let setup_service = NightWireSubmissionService::new(
        SyntheticSubmissionStore::from_isolated_paths(&setup_store, &setup_live_store)
            .expect("bind provisioned synthetic store"),
    );
    let setup_snapshot = setup_service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("setup-before-start snapshot");

    let (no_setup_root, no_setup_store) = test_root("no-setup-snapshot", "synthetic");
    let no_setup_live_root = no_setup_root.join("live");
    make_private_dir(&no_setup_live_root);
    let no_setup_live_store = no_setup_live_root.join("store.sqlite3");
    let no_setup_pool = terminalq_store::startup::open_local(&no_setup_store, true)
        .await
        .expect("startup initializes deterministic synthetic store");
    no_setup_pool.close().await;
    let no_setup_service = NightWireSubmissionService::new(
        SyntheticSubmissionStore::from_isolated_paths(&no_setup_store, &no_setup_live_store)
            .expect("bind direct-open synthetic store"),
    );
    let no_setup_snapshot = no_setup_service
        .room_snapshot("room_night_wire", "prn_owner_human")
        .await
        .expect("no-setup snapshot");

    assert_eq!(
        setup_snapshot, no_setup_snapshot,
        "setup-before-start and direct startup must produce identical snapshots"
    );
    assert_eq!(
        setup_snapshot.room.created_at,
        terminalq_store::startup::SEED_CREATED_AT
    );
    let owner = setup_snapshot
        .participants
        .iter()
        .find(|participant| participant["principal_id"] == "prn_owner_human")
        .expect("seeded owner participates");
    assert_eq!(owner["display_name"], "Demo Owner");
    assert_eq!(
        owner["joined_at"],
        terminalq_store::startup::SEED_CREATED_AT
    );
    std::fs::remove_dir_all(setup_root).expect("remove setup scratch directory");
    std::fs::remove_dir_all(no_setup_root).expect("remove no-setup scratch directory");
}
