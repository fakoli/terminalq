use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::migrations::migrate;
use terminalq_store::tx::{
    AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent, UpdateResourceMutation,
};

const INITIAL_MIGRATION: &str = include_str!("../migrations/0001_initial.sql");
const DISPATCH_MIGRATION: &str = include_str!("../migrations/0003_event_dispatch_cursors.sql");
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
    sqlx::raw_sql(DISPATCH_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply dispatch migration");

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
    migrate(&pool)
        .await
        .expect("migrate atomic mutation test store");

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

fn event(value: &str, submission_id: &str, status: &str) -> NewEvent {
    NewEvent::new(
        EventId::parse(value).expect("valid event id"),
        "submission.filing",
        serde_json::json!({
            "submission_id": submission_id,
            "step_id": "step_filing",
            "label": "File submission",
            "status": status,
        })
        .to_string(),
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
        expected_room_revision: Some(expected_revision),
        unmatchable_expected_room_revision: None,
        final_room_revision_json_pointer: None,
        state_json: r#"{"status":"filed"}"#.to_string(),
        occurred_at: "2026-01-01T00:00:01Z".to_string(),
        events: event_ids
            .iter()
            .enumerate()
            .map(|(index, event_id)| {
                event(
                    event_id,
                    resource_id,
                    if index == 0 { "active" } else { "complete" },
                )
            })
            .collect(),
    }
}

fn unguarded_create_request(
    resource_id: &str,
    idempotency_key: &str,
    fingerprint: &[u8],
    event_id: &str,
) -> CreateResourceMutation {
    let mut request = create_request(
        resource_id,
        idempotency_key,
        fingerprint,
        Revision::zero(),
        &[event_id],
    );
    request.expected_room_revision = None;
    request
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

#[test]
fn durable_event_payloads_match_the_declared_contract() {
    let _submission = event("evt_valid.submission", "submission_valid", "active");

    let missing_submission_fields = NewEvent::new(
        EventId::parse("evt_invalid.missing_fields").unwrap(),
        "submission.filing",
        r#"{"status":"complete"}"#,
        "2026-01-01T00:00:01Z",
    );
    assert!(matches!(
        missing_submission_fields,
        Err(MutationError::InvalidMutation(_))
    ));

    let undeclared_type = NewEvent::new(
        EventId::parse("evt_invalid.undeclared").unwrap(),
        "submission.unknown",
        r#"{}"#,
        "2026-01-01T00:00:01Z",
    );
    assert!(matches!(
        undeclared_type,
        Err(MutationError::InvalidMutation(_))
    ));

    let contribution = NewEvent::new(
        EventId::parse("evt_valid.contribution").unwrap(),
        "contribution.created",
        serde_json::json!({
            "contribution_id": "contribution_valid",
            "order": 1,
            "author": {
                "principal_id": "prn_owner",
                "kind": "human",
                "display_name": "Desk Owner",
                "handle": "@owner",
            },
            "contribution_kind": "message",
            "title": "Opening note",
            "summary": "A contract-valid contribution.",
            "status": "filed",
            "stance": null,
        })
        .to_string(),
        "2026-01-01T00:00:01Z",
    );
    assert!(contribution.is_ok());

    let artifact = NewEvent::new(
        EventId::parse("evt_valid.artifact").unwrap(),
        "artifact.published",
        serde_json::json!({
            "artifact_id": "artifact_valid",
            "artifact_kind": "briefing",
            "revision": 1,
            "version": null,
            "status": "current",
        })
        .to_string(),
        "2026-01-01T00:00:01Z",
    );
    assert!(artifact.is_ok());
}

#[test]
fn contribution_author_handle_may_be_omitted_but_not_null() {
    let payload = serde_json::json!({
        "contribution_id": "contribution_valid",
        "order": 1,
        "author": {
            "principal_id": "prn_owner",
            "kind": "human",
            "display_name": "Desk Owner",
            "handle": "@owner",
        },
        "contribution_kind": "message",
        "title": "Opening note",
        "summary": "A contract-valid contribution.",
        "status": "filed",
    });
    let mut missing = payload.clone();
    missing["author"]
        .as_object_mut()
        .expect("author object")
        .remove("handle");
    let omitted = NewEvent::new(
        EventId::parse("evt_valid.omitted_handle").unwrap(),
        "contribution.created",
        missing.to_string(),
        "2026-01-01T00:00:01Z",
    );
    assert!(omitted.is_ok(), "omitted optional handle remains valid");

    let mut null = payload;
    null["author"]["handle"] = serde_json::Value::Null;
    let explicit_null = NewEvent::new(
        EventId::parse("evt_invalid.null_handle").unwrap(),
        "contribution.created",
        null.to_string(),
        "2026-01-01T00:00:01Z",
    );
    assert!(matches!(
        explicit_null,
        Err(MutationError::InvalidMutation(_))
    ));
}

#[test]
fn durable_event_identifiers_use_the_exact_contract_grammar() {
    let invalid_payloads = [
        (
            "evt_invalid.submission_id",
            "submission.filing",
            serde_json::json!({
                "submission_id": "sub_",
                "step_id": "step_filing",
                "label": "File submission",
                "status": "complete",
            }),
        ),
        (
            "evt_invalid.step_id",
            "submission.filing",
            serde_json::json!({
                "submission_id": "submission_valid",
                "step_id": "step",
                "label": "File submission",
                "status": "complete",
            }),
        ),
        (
            "evt_invalid.contribution_id",
            "contribution.created",
            serde_json::json!({
                "contribution_id": "a.b_1",
                "order": 1,
                "author": {
                    "principal_id": "prn_owner",
                    "kind": "human",
                    "display_name": "Desk Owner",
                    "handle": "@owner",
                },
                "contribution_kind": "message",
                "title": "Opening note",
                "summary": "A contribution.",
                "status": "filed",
            }),
        ),
        (
            "evt_invalid.principal_id",
            "contribution.created",
            serde_json::json!({
                "contribution_id": "contribution_valid",
                "order": 1,
                "author": {
                    "principal_id": "owner",
                    "kind": "human",
                    "display_name": "Desk Owner",
                    "handle": "@owner",
                },
                "contribution_kind": "message",
                "title": "Opening note",
                "summary": "A contribution.",
                "status": "filed",
            }),
        ),
        (
            "evt_invalid.artifact_id",
            "artifact.published",
            serde_json::json!({
                "artifact_id": "artifact",
                "artifact_kind": "briefing",
                "revision": 1,
                "status": "current",
            }),
        ),
    ];

    for (event_id, event_type, payload) in invalid_payloads {
        let result = NewEvent::new(
            EventId::parse(event_id).unwrap(),
            event_type,
            payload.to_string(),
            "2026-01-01T00:00:01Z",
        );
        assert!(matches!(result, Err(MutationError::InvalidMutation(_))));
    }
}

#[tokio::test]
async fn durable_event_replay_has_one_room_sequence_index() {
    let database = test_store().await;
    let room_sequence_indexes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ( \
             SELECT index_list.name \
             FROM pragma_index_list('durable_events') AS index_list \
             JOIN pragma_index_info(index_list.name) AS index_info \
             GROUP BY index_list.name \
             HAVING COUNT(*) = 2 \
                AND MAX(CASE WHEN index_info.seqno = 0 AND index_info.name = 'room_id' THEN 1 ELSE 0 END) = 1 \
                AND MAX(CASE WHEN index_info.seqno = 1 AND index_info.name = 'room_sequence' THEN 1 ELSE 0 END) = 1 \
         )",
    )
    .fetch_one(&database.pool)
    .await
    .expect("inspect durable event replay indexes");

    assert_eq!(
        room_sequence_indexes, 1,
        "the UNIQUE room sequence constraint already supplies the replay index"
    );
}

#[tokio::test]
async fn event_envelope_identifiers_match_contract_before_any_write() {
    let database = test_store().await;
    sqlx::query("INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room', 'prn_owner', 'Invalid Envelope Room', '2026-01-01T00:00:00Z')")
        .execute(&database.pool)
        .await
        .expect("seed domain-valid contract-invalid room id");

    let mut invalid_room = create_request(
        "submission_invalid_room",
        "request:badroom1",
        b"prompt=invalid-room-envelope",
        Revision::zero(),
        &["evt_invalid.room_envelope"],
    );
    invalid_room.room_id = room("room");
    let room_error = database
        .store
        .create_resource(invalid_room)
        .await
        .expect_err("contract-invalid envelope room id is rejected");
    assert!(matches!(room_error, MutationError::InvalidMutation(_)));

    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('owner', 'human', 'Invalid Envelope Actor', '2026-01-01T00:00:00Z')")
        .execute(&database.pool)
        .await
        .expect("seed domain-valid contract-invalid actor id");
    sqlx::query("INSERT INTO room_members (room_id, principal_id, role) VALUES ('room_night_wire', 'owner', 'member')")
        .execute(&database.pool)
        .await
        .expect("authorize contract-invalid actor");

    let mut invalid_actor = create_request(
        "submission_invalid_actor",
        "request:badactor",
        b"prompt=invalid-actor-envelope",
        Revision::zero(),
        &["evt_invalid.actor_envelope"],
    );
    invalid_actor.actor_principal_id = principal("owner");
    let actor_error = database
        .store
        .create_resource(invalid_actor)
        .await
        .expect_err("contract-invalid envelope actor id is rejected");
    assert!(matches!(actor_error, MutationError::InvalidMutation(_)));

    let rejected_counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM resources), (SELECT COUNT(*) FROM resource_states), (SELECT COUNT(*) FROM durable_events), (SELECT COUNT(*) FROM idempotency_records), (SELECT COUNT(*) FROM room_mutation_heads)",
    )
    .fetch_one(&database.pool)
    .await
    .expect("count envelope rejection writes");
    assert_eq!(rejected_counts, (0, 0, 0, 0, 0));

    database
        .store
        .create_resource(create_request(
            "submission_valid_envelope",
            "request:validenv",
            b"prompt=valid-envelope",
            Revision::zero(),
            &["evt_valid.envelope"],
        ))
        .await
        .expect("contract-valid envelope commits");
    let envelope: (String, String) = sqlx::query_as(
        "SELECT room_id, actor_principal_id FROM durable_events WHERE event_id = 'evt_valid.envelope'",
    )
    .fetch_one(&database.pool)
    .await
    .expect("read valid durable envelope");
    assert_eq!(
        envelope,
        ("room_night_wire".to_string(), "prn_owner".to_string())
    );
}

