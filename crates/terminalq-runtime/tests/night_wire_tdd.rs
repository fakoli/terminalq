use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use terminalq_domain::room::RoomId;
use terminalq_runtime::submission::{
    NIGHT_WIRE_STARTER_PROMPT, NightWireSubmissionService, SubmissionStatus,
};
use terminalq_store::tx::AtomicMutationStore;

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");

async fn initialized_store() -> AtomicMutationStore {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(":memory:")
                .foreign_keys(true),
        )
        .await
        .expect("open isolated Night Wire database");
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply schema");
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed owner");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at) \
         VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed room");
    let store = AtomicMutationStore::new(pool);
    store.initialize().await.expect("initialize store");
    store
}

#[tokio::test]
async fn supported_starter_prompt_resolves_the_complete_night_wire_journey() {
    let store = initialized_store().await;
    let outcome = NightWireSubmissionService::new(store.clone())
        .submit(NIGHT_WIRE_STARTER_PROMPT)
        .await
        .expect("supported scripted submission succeeds");

    assert_eq!(outcome.status, SubmissionStatus::Filed);
    assert!(outcome.scope_explanation.is_none());
    let journey = outcome.journey.expect("filed outcome has a journey");
    assert_eq!(journey.prompt, NIGHT_WIRE_STARTER_PROMPT);
    assert_eq!(journey.room_id, "room_night_wire");
    assert_eq!(journey.revision, 3);
    assert_eq!(journey.filing.steps.len(), 3);
    assert!(
        journey
            .filing
            .steps
            .iter()
            .all(|step| step.status == "complete" && step.completed_at.is_some())
    );

    let dispatch = journey.dispatches.first().expect("attributed dispatch");
    assert_eq!(dispatch.author.principal_id, "prn_wire_bot");
    assert_eq!(dispatch.author.display_name, "Desk Wire");
    assert_eq!(dispatch.author.kind, "bot");
    assert_eq!(dispatch.evidence_ids, ["evd_synthetic_filing_001"]);

    assert!(!journey.briefing.lede.is_empty());
    assert_eq!(
        journey.briefing.contribution_ids,
        [dispatch.contribution_id.clone()]
    );
    let dissent = journey
        .briefing
        .dissent
        .first()
        .expect("briefing preserves dissent");
    assert_eq!(dissent.contributor.principal_id, "prn_risk_bot");
    assert_eq!(
        dissent.linked_contribution_ids,
        [dispatch.contribution_id.clone()]
    );
    assert_eq!(dissent.evidence_ids, dispatch.evidence_ids);

    let evidence = journey.evidence.first().expect("expandable evidence");
    assert_eq!(evidence.evidence_id, dispatch.evidence_ids[0]);
    assert_eq!(evidence.source_name, "Synthetic filing index");
    assert_eq!(evidence.source_kind, "filing");
    assert!(evidence.locator.starts_with("synthetic://"));
    assert_eq!(evidence.observation_time, "2026-01-15T14:20:00Z");
    assert!(!evidence.excerpt.is_empty());

    assert_eq!(journey.durable.events.len(), 3);
    assert_eq!(journey.durable.snapshot.watermark, 3);
    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 3);
    assert_eq!(store.committed_events(&room, 0).await.unwrap().len(), 3);
}

#[tokio::test]
async fn unsupported_question_returns_scope_explanation_without_fabricated_analysis_or_writes() {
    let store = initialized_store().await;
    let outcome = NightWireSubmissionService::new(store.clone())
        .submit("Should I buy a live security at today's market price?")
        .await
        .expect("unsupported prompts are controlled outcomes");

    assert_eq!(outcome.status, SubmissionStatus::Unsupported);
    assert!(outcome.journey.is_none());
    let explanation = outcome
        .scope_explanation
        .expect("unsupported outcome explains scope");
    assert!(explanation.contains("deterministic Night Wire demonstration"));
    assert!(explanation.contains("does not provide live market or trading analysis"));
    assert!(!explanation.contains("buy"));
    assert!(!explanation.contains("security"));

    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 0);
    assert!(store.committed_events(&room, 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn identical_supported_submissions_replay_byte_identical_evidence() {
    let store = initialized_store().await;
    let service = NightWireSubmissionService::new(store.clone());
    let first = service
        .submit(NIGHT_WIRE_STARTER_PROMPT)
        .await
        .expect("first submission");
    let replay = service
        .submit(&format!("  {NIGHT_WIRE_STARTER_PROMPT}  "))
        .await
        .expect("normalized prompt replays the script");

    assert_eq!(first, replay);
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&replay).unwrap()
    );
    let encoded = serde_json::to_string(&first).unwrap().to_ascii_lowercase();
    for forbidden in [
        "api_key",
        "access_token",
        "authorization",
        "password",
        "http://",
        "https://",
    ] {
        assert!(!encoded.contains(forbidden), "found {forbidden}");
    }

    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 3);
    assert_eq!(store.committed_events(&room, 0).await.unwrap().len(), 3);
}
