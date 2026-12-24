use serde_json::json;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use terminalq_runtime::clock::ScriptedClock;
use terminalq_runtime::fixture::night_wire_scenario;
use terminalq_runtime::ids::ScriptedIdentifiers;
use terminalq_runtime::synthetic::{ScriptedScheduler, SyntheticRuntime};
use terminalq_store::tx::AtomicMutationStore;

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");

async fn initialized_store(actor_is_member: bool) -> AtomicMutationStore {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(":memory:")
                .foreign_keys(true),
        )
        .await
        .expect("open isolated synthetic database");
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
    if !actor_is_member {
        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at) \
             VALUES ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed non-member synthetic actor");
    }
    let store = AtomicMutationStore::new(pool);
    store.initialize().await.expect("initialize store");
    store
}

async fn run_fixture() -> terminalq_runtime::synthetic::SyntheticRun {
    let scenario = night_wire_scenario().expect("embedded fixture is valid");
    SyntheticRuntime::new(
        initialized_store(true).await,
        scenario.clock,
        scenario.ids,
        scenario.scheduler,
        scenario.adapter,
    )
    .run(scenario.plan)
    .await
    .expect("synthetic operation succeeds")
}

#[tokio::test]
async fn identical_scripts_reproduce_durable_snapshot_and_ordered_events() {
    let first = run_fixture().await;
    let second = run_fixture().await;

    assert_eq!(first, second);
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&second).unwrap()
    );
    assert_eq!(first.snapshot.revision, 3);
    assert_eq!(first.snapshot.watermark, 3);
    assert_eq!(first.snapshot.resources.len(), 3);
    assert_eq!(first.events.len(), 3);
    assert_eq!(
        first
            .events
            .iter()
            .map(|event| event.room_sequence)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(
        first
            .events
            .iter()
            .map(|event| event.event_type.as_str())
            .collect::<Vec<_>>(),
        vec![
            "submission.filing",
            "contribution.created",
            "artifact.published"
        ]
    );
    let encoded = serde_json::to_string(&first).unwrap();
    assert!(!encoded.contains("http://"));
    assert!(!encoded.contains("https://"));
    for forbidden in ["api_key", "access_token", "authorization", "password"] {
        assert!(!encoded.to_ascii_lowercase().contains(forbidden));
    }
}

#[tokio::test]
async fn injected_clock_identifiers_adapter_and_scheduler_control_completion() {
    let mut scenario = night_wire_scenario().expect("embedded fixture is valid");
    scenario.scheduler =
        ScriptedScheduler::new(["publish_dispatch", "file_submission", "publish_briefing"]);
    scenario.clock = ScriptedClock::new([
        "2030-02-03T04:05:06Z",
        "2030-02-03T04:05:07Z",
        "2030-02-03T04:05:08Z",
        "2030-02-03T04:05:09Z",
    ]);
    scenario.ids = ScriptedIdentifiers::new(
        [
            "contribution_controlled",
            "submission_controlled",
            "briefing_controlled",
        ],
        ["evt_controlled.1", "evt_controlled.2", "evt_controlled.3"],
        ["controlled:0001", "controlled:0002", "controlled:0003"],
    );
    scenario.adapter.replace_response(
        "publish_dispatch",
        json!({
            "order": 9,
            "author": {
                "principal_id": "prn_wire_bot",
                "kind": "bot",
                "display_name": "Controlled Wire",
                "handle": "@controlled"
            },
            "contribution_kind": "dispatch",
            "title": "Injected adapter response",
            "summary": "The scripted adapter controls durable output.",
            "status": "filed",
            "stance": "supports"
        }),
    );

    let result = SyntheticRuntime::new(
        initialized_store(true).await,
        scenario.clock,
        scenario.ids,
        scenario.scheduler,
        scenario.adapter,
    )
    .run(scenario.plan)
    .await
    .expect("controlled synthetic operation succeeds");

    assert_eq!(result.events[0].event_type, "contribution.created");
    assert_eq!(result.events[0].event_id, "evt_controlled.1");
    assert_eq!(result.events[0].occurred_at, "2030-02-03T04:05:06Z");
    assert_eq!(result.snapshot.captured_at, "2030-02-03T04:05:09Z");
    assert_eq!(
        result.snapshot.resources[0].resource_id,
        "contribution_controlled"
    );
    assert!(
        result.snapshot.resources[0]
            .state
            .to_string()
            .contains("Injected adapter response")
    );
}

#[tokio::test]
async fn synthetic_mode_uses_real_authorization_and_persists_nothing_on_denial() {
    let mut scenario = night_wire_scenario().expect("embedded fixture is valid");
    scenario.plan.actor_principal_id = "prn_outsider_human".to_string();
    let store = initialized_store(false).await;
    let observed_store = store.clone();
    let error = SyntheticRuntime::new(
        store,
        scenario.clock,
        scenario.ids,
        scenario.scheduler,
        scenario.adapter,
    )
    .run(scenario.plan)
    .await
    .expect_err("non-member synthetic actor must be denied");

    assert!(error.to_string().contains("not a room member"));
    let room = terminalq_domain::room::RoomId::parse("room_night_wire").unwrap();
    assert!(
        observed_store
            .committed_events(&room, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(observed_store.room_revision(&room).await.unwrap().get(), 0);
}