#[tokio::test]
async fn malformed_or_wrong_entity_events_are_rejected_without_writes() {
    let database = test_store().await;

    let malformed = NewEvent::new(
        EventId::parse("evt_invalid.malformed").unwrap(),
        "submission.filing",
        r#"{"submission_id":"submission_rejected"}"#,
        "2026-01-01T00:00:01Z",
    );
    assert!(matches!(malformed, Err(MutationError::InvalidMutation(_))));

    let mut mismatched = create_request(
        "submission_rejected",
        "request:rejected",
        b"prompt=rejected",
        Revision::zero(),
        &["evt_invalid.binding"],
    );
    mismatched.events = vec![event(
        "evt_invalid.binding",
        "submission_different",
        "complete",
    )];
    let error = database
        .store
        .create_resource(mismatched)
        .await
        .expect_err("event entity must match the mutated resource");
    assert!(matches!(error, MutationError::InvalidMutation(_)));

    let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM resources), (SELECT COUNT(*) FROM resource_states), (SELECT COUNT(*) FROM durable_events), (SELECT COUNT(*) FROM idempotency_records), (SELECT COUNT(*) FROM room_mutation_heads)",
    )
    .fetch_one(&database.pool)
    .await
    .expect("count rejected mutation rows");
    assert_eq!(counts, (0, 0, 0, 0, 0));
}

