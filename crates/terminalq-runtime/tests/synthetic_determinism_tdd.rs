use serde_json::json;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_runtime::adapters::ScriptedAdapter;
use terminalq_runtime::clock::ScriptedClock;
use terminalq_runtime::fixture::night_wire_scenario;
use terminalq_runtime::ids::ScriptedIdentifiers;
use terminalq_runtime::synthetic::{
    ScriptedScheduler, SyntheticEventType, SyntheticJob, SyntheticPlan, SyntheticRuntime,
};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::migrations::migrate;
use terminalq_store::tx::{
    AtomicMutationStore, CreateResourceMutation, NewEvent, UpdateResourceMutation,
};

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");
const DISPATCH_MIGRATION: &str =
    include_str!("../../terminalq-store/migrations/0003_event_dispatch_cursors.sql");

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
    sqlx::raw_sql(DISPATCH_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply dispatch schema");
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
    migrate(&pool).await.expect("migrate synthetic test store");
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

async fn seed_file_submission_prefix(
    store: AtomicMutationStore,
) -> terminalq_runtime::synthetic::SyntheticRun {
    SyntheticRuntime::new(
        store,
        ScriptedClock::new(["2026-01-15T14:29:00Z", "2026-01-15T14:30:00Z"]),
        ScriptedIdentifiers::new(
            ["submission_synthetic_001"],
            ["evt_synthetic.0001"],
            ["synthetic:0001"],
        ),
        ScriptedScheduler::new(["file_submission"]),
        ScriptedAdapter::new([(
            "file_submission",
            json!({
                "step_id": "step_route_001",
                "label": "Routing to attributed contributors",
                "status": "complete"
            }),
        )]),
    )
    .run(SyntheticPlan {
        room_id: "room_night_wire".to_string(),
        actor_principal_id: "prn_owner_human".to_string(),
        jobs: vec![SyntheticJob {
            key: "file_submission".to_string(),
            event_type: SyntheticEventType::SubmissionFiling,
        }],
    })
    .await
    .expect("seed the committed synthetic prefix")
}

async fn seed_colliding_contribution(store: &AtomicMutationStore) {
    store
        .create_resource(CreateResourceMutation {
            actor_principal_id: PrincipalId::parse("prn_owner_human").unwrap(),
            operation: "seed.synthetic_collision".to_string(),
            idempotency_key: IdempotencyKey::parse("seed:collision1").unwrap(),
            request_fingerprint: RequestFingerprint::from_bytes(b"seed-collision"),
            room_id: RoomId::parse("room_night_wire").unwrap(),
            resource_id: ResourceId::parse("contribution_synthetic_001").unwrap(),
            expected_room_revision: Some(Revision::zero()),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: json!({"seed": true}).to_string(),
            occurred_at: "2026-01-14T12:00:00Z".to_string(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_seed.collision1").unwrap(),
                    "contribution.created",
                    json!({
                        "contribution_id": "contribution_synthetic_001",
                        "order": 1,
                        "author": {
                            "principal_id": "prn_owner_human",
                            "kind": "human",
                            "display_name": "Demo Owner",
                            "handle": "@owner"
                        },
                        "contribution_kind": "message",
                        "title": "Existing contribution",
                        "summary": "A pre-existing resource collides with the later synthetic job.",
                        "status": "filed",
                        "stance": null
                    })
                    .to_string(),
                    "2026-01-14T12:00:00Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("seed later resource collision");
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
async fn captured_at_rejects_invalid_or_non_utc_scripted_timestamps() {
    for invalid in ["not-a-timestamp", "2030-02-03T05:05:09+01:00"] {
        let mut scenario = night_wire_scenario().expect("embedded fixture is valid");
        scenario.clock = ScriptedClock::new([
            "2030-02-03T04:05:06Z",
            "2030-02-03T04:05:07Z",
            "2030-02-03T04:05:08Z",
            invalid,
        ]);
        let error = SyntheticRuntime::new(
            initialized_store(true).await,
            scenario.clock,
            scenario.ids,
            scenario.scheduler,
            scenario.adapter,
        )
        .run(scenario.plan)
        .await
        .expect_err("snapshot capture time must be canonical UTC");

        assert!(error.to_string().contains("RFC 3339 UTC"));
    }
}

#[tokio::test]
async fn retry_with_new_generated_ids_replays_original_resources_and_events() {
    let store = initialized_store(true).await;
    let first_scenario = night_wire_scenario().expect("embedded fixture is valid");
    let first = SyntheticRuntime::new(
        store.clone(),
        first_scenario.clock,
        first_scenario.ids,
        first_scenario.scheduler,
        first_scenario.adapter,
    )
    .run(first_scenario.plan)
    .await
    .expect("initial synthetic operation succeeds");

    let mut retry = night_wire_scenario().expect("embedded fixture is valid");
    retry.ids = ScriptedIdentifiers::new(
        [
            "submission_retry_generated",
            "contribution_retry_generated",
            "briefing_retry_generated",
        ],
        [
            "evt_retry.generated1",
            "evt_retry.generated2",
            "evt_retry.generated3",
        ],
        ["synthetic:0001", "synthetic:0002", "synthetic:0003"],
    );
    let replay = SyntheticRuntime::new(
        store.clone(),
        retry.clock,
        retry.ids,
        retry.scheduler,
        retry.adapter,
    )
    .run(retry.plan)
    .await
    .expect("retry replays the original durable result");

    assert_eq!(replay, first);
    let room = terminalq_domain::room::RoomId::parse("room_night_wire").unwrap();
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 3);
    assert_eq!(store.committed_events(&room, 0).await.unwrap().len(), 3);
}

#[tokio::test]
async fn retry_with_changed_clock_returns_byte_identical_original_run() {
    let store = initialized_store(true).await;
    let first_scenario = night_wire_scenario().expect("embedded fixture is valid");
    let first = SyntheticRuntime::new(
        store.clone(),
        first_scenario.clock,
        first_scenario.ids,
        first_scenario.scheduler,
        first_scenario.adapter,
    )
    .run(first_scenario.plan)
    .await
    .expect("initial synthetic operation succeeds");

    let mut retry = night_wire_scenario().expect("embedded fixture is valid");
    retry.clock = ScriptedClock::new([
        "2031-04-05T06:07:08Z",
        "2031-04-05T06:07:09Z",
        "2031-04-05T06:07:10Z",
        "2031-04-05T06:07:11Z",
    ]);
    let replay = SyntheticRuntime::new(
        store.clone(),
        retry.clock,
        retry.ids,
        retry.scheduler,
        retry.adapter,
    )
    .run(retry.plan)
    .await
    .expect("retry replays the original capture timestamp");

    assert_eq!(
        serde_json::to_vec(&replay).unwrap(),
        serde_json::to_vec(&first).unwrap()
    );
    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 3);
    assert_eq!(store.committed_events(&room, 0).await.unwrap().len(), 3);
}

#[tokio::test]
async fn retrying_a_committed_prefix_with_a_changed_clock_fails_before_new_writes() {
    let store = initialized_store(true).await;
    let prefix = seed_file_submission_prefix(store.clone()).await;
    assert_eq!(prefix.snapshot.revision, 1);
    assert_eq!(prefix.snapshot.captured_at, "2026-01-15T14:30:00Z");
    let room = RoomId::parse("room_night_wire").unwrap();
    let committed_prefix_events = store.committed_events(&room, 0).await.unwrap();

    let mut retry = night_wire_scenario().expect("embedded fixture is valid");
    retry.clock = ScriptedClock::new([
        "2031-04-05T06:07:08Z",
        "2031-04-05T06:07:09Z",
        "2031-04-05T06:07:10Z",
        "2031-04-05T06:07:11Z",
    ]);
    let error = SyntheticRuntime::new(
        store.clone(),
        retry.clock,
        retry.ids,
        retry.scheduler,
        retry.adapter,
    )
    .run(retry.plan)
    .await
    .expect_err("a changed capture time cannot extend a committed prefix");

    assert!(error.to_string().contains("capture timestamp"));
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 1);
    assert_eq!(
        store.committed_events(&room, 0).await.unwrap(),
        committed_prefix_events
    );
}

#[tokio::test]
async fn duplicate_scripted_resource_ids_are_rejected_before_any_write() {
    let store = initialized_store(true).await;
    let mut scenario = night_wire_scenario().expect("embedded fixture is valid");
    scenario.ids = ScriptedIdentifiers::new(
        [
            "resource_duplicate",
            "resource_duplicate",
            "briefing_synthetic_001",
        ],
        [
            "evt_synthetic.0001",
            "evt_synthetic.0002",
            "evt_synthetic.0003",
        ],
        ["synthetic:0001", "synthetic:0002", "synthetic:0003"],
    );

    let error = SyntheticRuntime::new(
        store.clone(),
        scenario.clock,
        scenario.ids,
        scenario.scheduler,
        scenario.adapter,
    )
    .run(scenario.plan)
    .await
    .expect_err("duplicate resource ids must fail in preflight");

    assert!(error.to_string().contains("duplicate resource"));
    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 0);
    assert!(store.committed_events(&room, 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn duplicate_scripted_event_ids_are_rejected_before_any_write() {
    let store = initialized_store(true).await;
    let mut scenario = night_wire_scenario().expect("embedded fixture is valid");
    scenario.ids = ScriptedIdentifiers::new(
        [
            "submission_synthetic_001",
            "contribution_synthetic_001",
            "briefing_synthetic_001",
        ],
        [
            "evt_duplicate.0001",
            "evt_duplicate.0001",
            "evt_synthetic.0003",
        ],
        ["synthetic:0001", "synthetic:0002", "synthetic:0003"],
    );

    let error = SyntheticRuntime::new(
        store.clone(),
        scenario.clock,
        scenario.ids,
        scenario.scheduler,
        scenario.adapter,
    )
    .run(scenario.plan)
    .await
    .expect_err("duplicate event ids must fail in preflight");

    assert!(error.to_string().contains("duplicate event"));
    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 0);
    assert!(store.committed_events(&room, 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn artifact_revision_binding_is_validated_before_any_write() {
    let store = initialized_store(true).await;
    let mut scenario = night_wire_scenario().expect("embedded fixture is valid");
    scenario.adapter.replace_response(
        "publish_briefing",
        json!({
            "artifact_kind": "briefing",
            "revision": 2,
            "version": 1,
            "status": "current"
        }),
    );

    let error = SyntheticRuntime::new(
        store.clone(),
        scenario.clock,
        scenario.ids,
        scenario.scheduler,
        scenario.adapter,
    )
    .run(scenario.plan)
    .await
    .expect_err("create-time artifact revision mismatch must fail in preflight");

    assert!(error.to_string().contains("revision must match"));
    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 0);
    assert!(store.committed_events(&room, 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn preexisting_later_resource_collision_rolls_back_the_entire_synthetic_batch() {
    let store = initialized_store(true).await;
    seed_colliding_contribution(&store).await;
    let room = RoomId::parse("room_night_wire").unwrap();
    let revision_before = store.room_revision(&room).await.unwrap();
    let events_before = store.committed_events(&room, 0).await.unwrap();

    let scenario = night_wire_scenario().expect("embedded fixture is valid");
    let error = SyntheticRuntime::new(
        store.clone(),
        scenario.clock,
        scenario.ids,
        scenario.scheduler,
        scenario.adapter,
    )
    .run(scenario.plan)
    .await
    .expect_err("a later unique collision must reject the complete batch");

    assert!(error.to_string().contains("resource id already exists"));
    assert_eq!(store.room_revision(&room).await.unwrap(), revision_before);
    assert_eq!(
        store.committed_events(&room, 0).await.unwrap(),
        events_before
    );
    assert!(
        store
            .resource_state(&ResourceId::parse("submission_synthetic_001").unwrap())
            .await
            .unwrap()
            .is_none(),
        "the valid first job must be rolled back with the colliding later job"
    );
}

#[tokio::test]
async fn rescheduled_retry_with_original_keys_returns_original_resource_order() {
    let store = initialized_store(true).await;
    let first_scenario = night_wire_scenario().expect("embedded fixture is valid");
    let first = SyntheticRuntime::new(
        store.clone(),
        first_scenario.clock,
        first_scenario.ids,
        first_scenario.scheduler,
        first_scenario.adapter,
    )
    .run(first_scenario.plan)
    .await
    .expect("initial synthetic operation succeeds");

    let mut retry = night_wire_scenario().expect("embedded fixture is valid");
    retry.scheduler =
        ScriptedScheduler::new(["publish_briefing", "file_submission", "publish_dispatch"]);
    retry.ids = ScriptedIdentifiers::new(
        [
            "briefing_retry_rescheduled",
            "submission_retry_rescheduled",
            "contribution_retry_rescheduled",
        ],
        [
            "evt_retry.rescheduled1",
            "evt_retry.rescheduled2",
            "evt_retry.rescheduled3",
        ],
        ["synthetic:0003", "synthetic:0001", "synthetic:0002"],
    );
    let replay = SyntheticRuntime::new(
        store.clone(),
        retry.clock,
        retry.ids,
        retry.scheduler,
        retry.adapter,
    )
    .run(retry.plan)
    .await
    .expect("rescheduled retry replays the original run order");

    assert_eq!(
        serde_json::to_vec(&replay).unwrap(),
        serde_json::to_vec(&first).unwrap()
    );
    assert_eq!(
        replay
            .snapshot
            .resources
            .iter()
            .map(|resource| resource.resource_id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "submission_synthetic_001",
            "contribution_synthetic_001",
            "briefing_synthetic_001"
        ]
    );
    let room = RoomId::parse("room_night_wire").unwrap();
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 3);
    assert_eq!(store.committed_events(&room, 0).await.unwrap().len(), 3);
}

#[tokio::test]
async fn retry_reconstructs_original_result_after_resource_is_legally_updated() {
    let store = initialized_store(true).await;
    let first_scenario = night_wire_scenario().expect("embedded fixture is valid");
    let first = SyntheticRuntime::new(
        store.clone(),
        first_scenario.clock,
        first_scenario.ids,
        first_scenario.scheduler,
        first_scenario.adapter,
    )
    .run(first_scenario.plan)
    .await
    .expect("initial synthetic operation succeeds");

    let room_id = RoomId::parse("room_night_wire").unwrap();
    let submission_id = ResourceId::parse("submission_synthetic_001").unwrap();
    store
        .update_resource(UpdateResourceMutation {
            actor_principal_id: PrincipalId::parse("prn_owner_human").unwrap(),
            room_id: room_id.clone(),
            resource_id: submission_id.clone(),
            expected_room_revision: Some(Revision::new(3).unwrap()),
            final_room_revision_json_pointer: None,
            state_json: json!({"status": "legally-updated-after-original-result"}).to_string(),
            occurred_at: "2026-01-15T14:31:00Z".to_string(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_submission.updated").unwrap(),
                    "submission.filing",
                    json!({
                        "submission_id": "submission_synthetic_001",
                        "step_id": "step_followup_001",
                        "label": "Later legal update",
                        "status": "complete"
                    })
                    .to_string(),
                    "2026-01-15T14:31:00Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("later resource update is legal");
    let current = store
        .resource_state(&submission_id)
        .await
        .unwrap()
        .expect("updated state exists");
    assert_eq!(current.revision(), Revision::new(2).unwrap());
    assert!(current.state_json().contains("legally-updated"));

    let retry = night_wire_scenario().expect("embedded fixture is valid");
    let replay = SyntheticRuntime::new(
        store.clone(),
        retry.clock,
        retry.ids,
        retry.scheduler,
        retry.adapter,
    )
    .run(retry.plan)
    .await
    .expect("retry reconstructs the immutable original result");

    assert_eq!(replay, first);
    assert_eq!(store.room_revision(&room_id).await.unwrap().get(), 4);
    assert_eq!(store.committed_events(&room_id, 0).await.unwrap().len(), 4);
}

#[tokio::test]
async fn retry_with_conflicting_script_and_same_keys_is_rejected_without_new_writes() {
    let store = initialized_store(true).await;
    let first = night_wire_scenario().expect("embedded fixture is valid");
    SyntheticRuntime::new(
        store.clone(),
        first.clock,
        first.ids,
        first.scheduler,
        first.adapter,
    )
    .run(first.plan)
    .await
    .expect("initial synthetic operation succeeds");

    let mut conflict = night_wire_scenario().expect("embedded fixture is valid");
    conflict.adapter.replace_response(
        "file_submission",
        json!({
            "step_id": "step_route_001",
            "label": "Conflicting retry",
            "status": "complete"
        }),
    );
    let error = SyntheticRuntime::new(
        store.clone(),
        conflict.clock,
        conflict.ids,
        conflict.scheduler,
        conflict.adapter,
    )
    .run(conflict.plan)
    .await
    .expect_err("same idempotency key cannot represent a different script");

    assert!(error.to_string().contains("different request"));
    let room = terminalq_domain::room::RoomId::parse("room_night_wire").unwrap();
    assert_eq!(store.room_revision(&room).await.unwrap().get(), 3);
    assert_eq!(store.committed_events(&room, 0).await.unwrap().len(), 3);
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
