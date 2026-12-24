use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::tx::{
    AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent, UpdateResourceMutation,
};

const INITIAL_MIGRATION: &str = include_str!("../migrations/0001_initial.sql");
static NEXT_DATABASE: AtomicU64 = AtomicU64::new(1);

struct TestStore {
    store: AtomicMutationStore,
    pool: sqlx::SqlitePool,
    path: PathBuf,
}

impl Drop for TestStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.path.with_extension("sqlite3-wal"));
        let _ = std::fs::remove_file(self.path.with_extension("sqlite3-shm"));
    }
}

async fn connect(path: &Path) -> sqlx::SqlitePool {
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
        .expect("connect test database")
}

async fn test_store() -> TestStore {
    let sequence = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "terminalq-atomic-mutations-{}-{sequence}.sqlite3",
        std::process::id()
    ));
    let pool = connect(&path).await;
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply ownership migration");

    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_owner', 'human', 'Desk Owner', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("seed owner");
    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_editor', 'human', 'Desk Editor', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("seed editor");
    sqlx::query("INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_night_wire', 'prn_owner', 'Night Wire', '2026-01-01T00:00:00Z')")
        .execute(&pool)
        .await
        .expect("seed room");
    sqlx::query("INSERT INTO room_members (room_id, principal_id, role) VALUES ('room_night_wire', 'prn_editor', 'member')")
        .execute(&pool)
        .await
        .expect("seed editor membership");

    let store = AtomicMutationStore::new(pool.clone());
    store
        .initialize()
        .await
        .expect("initialize atomic mutation tables");
    TestStore { store, pool, path }
}

fn principal(value: &str) -> PrincipalId {
    PrincipalId::parse(value).expect("valid principal id")
}

fn room(value: &str) -> RoomId {
    RoomId::parse(value).expect("valid room id")
}

fn resource(value: &str) -> ResourceId {
    ResourceId::parse(value).expect("valid resource id")
}

fn key(value: &str) -> IdempotencyKey {
    IdempotencyKey::parse(value).expect("valid idempotency key")
}

fn event(value: &str, status: &str) -> NewEvent {
    NewEvent::new(
        EventId::parse(value).expect("valid event id"),
        "submission.filing",
        format!(r#"{{"status":"{status}"}}"#),
        "2026-01-01T00:00:01Z",
    )
    .expect("valid event")
}

fn create_request(
    resource_id: &str,
    idempotency_key: &str,
    fingerprint: &[u8],
    expected_revision: Revision,
    event_ids: &[&str],
) -> CreateResourceMutation {
    CreateResourceMutation {
        actor_principal_id: principal("prn_owner"),
        operation: "room_submission_create".to_string(),
        idempotency_key: key(idempotency_key),
        request_fingerprint: RequestFingerprint::from_bytes(fingerprint),
        room_id: room("room_night_wire"),
        resource_id: resource(resource_id),
        expected_room_revision: expected_revision,
        state_json: r#"{"status":"filed"}"#.to_string(),
        occurred_at: "2026-01-01T00:00:01Z".to_string(),
        events: event_ids
            .iter()
            .enumerate()
            .map(|(index, event_id)| {
                event(event_id, if index == 0 { "active" } else { "complete" })
            })
            .collect(),
    }
}

#[test]
fn durable_identifiers_match_the_public_contract() {
    assert!(IdempotencyKey::parse("Request:0001").is_ok());
    assert!(IdempotencyKey::parse("short").is_err());
    assert!(IdempotencyKey::parse(" invalid-key").is_err());
    assert!(IdempotencyKey::parse("request/invalid").is_err());
    assert!(EventId::parse("evt_submission.0001").is_ok());
    assert!(EventId::parse("event_submission.0001").is_err());
    assert!(Revision::from_i64(-1).is_err());
    assert_eq!(Revision::zero().get(), 0);
}

#[tokio::test]
async fn one_commit_persists_state_revision_events_and_idempotency_record() {
    let database = test_store().await;
    let outcome = database
        .store
        .create_resource(create_request(
            "submission_0001",
            "request:0001",
            b"prompt=review-the-book",
            Revision::zero(),
            &["evt_submission.0001", "evt_submission.0002"],
        ))
        .await
        .expect("atomic create commits");

    assert!(!outcome.replayed());
    assert_eq!(outcome.receipt().room_revision(), Revision::new(1).unwrap());
    assert_eq!(
        outcome.receipt().entity_revision(),
        Revision::new(1).unwrap()
    );
    assert_eq!(outcome.receipt().first_event_sequence(), 1);
    assert_eq!(outcome.receipt().last_event_sequence(), 2);

    let state = database
        .store
        .resource_state(&resource("submission_0001"))
        .await
        .expect("read state")
        .expect("committed state exists");
    assert_eq!(state.state_json(), r#"{"status":"filed"}"#);
    assert_eq!(state.revision(), Revision::new(1).unwrap());
    assert_eq!(
        database
            .store
            .room_revision(&room("room_night_wire"))
            .await
            .expect("room revision"),
        Revision::new(1).unwrap()
    );

    let events = database
        .store
        .committed_events(&room("room_night_wire"), 0)
        .await
        .expect("read committed events");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].room_sequence(), 1);
    assert_eq!(events[1].room_sequence(), 2);
    assert_eq!(events[0].entity_revision(), Revision::new(1).unwrap());
    assert_eq!(events[1].entity_revision(), Revision::new(1).unwrap());

    let idempotency_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM idempotency_records")
        .fetch_one(&database.pool)
        .await
        .expect("count idempotency records");
    assert_eq!(idempotency_count, 1);
}