#[tokio::test]
async fn invalid_json_objects_and_non_utc_timestamps_are_rejected_before_writes() {
    let database = test_store().await;

    assert!(matches!(
        NewEvent::new(
            EventId::parse("evt_invalid.payload").unwrap(),
            "submission.filing",
            "[]",
            "2026-01-01T00:00:01Z",
        ),
        Err(MutationError::InvalidMutation(_))
    ));
    assert!(matches!(
        NewEvent::new(
            EventId::parse("evt_invalid.timestamp").unwrap(),
            "submission.filing",
            serde_json::json!({
                "submission_id": "submission_invalid_timestamp",
                "step_id": "step_filing",
                "label": "File submission",
                "status": "complete",
            })
            .to_string(),
            "2026-01-01T01:00:01+01:00",
        ),
        Err(MutationError::InvalidMutation(_))
    ));
    let canonical_payload = serde_json::json!({
        "submission_id": "submission_invalid_separator",
        "step_id": "step_filing",
        "label": "File submission",
        "status": "complete",
    })
    .to_string();
    for (event_id, timestamp) in [
        ("evt_invalid.space_separator", "2026-01-01 00:00:01Z"),
        ("evt_invalid.lower_t", "2026-01-01t00:00:01Z"),
    ] {
        assert!(matches!(
            NewEvent::new(
                EventId::parse(event_id).unwrap(),
                "submission.filing",
                canonical_payload.clone(),
                timestamp,
            ),
            Err(MutationError::InvalidMutation(_))
        ));
    }

    let mut invalid_json = create_request(
        "submission_invalid_json",
        "request:badjson",
        b"prompt=invalid-json",
        Revision::zero(),
        &["evt_invalid.json"],
    );
    invalid_json.state_json = "{".to_string();
    assert!(matches!(
        database.store.create_resource(invalid_json).await,
        Err(MutationError::InvalidMutation(_))
    ));

    let mut non_object = create_request(
        "submission_array_json",
        "request:array01",
        b"prompt=array-json",
        Revision::zero(),
        &["evt_invalid.array"],
    );
    non_object.state_json = "[]".to_string();
    assert!(matches!(
        database.store.create_resource(non_object).await,
        Err(MutationError::InvalidMutation(_))
    ));

    let mut non_utc = create_request(
        "submission_non_utc",
        "request:nonutc1",
        b"prompt=non-utc",
        Revision::zero(),
        &["evt_invalid.nonutc"],
    );
    non_utc.occurred_at = "2026-01-01T01:00:01+01:00".to_string();
    assert!(matches!(
        database.store.create_resource(non_utc).await,
        Err(MutationError::InvalidMutation(_))
    ));

    let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM resources), (SELECT COUNT(*) FROM resource_states), (SELECT COUNT(*) FROM durable_events), (SELECT COUNT(*) FROM idempotency_records), (SELECT COUNT(*) FROM room_mutation_heads)",
    )
    .fetch_one(&database.pool)
    .await
    .expect("count invalid mutation rows");
    assert_eq!(counts, (0, 0, 0, 0, 0));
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
async fn unguarded_creates_advance_revision_while_stale_guarded_create_is_rejected() {
    let database = test_store().await;

    let mut first = create_request(
        "submission_unguarded_one",
        "request:unguard1",
        b"prompt=unguarded-one",
        Revision::zero(),
        &["evt_unguarded.0001"],
    );
    first.expected_room_revision = None;
    let first = database
        .store
        .create_resource(first)
        .await
        .expect("first unguarded create commits");
    assert_eq!(first.receipt().room_revision(), Revision::new(1).unwrap());

    let mut second = create_request(
        "submission_unguarded_two",
        "request:unguard2",
        b"prompt=unguarded-two",
        Revision::zero(),
        &["evt_unguarded.0002"],
    );
    second.expected_room_revision = None;
    let second = database
        .store
        .create_resource(second)
        .await
        .expect("sequential unguarded create commits");
    assert_eq!(second.receipt().room_revision(), Revision::new(2).unwrap());

    let stale = database
        .store
        .create_resource(create_request(
            "submission_guarded_stale",
            "request:guarded1",
            b"prompt=guarded-stale",
            Revision::zero(),
            &["evt_guarded.stale"],
        ))
        .await
        .expect_err("explicitly stale create guard is rejected");
    assert!(matches!(
        stale,
        MutationError::StaleRevision { expected, actual }
            if expected == Revision::zero() && actual == Revision::new(2).unwrap()
    ));

    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM resource_states), (SELECT COUNT(*) FROM durable_events), (SELECT COUNT(*) FROM idempotency_records)",
    )
    .fetch_one(&database.pool)
    .await
    .expect("count unguarded creates");
    assert_eq!(counts, (2, 2, 2));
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
            expected_room_revision: Some(Revision::zero()),
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"overwritten"}"#.to_string(),
            occurred_at: "2026-01-01T00:00:02Z".to_string(),
            events: vec![event(
                "evt_missing.0002",
                "submission_missing_room",
                "complete",
            )],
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
async fn authoritative_resource_scope_blocks_cross_room_mutation_and_mismatched_rows() {
    let database = test_store().await;
    sqlx::query("INSERT INTO principals (id, kind, display_name, created_at) VALUES ('prn_room_b_owner', 'human', 'Room B Owner', '2026-01-01T00:00:00Z')")
        .execute(&database.pool)
        .await
        .expect("seed room B owner");
    sqlx::query("INSERT INTO rooms (id, owner_principal_id, title, created_at) VALUES ('room_other', 'prn_room_b_owner', 'Other Room', '2026-01-01T00:00:00Z')")
        .execute(&database.pool)
        .await
        .expect("seed room B");

    database
        .store
        .create_resource(create_request(
            "submission_room_a",
            "request:rooma01",
            b"prompt=room-a",
            Revision::zero(),
            &["evt_room_a.0001"],
        ))
        .await
        .expect("seed room A resource");

    let cross_room = database
        .store
        .update_resource(UpdateResourceMutation {
            actor_principal_id: principal("prn_room_b_owner"),
            room_id: room("room_other"),
            resource_id: resource("submission_room_a"),
            expected_room_revision: Some(Revision::zero()),
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"cross-room"}"#.to_string(),
            occurred_at: "2026-01-01T00:00:02Z".to_string(),
            events: vec![event(
                "evt_cross_room.0001",
                "submission_room_a",
                "complete",
            )],
        })
        .await
        .expect_err("room B member cannot mutate room A resource");
    assert!(matches!(cross_room, MutationError::ActorNotRoomMember));

    let state = database
        .store
        .resource_state(&resource("submission_room_a"))
        .await
        .expect("read room A state")
        .expect("room A state exists");
    assert_eq!(state.state_json(), r#"{"status":"filed"}"#);
    assert_eq!(state.revision(), Revision::new(1).unwrap());
    assert_eq!(
        database
            .store
            .committed_events(&room("room_night_wire"), 0)
            .await
            .expect("room A events")
            .len(),
        1
    );
    assert!(
        database
            .store
            .committed_events(&room("room_other"), 0)
            .await
            .expect("room B events")
            .is_empty()
    );

    sqlx::query("INSERT INTO resources (id, owner_principal_id, room_id, created_at) VALUES ('res_scope_probe', NULL, 'room_night_wire', '2026-01-01T00:00:00Z')")
        .execute(&database.pool)
        .await
        .expect("seed authoritative room A scope");
    let mismatched_state = sqlx::query("INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at) VALUES ('res_scope_probe', 'room_other', 1, '{\"status\":\"bad-scope\"}', '2026-01-01T00:00:02Z')")
        .execute(&database.pool)
        .await;
    let mismatched_event = sqlx::query("INSERT INTO durable_events (event_id, room_id, room_sequence, event_type, entity_id, entity_revision, cause_kind, actor_principal_id, occurred_at, payload_json) VALUES ('evt_scope_probe', 'room_other', 1, 'submission.filing', 'res_scope_probe', 1, 'mutation', 'prn_room_b_owner', '2026-01-01T00:00:02Z', '{\"status\":\"bad-scope\"}')")
        .execute(&database.pool)
        .await;
    let mismatched_idempotency = sqlx::query("INSERT INTO idempotency_records (principal_id, room_id, operation, idempotency_key, request_fingerprint, resource_id, room_revision, entity_revision, first_event_sequence, last_event_sequence, created_at) VALUES ('prn_room_b_owner', 'room_other', 'scope_probe', 'scope001', zeroblob(32), 'res_scope_probe', 1, 1, 1, 1, '2026-01-01T00:00:02Z')")
        .execute(&database.pool)
        .await;
    assert!(
        mismatched_state.is_err(),
        "state scope must match resources"
    );
    assert!(
        mismatched_event.is_err(),
        "event scope must match resources"
    );
    assert!(
        mismatched_idempotency.is_err(),
        "idempotency scope must match resources"
    );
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
            expected_room_revision: Some(Revision::zero()),
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"overwritten"}"#.to_string(),
            occurred_at: "2026-01-01T00:00:02Z".to_string(),
            events: vec![event("evt_update.stale", "submission_update", "complete")],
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

