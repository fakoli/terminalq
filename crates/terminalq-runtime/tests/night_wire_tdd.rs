use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::Path;
use terminalq_domain::room::RoomId;
use terminalq_runtime::submission::{
    NIGHT_WIRE_STARTER_PROMPT, NightWireSubmissionService, SubmissionCommand, SubmissionError,
    SubmissionMode,
};
use terminalq_store::tx::AtomicMutationStore;

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");
const CONTRACT_EXAMPLE: &str = include_str!("../../../contracts/examples/submission.json");

async fn initialized_store(path: Option<&Path>) -> AtomicMutationStore {
    let options = match path {
        Some(path) => SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true),
        None => SqliteConnectOptions::new()
            .filename(":memory:")
            .foreign_keys(true),
    };
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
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
    let store = initialized_store(None).await;
    let result = NightWireSubmissionService::new(store.clone(), SubmissionMode::Synthetic)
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
    assert_eq!(actual["submission_id"], "sub_demo_001");
    assert_eq!(actual["room_id"], "room_night_wire");
    assert_eq!(actual["status"], "filed");
    assert_eq!(actual["revision"], 4);
    assert!(actual["scope_explanation"].is_null());
    assert!(actual["lede"].as_str().is_some_and(|lede| !lede.is_empty()));
    assert_eq!(actual["dispatches"].as_array().map(Vec::len), Some(1));
    assert_eq!(actual["artifact_ids"].as_array().map(Vec::len), Some(2));

    let room = RoomId::parse("room_night_wire").expect("room id");
    let events = store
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
        transitions,
        [
            ("step_route_001", "pending"),
            ("step_route_001", "active"),
            ("step_route_001", "complete"),
            ("step_evidence_001", "pending"),
            ("step_evidence_001", "active"),
            ("step_evidence_001", "complete"),
            ("step_publish_001", "pending"),
            ("step_publish_001", "active"),
            ("step_publish_001", "complete"),
        ]
        .map(|(step, status)| (step.to_string(), status.to_string()))
    );
}

#[tokio::test]
async fn restart_reconstructs_the_authoritative_lede_evidence_and_dissent() {
    let directory = std::env::temp_dir().join(format!(
        "terminalq-night-wire-restart-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("scratch directory");
    let path = directory.join("night-wire.sqlite3");
    let first_store = initialized_store(Some(&path)).await;
    let first_service = NightWireSubmissionService::new(first_store, SubmissionMode::Synthetic);
    first_service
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

    let reopened = initialized_store(Some(&path)).await;
    let after = NightWireSubmissionService::new(reopened, SubmissionMode::Synthetic)
        .snapshot("room_night_wire", "prn_owner_human")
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
    assert_eq!(
        after.verdict.dissent[0].linked_contribution_ids,
        after
            .result
            .dispatches
            .iter()
            .map(|dispatch| dispatch.contribution_id.clone())
            .collect::<Vec<_>>()
    );
    std::fs::remove_dir_all(directory).expect("remove scratch directory");
}

#[tokio::test]
async fn unsupported_question_returns_scope_explanation_without_fabricated_analysis_or_writes() {
    let store = initialized_store(None).await;
    let result = NightWireSubmissionService::new(store.clone(), SubmissionMode::Synthetic)
        .submit(command(
            "Should I buy a live security at today's market price?",
            "night-wire:scope",
            Some(0),
        ))
        .await
        .expect("unsupported prompts are controlled outcomes");

    assert_eq!(
        result.status,
        terminalq_runtime::night_wire::SubmissionStatus::Unsupported
    );
    assert!(result.dispatches.is_empty());
    assert!(result.artifact_ids.is_empty());
    assert!(result.lede.is_none());
    let explanation = result
        .scope_explanation
        .expect("unsupported outcome explains scope");
    assert!(explanation.contains("deterministic Night Wire demonstration"));
    assert!(explanation.contains("does not provide live market or trading analysis"));
    assert!(!explanation.contains("buy"));
    assert!(!explanation.contains("security"));

    let room = RoomId::parse("room_night_wire").expect("room id");
    assert_eq!(store.room_revision(&room).await.expect("revision").get(), 0);
    assert!(
        store
            .committed_events(&room, 0)
            .await
            .expect("events")
            .is_empty()
    );
}

#[tokio::test]
async fn live_mode_fails_closed_before_any_store_write() {
    let store = initialized_store(None).await;
    let error = NightWireSubmissionService::new(store.clone(), SubmissionMode::Live)
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:0003",
            Some(0),
        ))
        .await
        .expect_err("live store must reject the synthetic service");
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
}

#[tokio::test]
async fn replay_is_byte_identical_and_conflicting_key_reuse_does_not_write() {
    let store = initialized_store(None).await;
    let service = NightWireSubmissionService::new(store.clone(), SubmissionMode::Synthetic);
    let first = service
        .submit(command(
            NIGHT_WIRE_STARTER_PROMPT,
            "night-wire:0004",
            Some(0),
        ))
        .await
        .expect("first submission");
    let replay = service
        .submit(command(
            &format!("  {NIGHT_WIRE_STARTER_PROMPT}  "),
            "night-wire:0004",
            Some(0),
        ))
        .await
        .expect("normalized replay");
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&replay).unwrap()
    );

    let error = service
        .submit(command(
            "Summarize the synthetic Night Wire filing and preserve dissent.",
            "night-wire:0004",
            Some(0),
        ))
        .await
        .expect_err("same key with a different supported prompt must conflict");
    assert!(matches!(error, SubmissionError::IdempotencyConflict));

    let room = RoomId::parse("room_night_wire").expect("room id");
    assert_eq!(
        store
            .room_revision(&room)
            .await
            .expect("room revision")
            .get(),
        4
    );
    assert_eq!(
        store
            .committed_events(&room, 0)
            .await
            .expect("events")
            .len(),
        12
    );
}