#[tokio::test]
async fn failure_mid_transaction_rolls_back_state_revision_events_and_replay_record() {
    let database = test_store().await;
    let error = database
        .store
        .create_resource(create_request(
            "submission_rollback",
            "request:rollback",
            b"prompt=rollback",
            Revision::zero(),
            &["evt_duplicate.0001", "evt_duplicate.0001"],
        ))
        .await
        .expect_err("duplicate event identity fails midway");
    assert!(matches!(error, MutationError::Storage(_)));

    let resource_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM resources WHERE id = 'submission_rollback'")
            .fetch_one(&database.pool)
            .await
            .expect("count resources");
    let state_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM resource_states WHERE resource_id = 'submission_rollback'",
    )
    .fetch_one(&database.pool)
    .await
    .expect("count states");
    let event_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM durable_events")
        .fetch_one(&database.pool)
        .await
        .expect("count events");
    let replay_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM idempotency_records")
        .fetch_one(&database.pool)
        .await
        .expect("count replay records");
    assert_eq!(
        (resource_count, state_count, event_count, replay_count),
        (0, 0, 0, 0)
    );
    assert_eq!(
        database
            .store
            .room_revision(&room("room_night_wire"))
            .await
            .expect("room revision"),
        Revision::zero()
    );
}

#[tokio::test]
async fn nonexistent_room_is_distinguished_from_existing_room_authorization_denial() {
    let database = test_store().await;
    let missing_room = room("room_missing");

    let mut create = create_request(
        "submission_missing_room",
        "request:missing1",
        b"prompt=missing-room",
        Revision::zero(),
        &["evt_missing.0001"],
    );
    create.room_id = missing_room.clone();
    let create_error = database
        .store
        .create_resource(create)
        .await
        .expect_err("creating in a nonexistent room fails");
    assert!(matches!(create_error, MutationError::RoomNotFound));

    let update_error = database
        .store
        .update_resource(UpdateResourceMutation {
            actor_principal_id: principal("prn_owner"),
            room_id: missing_room,
            resource_id: resource("submission_missing_room"),
            expected_room_revision: Revision::zero(),
            state_json: r#"{"status":"overwritten"}"#.to_string(),
            occurred_at: "2026-01-01T00:00:02Z".to_string(),
            events: vec![event("evt_missing.0002", "complete")],
        })
        .await
        .expect_err("updating in a nonexistent room fails");
    assert!(matches!(update_error, MutationError::RoomNotFound));

    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_outsider', 'human', 'Outsider', '2026-01-01T00:00:00Z')")
        .execute(&database.pool)
        .await
        .expect("seed non-member principal");
    let mut unauthorized = create_request(
        "submission_unauthorized",
        "request:denied01",
        b"prompt=denied",
        Revision::zero(),
        &["evt_denied.0001"],
    );
    unauthorized.actor_principal_id = principal("prn_outsider");
    let denied = database
        .store
        .create_resource(unauthorized)
        .await
        .expect_err("non-member remains denied for an existing room");
    assert!(matches!(denied, MutationError::ActorNotRoomMember));

    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM resources), (SELECT COUNT(*) FROM resource_states), (SELECT COUNT(*) FROM durable_events), (SELECT COUNT(*) FROM idempotency_records)",
    )
    .fetch_one(&database.pool)
    .await
    .expect("count denied mutation rows");
    assert_eq!(counts, (0, 0, 0, 0));
}

#[tokio::test]
async fn retry_after_lost_ack_replays_original_and_conflicting_key_reuse_is_rejected() {
    let database = test_store().await;
    let first = database
        .store
        .create_resource(create_request(
            "submission_replay",
            "request:replay1",
            b"prompt=stable",
            Revision::zero(),
            &["evt_replay.0001"],
        ))
        .await
        .expect("first create commits");

    database.pool.close().await;
    let recovered_pool = connect(&database.path).await;
    let recovered_store = AtomicMutationStore::new(recovered_pool.clone());
    recovered_store
        .initialize()
        .await
        .expect("reopen committed mutation tables");

    let replay = recovered_store
        .create_resource(create_request(
            "submission_replay",
            "request:replay1",
            b"prompt=stable",
            Revision::zero(),
            &["evt_retry_generated.0001"],
        ))
        .await
        .expect("retry after restart replays commit-before-acknowledgement");
    assert!(replay.replayed());
    assert_eq!(replay.receipt(), first.receipt());

    let conflict = recovered_store
        .create_resource(create_request(
            "submission_conflict",
            "request:replay1",
            b"prompt=different",
            Revision::new(1).unwrap(),
            &["evt_conflict.0001"],
        ))
        .await
        .expect_err("different request cannot reuse the key");
    assert!(matches!(conflict, MutationError::IdempotencyConflict));

    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM resource_states), (SELECT COUNT(*) FROM durable_events), (SELECT COUNT(*) FROM idempotency_records)",
    )
    .fetch_one(&recovered_pool)
    .await
    .expect("count durable rows");
    assert_eq!(counts, (1, 1, 1));
    assert!(
        recovered_store
            .resource_state(&resource("submission_conflict"))
            .await
            .expect("read conflict target")
            .is_none()
    );
}