#[tokio::test]
async fn concurrent_batches_serialize_and_loser_rolls_back_every_job() {
    let database = test_store().await;
    let left_store = database.store.clone();
    let right_store = database.store.clone();
    let left = vec![
        unguarded_create_request(
            "submission_batch_left",
            "batchleft:0001",
            b"batch-left-first",
            "evt_batchleft.0001",
        ),
        unguarded_create_request(
            "submission_batch_shared",
            "batchleft:0002",
            b"batch-left-shared",
            "evt_batchleft.0002",
        ),
    ];
    let right = vec![
        unguarded_create_request(
            "submission_batch_right",
            "batchright:0001",
            b"batch-right-first",
            "evt_batchright.0001",
        ),
        unguarded_create_request(
            "submission_batch_shared",
            "batchright:0002",
            b"batch-right-shared",
            "evt_batchright.0002",
        ),
    ];

    let (left_result, right_result) = tokio::join!(
        left_store.create_resources_atomically(left),
        right_store.create_resources_atomically(right)
    );
    assert_eq!(
        [&left_result, &right_result]
            .into_iter()
            .filter(|result| result.is_ok())
            .count(),
        1
    );
    assert_eq!(
        [&left_result, &right_result]
            .into_iter()
            .filter(|result| result.is_err())
            .count(),
        1
    );

    let room_id = room("room_night_wire");
    assert_eq!(
        database.store.room_revision(&room_id).await.unwrap(),
        Revision::new(2).unwrap()
    );
    assert_eq!(
        database
            .store
            .committed_events(&room_id, 0)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        database
            .store
            .resource_state(&resource("submission_batch_shared"))
            .await
            .unwrap()
            .is_some()
    );
    let left_exists = database
        .store
        .resource_state(&resource("submission_batch_left"))
        .await
        .unwrap()
        .is_some();
    let right_exists = database
        .store
        .resource_state(&resource("submission_batch_right"))
        .await
        .unwrap()
        .is_some();
    assert_ne!(left_exists, right_exists);
}

#[tokio::test]
async fn authorized_snapshot_binds_metadata_resources_and_watermark_under_concurrent_writes() {
    const WRITE_COUNT: usize = 64;
    let database = test_store().await;
    let writer_store = database.store.clone();
    let writer = tokio::spawn(async move {
        for index in 0..WRITE_COUNT {
            let resource_id = format!("snapshot_{index:03}");
            let mutation = CreateResourceMutation {
                actor_principal_id: principal("prn_owner"),
                operation: "snapshot.coherence".to_string(),
                idempotency_key: key(&format!("snapshot-key:{index:03}")),
                request_fingerprint: RequestFingerprint::from_bytes(
                    format!("snapshot={index}").as_bytes(),
                ),
                room_id: room("room_night_wire"),
                resource_id: resource(&resource_id),
                expected_room_revision: None,
                unmatchable_expected_room_revision: None,
                final_room_revision_json_pointer: Some("/room_revision".to_string()),
                state_json: serde_json::json!({"room_revision": 0}).to_string(),
                occurred_at: "2026-01-01T00:00:01Z".to_string(),
                events: vec![event(
                    &format!("evt_snapshot.{index:03}"),
                    &resource_id,
                    "complete",
                )],
            };
            writer_store
                .create_resource(mutation)
                .await
                .expect("concurrent snapshot writer");
            tokio::task::yield_now().await;
        }
    });

    loop {
        let snapshot = database
            .store
            .authorized_room_snapshot(&room("room_night_wire"), &principal("prn_owner"))
            .await
            .expect("consistent authorized snapshot");
        let maximum_resource_revision = snapshot
            .resources()
            .iter()
            .map(|resource| {
                serde_json::from_str::<serde_json::Value>(resource.state_json())
                    .expect("resource JSON")["room_revision"]
                    .as_u64()
                    .expect("bound room revision")
            })
            .max()
            .unwrap_or(0);
        assert_eq!(
            maximum_resource_revision,
            snapshot.metadata().revision().get(),
            "metadata and resources came from different SQLite snapshots"
        );
        assert_eq!(
            snapshot.metadata().last_event_sequence(),
            i64::try_from(maximum_resource_revision).expect("event watermark")
        );
        if writer.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    writer.await.expect("writer task");
}

#[tokio::test]
async fn staged_finalization_materializes_final_revision_in_every_linked_create() {
    let database = test_store().await;
    database
        .store
        .create_resource(create_request(
            "submission_staged",
            "request:staged01",
            b"prompt=staged",
            Revision::zero(),
            &["evt_staged.active"],
        ))
        .await
        .expect("create staged submission");

    let update = UpdateResourceMutation {
        actor_principal_id: principal("prn_owner"),
        room_id: room("room_night_wire"),
        resource_id: resource("submission_staged"),
        expected_room_revision: Some(Revision::new(1).unwrap()),
        final_room_revision_json_pointer: Some("/room_revision".to_string()),
        state_json: serde_json::json!({"status": "filed", "room_revision": 0}).to_string(),
        occurred_at: "2026-01-01T00:00:01Z".to_string(),
        events: vec![event(
            "evt_staged.complete",
            "submission_staged",
            "complete",
        )],
    };
    let mut first = unguarded_create_request(
        "submission_linked_first",
        "request:linked01",
        b"linked=first",
        "evt_linked.first",
    );
    first.final_room_revision_json_pointer = Some("/room_revision".to_string());
    first.state_json = serde_json::json!({"room_revision": 0}).to_string();
    let mut second = unguarded_create_request(
        "submission_linked_second",
        "request:linked02",
        b"linked=second",
        "evt_linked.second",
    );
    second.final_room_revision_json_pointer = Some("/room_revision".to_string());
    second.state_json = serde_json::json!({"room_revision": 0}).to_string();

    let final_revision = database
        .store
        .finalize_staged_resource_atomically(update, vec![first, second])
        .await
        .expect("finalize staged resource");
    assert_eq!(final_revision, Revision::new(4).unwrap());

    for resource_id in [
        "submission_staged",
        "submission_linked_first",
        "submission_linked_second",
    ] {
        let state = database
            .store
            .resource_state(&resource(resource_id))
            .await
            .expect("read resource state")
            .expect("resource exists");
        let state: serde_json::Value =
            serde_json::from_str(state.state_json()).expect("valid state JSON");
        assert_eq!(
            state["room_revision"], 4,
            "{resource_id} must bind the final transaction revision"
        );
    }
}