#[tokio::test]
async fn stale_conditional_update_preserves_committed_state_and_event_history() {
    let database = test_store().await;
    database
        .store
        .create_resource(create_request(
            "submission_update",
            "request:update1",
            b"prompt=initial",
            Revision::zero(),
            &["evt_update.0001"],
        ))
        .await
        .expect("seed resource");

    let stale = database
        .store
        .update_resource(UpdateResourceMutation {
            actor_principal_id: principal("prn_owner"),
            room_id: room("room_night_wire"),
            resource_id: resource("submission_update"),
            expected_room_revision: Revision::zero(),
            state_json: r#"{"status":"overwritten"}"#.to_string(),
            occurred_at: "2026-01-01T00:00:02Z".to_string(),
            events: vec![event("evt_update.stale", "complete")],
        })
        .await
        .expect_err("stale compare-and-swap fails");
    assert!(matches!(
        stale,
        MutationError::StaleRevision { expected, actual }
            if expected == Revision::zero() && actual == Revision::new(1).unwrap()
    ));

    let state = database
        .store
        .resource_state(&resource("submission_update"))
        .await
        .expect("read state")
        .expect("state exists");
    assert_eq!(state.state_json(), r#"{"status":"filed"}"#);
    assert_eq!(state.revision(), Revision::new(1).unwrap());
    let events = database
        .store
        .committed_events(&room("room_night_wire"), 0)
        .await
        .expect("read events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_id(), "evt_update.0001");
}

#[tokio::test]
async fn concurrent_sqlite_writers_serialize_and_only_one_stale_guard_can_win() {
    let database = test_store().await;
    let left_store = database.store.clone();
    let right_store = database.store.clone();
    let left = create_request(
        "submission_left",
        "request:left01",
        b"prompt=left",
        Revision::zero(),
        &["evt_left.0001"],
    );
    let right = create_request(
        "submission_right",
        "request:right1",
        b"prompt=right",
        Revision::zero(),
        &["evt_right.0001"],
    );

    let (left_result, right_result) = tokio::join!(
        left_store.create_resource(left),
        right_store.create_resource(right)
    );
    let successes = [&left_result, &right_result]
        .iter()
        .filter(|result| result.is_ok())
        .count();
    let stale_conflicts = [left_result, right_result]
        .into_iter()
        .filter(|result| {
            matches!(
                result,
                Err(MutationError::StaleRevision { expected, actual })
                    if *expected == Revision::zero() && *actual == Revision::new(1).unwrap()
            )
        })
        .count();
    assert_eq!(successes, 1);
    assert_eq!(stale_conflicts, 1);

    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM resource_states), (SELECT COUNT(*) FROM durable_events), (SELECT COUNT(*) FROM idempotency_records)",
    )
    .fetch_one(&database.pool)
    .await
    .expect("count serialized mutation rows");
    assert_eq!(counts, (1, 1, 1));
    assert_eq!(
        database
            .store
            .room_revision(&room("room_night_wire"))
            .await
            .expect("room revision"),
        Revision::new(1).unwrap()
    );
}

#[tokio::test]
async fn concurrent_equivalent_creates_commit_once_and_share_one_receipt() {
    let database = test_store().await;
    let first_store = database.store.clone();
    let second_store = database.store.clone();
    let first_request = create_request(
        "submission_concurrent_replay",
        "request:same01",
        b"prompt=same",
        Revision::zero(),
        &["evt_same.0001"],
    );
    let second_request = create_request(
        "submission_concurrent_replay",
        "request:same01",
        b"prompt=same",
        Revision::zero(),
        &["evt_same_retry.0001"],
    );

    let (first, second) = tokio::join!(
        first_store.create_resource(first_request),
        second_store.create_resource(second_request)
    );
    let first = first.expect("first concurrent request succeeds");
    let second = second.expect("second concurrent request succeeds");
    assert_eq!(first.receipt(), second.receipt());
    assert_ne!(first.replayed(), second.replayed());

    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM resource_states), (SELECT COUNT(*) FROM durable_events), (SELECT COUNT(*) FROM idempotency_records)",
    )
    .fetch_one(&database.pool)
    .await
    .expect("count replay rows");
    assert_eq!(counts, (1, 1, 1));
}
