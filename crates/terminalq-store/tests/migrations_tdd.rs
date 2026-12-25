use sqlx::Row;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::migrations::{MigrationError, inspect, migrate};
use terminalq_store::preferences::PreferenceStore;
use terminalq_store::tx::{
    AtomicMutationStore, CreateResourceMutation, NewEvent, UpdateResourceMutation,
};

const INITIAL_MIGRATION: &str = include_str!("../migrations/0001_initial.sql");
static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(1);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "terminalq-migrations-{}-{sequence}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temporary directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn connect(path: &Path, create: bool, read_only: bool) -> sqlx::SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(create)
        .read_only(read_only)
        .foreign_keys(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("connect test database")
}

async fn create_v1_database(path: &Path) -> sqlx::SqlitePool {
    let pool = connect(path, true, false).await;
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply version one schema");
    seed_committed_state(&pool).await;
    pool
}

async fn seed_committed_state(pool: &sqlx::SqlitePool) {
    sqlx::raw_sql(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner', 'human', 'Desk Owner', '2026-01-01T00:00:00Z'),
             ('bot_editor', 'bot', 'Editor', '2026-01-01T00:00:00Z');
         INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_wire', 'prn_owner', 'Night Wire', '2026-01-01T00:00:00Z');
         INSERT INTO room_members (room_id, principal_id, role)
             VALUES ('room_wire', 'bot_editor', 'member');
         INSERT INTO resources (id, owner_principal_id, room_id, created_at)
             VALUES ('res_brief', NULL, 'room_wire', '2026-01-01T00:00:00Z');
         INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence)
             VALUES ('room_wire', 7, 11);
         INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at)
             VALUES ('res_brief', 'room_wire', 4, '{\"status\":\"committed\"}', '2026-01-01T00:00:04Z');
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_committed', 'room_wire', 11, 'brief.committed', 'res_brief', 4,
             'mutation', 'bot_editor', '2026-01-01T00:00:04Z', '{\"revision\":4}'
         );
         INSERT INTO idempotency_records (
             principal_id, room_id, operation, idempotency_key, request_fingerprint,
             resource_id, room_revision, entity_revision, first_event_sequence,
             last_event_sequence, created_at
         ) VALUES (
             'bot_editor', 'room_wire', 'brief.commit', 'request-0001', zeroblob(32),
             'res_brief', 7, 4, 11, 11, '2026-01-01T00:00:04Z'
         );",
    )
    .execute(pool)
    .await
    .expect("seed committed state and history");
}

#[derive(Debug, PartialEq, Eq)]
struct CommittedSnapshot {
    owner_principal_id: String,
    owner_role: String,
    editor_role: String,
    member_count: i64,
    room_revision: i64,
    resource_revision: i64,
    state_json: String,
    event_sequence: i64,
    idempotency_principal_id: String,
    idempotency_operation: String,
    idempotency_key: String,
    request_fingerprint: Vec<u8>,
    idempotency_room_revision: i64,
    idempotency_entity_revision: i64,
    first_event_sequence: i64,
    last_event_sequence: i64,
}

async fn committed_snapshot(pool: &sqlx::SqlitePool) -> CommittedSnapshot {
    let row = sqlx::query(
        "SELECT rooms.owner_principal_id,
                owner_membership.role AS owner_role,
                editor_membership.role AS editor_role,
                (SELECT COUNT(*) FROM room_members WHERE room_id = rooms.id) AS member_count,
                room_mutation_heads.revision AS room_revision,
                resource_states.revision AS resource_revision,
                resource_states.state_json,
                durable_events.room_sequence AS event_sequence,
                idempotency_records.principal_id AS idempotency_principal_id,
                idempotency_records.operation AS idempotency_operation,
                idempotency_records.idempotency_key,
                idempotency_records.request_fingerprint,
                idempotency_records.room_revision AS idempotency_room_revision,
                idempotency_records.entity_revision AS idempotency_entity_revision,
                idempotency_records.first_event_sequence,
                idempotency_records.last_event_sequence
         FROM rooms
         JOIN room_members AS owner_membership
           ON owner_membership.room_id = rooms.id
          AND owner_membership.principal_id = rooms.owner_principal_id
         JOIN room_members AS editor_membership
           ON editor_membership.room_id = rooms.id
          AND editor_membership.principal_id = 'bot_editor'
         JOIN room_mutation_heads ON room_mutation_heads.room_id = rooms.id
         JOIN resource_states ON resource_states.room_id = rooms.id
         JOIN durable_events ON durable_events.room_id = rooms.id
         JOIN idempotency_records
           ON idempotency_records.room_id = rooms.id
          AND idempotency_records.resource_id = resource_states.resource_id
         WHERE rooms.id = 'room_wire'",
    )
    .fetch_one(pool)
    .await
    .expect("read committed snapshot");
    CommittedSnapshot {
        owner_principal_id: row.get("owner_principal_id"),
        owner_role: row.get("owner_role"),
        editor_role: row.get("editor_role"),
        member_count: row.get("member_count"),
        room_revision: row.get("room_revision"),
        resource_revision: row.get("resource_revision"),
        state_json: row.get("state_json"),
        event_sequence: row.get("event_sequence"),
        idempotency_principal_id: row.get("idempotency_principal_id"),
        idempotency_operation: row.get("idempotency_operation"),
        idempotency_key: row.get("idempotency_key"),
        request_fingerprint: row.get("request_fingerprint"),
        idempotency_room_revision: row.get("idempotency_room_revision"),
        idempotency_entity_revision: row.get("idempotency_entity_revision"),
        first_event_sequence: row.get("first_event_sequence"),
        last_event_sequence: row.get("last_event_sequence"),
    }
}

fn assert_ownership_membership_and_idempotency(snapshot: &CommittedSnapshot) {
    assert_eq!(snapshot.owner_principal_id, "prn_owner");
    assert_eq!(snapshot.owner_role, "owner");
    assert_eq!(snapshot.editor_role, "member");
    assert_eq!(snapshot.member_count, 2);
    assert_eq!(snapshot.idempotency_principal_id, "bot_editor");
    assert_eq!(snapshot.idempotency_operation, "brief.commit");
    assert_eq!(snapshot.idempotency_key, "request-0001");
    assert_eq!(snapshot.request_fingerprint, vec![0; 32]);
    assert_eq!(snapshot.idempotency_room_revision, 7);
    assert_eq!(snapshot.idempotency_entity_revision, 4);
    assert_eq!(snapshot.first_event_sequence, 11);
    assert_eq!(snapshot.last_event_sequence, 11);
}

#[tokio::test]
async fn preference_store_rejects_an_incomplete_application_migration_ledger() {
    let directory = TestDirectory::new();
    let path = directory.path().join("store.sqlite3");
    let pool = connect(&path, true, false).await;
    migrate(&pool).await.expect("initialize versioned store");
    sqlx::raw_sql(
        "DROP TABLE terminalq_schema_migrations;
         CREATE TABLE terminalq_schema_migrations (
             version INTEGER NOT NULL PRIMARY KEY,
             name TEXT NOT NULL,
             checksum BLOB NOT NULL
         );",
    )
    .execute(&pool)
    .await
    .expect("replace migration ledger with an incomplete marker");

    assert!(
        PreferenceStore::new(pool).initialize().await.is_err(),
        "ledger table presence alone must not bypass schema and history validation"
    );
}

#[tokio::test]
async fn store_initialization_refuses_unbacked_compatible_upgrade() {
    let directory = TestDirectory::new();
    let path = directory.path().join("store.sqlite3");
    let pool = create_v1_database(&path).await;
    let before = committed_snapshot(&pool).await;
    assert_ownership_membership_and_idempotency(&before);

    let error = AtomicMutationStore::new(pool.clone())
        .initialize()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("backup") || error.contains("recovery"),
        "unexpected initialization error: {error}"
    );

    assert_eq!(inspect(&pool).await.unwrap().version, 1);
    assert_eq!(committed_snapshot(&pool).await, before);
}

#[tokio::test]
async fn upgrades_supported_v1_without_losing_state_ownership_revisions_or_events() {
    let directory = TestDirectory::new();
    let path = directory.path().join("store.sqlite3");
    let pool = create_v1_database(&path).await;
    let before = committed_snapshot(&pool).await;
    assert_ownership_membership_and_idempotency(&before);

    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    let report = migrate(&pool).await.expect("upgrade supported database");

    assert_eq!(report.from_version, 1);
    assert_eq!(report.to_version, terminalq_store::STORE_SCHEMA_VERSION);
    assert_eq!(
        report.applied_versions,
        (2..=terminalq_store::STORE_SCHEMA_VERSION).collect::<Vec<_>>()
    );
    assert_eq!(committed_snapshot(&pool).await, before);
    assert_eq!(
        inspect(&pool)
            .await
            .expect("inspect upgraded schema")
            .version,
        terminalq_store::STORE_SCHEMA_VERSION
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM terminalq_schema_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        i64::from(terminalq_store::STORE_SCHEMA_VERSION)
    );
}

#[tokio::test]
async fn fresh_database_applies_all_versions_and_repeated_migration_is_a_noop() {
    let directory = TestDirectory::new();
    let path = directory.path().join("store.sqlite3");
    let pool = connect(&path, true, false).await;

    let first = migrate(&pool).await.expect("initialize fresh database");
    assert_eq!(first.from_version, 0);
    assert_eq!(first.to_version, terminalq_store::STORE_SCHEMA_VERSION);
    assert_eq!(
        first.applied_versions,
        (1..=terminalq_store::STORE_SCHEMA_VERSION).collect::<Vec<_>>()
    );

    let second = migrate(&pool).await.expect("repeat migration");
    assert_eq!(second.from_version, terminalq_store::STORE_SCHEMA_VERSION);
    assert!(second.applied_versions.is_empty());
}

#[tokio::test]
async fn failed_fresh_initialization_rolls_back_and_retry_succeeds() {
    let directory = TestDirectory::new();
    let template_path = directory.path().join("migration-template.sqlite3");
    let template = connect(&template_path, true, false).await;
    migrate(&template)
        .await
        .expect("measure the complete application migration footprint");
    let required_pages: i64 = sqlx::query_scalar("PRAGMA page_count")
        .fetch_one(&template)
        .await
        .unwrap();
    template.close().await;
    let failure_limit = required_pages
        .checked_sub(1)
        .expect("application schema requires more than one page");

    let path = directory.path().join("store.sqlite3");
    let pool = connect(&path, true, false).await;
    let limited: i64 = sqlx::query_scalar(&format!("PRAGMA max_page_count = {failure_limit}"))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(limited, failure_limit);

    let store = PreferenceStore::new(pool.clone());
    store
        .initialize()
        .await
        .expect_err("the injected page limit must interrupt fresh initialization");

    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_schema
             WHERE sql IS NOT NULL
               AND name NOT LIKE 'sqlite_%'
               AND name <> '_sqlx_migrations'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        0,
        "a failed fresh initialization must leave no partial schema or ledger"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );

    let restored_limit: i64 = sqlx::query_scalar("PRAGMA max_page_count = 1073741823")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(restored_limit > required_pages);
    store
        .initialize()
        .await
        .expect("retry after a failed fresh initialization");
    assert_eq!(
        inspect(&pool).await.unwrap().version,
        terminalq_store::STORE_SCHEMA_VERSION
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM terminalq_schema_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        i64::from(terminalq_store::STORE_SCHEMA_VERSION)
    );
}

#[tokio::test]
async fn concurrent_fresh_initializers_converge_on_one_complete_schema() {
    let directory = TestDirectory::new();
    let path = directory.path().join("store.sqlite3");
    let options = SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true)
        .foreign_keys(true)
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await
        .expect("connect concurrent initialization pool");
    let first = PreferenceStore::new(pool.clone());
    let second = PreferenceStore::new(pool.clone());
    let third = PreferenceStore::new(pool.clone());
    let fourth = PreferenceStore::new(pool.clone());

    let results = tokio::join!(
        first.initialize(),
        second.initialize(),
        third.initialize(),
        fourth.initialize()
    );
    for result in [results.0, results.1, results.2, results.3] {
        result.expect("concurrent fresh initializer must recover cleanly");
    }

    assert_eq!(
        inspect(&pool).await.unwrap().version,
        terminalq_store::STORE_SCHEMA_VERSION
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM terminalq_schema_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        i64::from(terminalq_store::STORE_SCHEMA_VERSION)
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&pool)
            .await
            .unwrap(),
        i64::from(terminalq_store::STORE_SCHEMA_VERSION)
    );
}

#[tokio::test]
async fn sqlite_prefix_lookalikes_are_not_hidden_from_schema_validation() {
    let directory = TestDirectory::new();
    let path = directory.path().join("sqlite-lookalike.sqlite3");
    let pool = connect(&path, true, false).await;
    sqlx::raw_sql(
        "CREATE TABLE sqliteArchive (value TEXT NOT NULL);\
         INSERT INTO sqliteArchive VALUES ('keep-me');",
    )
    .execute(&pool)
    .await
    .unwrap();

    assert!(matches!(
        migrate(&pool).await,
        Err(MigrationError::IncompatibleSchema { .. })
    ));
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT value FROM sqliteArchive")
            .fetch_one(&pool)
            .await
            .unwrap(),
        "keep-me"
    );
}

#[tokio::test]
async fn rejects_unknown_or_future_schemas_without_destructive_initialization() {
    let directory = TestDirectory::new();
    let unknown_path = directory.path().join("unknown.sqlite3");
    let unknown = connect(&unknown_path, true, false).await;
    sqlx::raw_sql(
        "CREATE TABLE sentinel (value TEXT NOT NULL); INSERT INTO sentinel VALUES ('keep-me');",
    )
    .execute(&unknown)
    .await
    .unwrap();

    assert!(matches!(
        migrate(&unknown).await,
        Err(MigrationError::IncompatibleSchema { .. })
    ));
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT value FROM sentinel")
            .fetch_one(&unknown)
            .await
            .unwrap(),
        "keep-me"
    );

    let future_path = directory.path().join("future.sqlite3");
    let future = create_v1_database(&future_path).await;
    sqlx::query("PRAGMA user_version = 99")
        .execute(&future)
        .await
        .unwrap();
    let before = committed_snapshot(&future).await;
    assert_ownership_membership_and_idempotency(&before);
    assert!(matches!(
        migrate(&future).await,
        Err(MigrationError::IncompatibleSchema { .. })
    ));
    assert_eq!(committed_snapshot(&future).await, before);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&future)
            .await
            .unwrap(),
        99
    );
}

#[tokio::test]
async fn failed_upgrade_rolls_back_after_migration_sql_begins() {
    let directory = TestDirectory::new();
    let path = directory.path().join("store.sqlite3");
    let writable = create_v1_database(&path).await;
    let before = committed_snapshot(&writable).await;
    assert_ownership_membership_and_idempotency(&before);

    sqlx::query("VACUUM")
        .execute(&writable)
        .await
        .expect("remove free pages before injecting allocation failure");
    let page_count: i64 = sqlx::query_scalar("PRAGMA page_count")
        .fetch_one(&writable)
        .await
        .unwrap();
    let max_page_count: i64 = sqlx::query_scalar(&format!("PRAGMA max_page_count = {page_count}"))
        .fetch_one(&writable)
        .await
        .unwrap();
    assert_eq!(max_page_count, page_count);

    let error = migrate(&writable).await.unwrap_err();
    assert!(
        matches!(error, MigrationError::MigrationFailed { version: 2, .. }),
        "failure must occur after BEGIN IMMEDIATE while applying migration SQL: {error}"
    );
    writable.close().await;

    let reopened = connect(&path, false, false).await;
    assert_eq!(committed_snapshot(&reopened).await, before);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&reopened)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_schema
             WHERE type = 'table' AND name = 'terminalq_schema_migrations'"
        )
        .fetch_one(&reopened)
        .await
        .unwrap(),
        0,
        "migration SQL and ledger must roll back together"
    );
    assert_eq!(inspect(&reopened).await.unwrap().version, 1);
}

#[tokio::test]
async fn supported_upgrade_accepts_legitimate_create_then_update_history() {
    let directory = TestDirectory::new();
    let path = directory.path().join("create-update-v1.sqlite3");
    let pool = connect(&path, true, false).await;
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply version one schema");
    sqlx::raw_sql(
        "INSERT INTO principals (id, kind, display_name, created_at)
             VALUES ('prn_owner', 'human', 'Desk Owner', '2026-01-01T00:00:00Z');
         INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_wire', 'prn_owner', 'Night Wire', '2026-01-01T00:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed owner and room");

    let owner = PrincipalId::parse("prn_owner").unwrap();
    let room = RoomId::parse("room_wire").unwrap();
    let resource = ResourceId::parse("res_brief").unwrap();
    let store = AtomicMutationStore::new(pool.clone());
    let created = store
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner.clone(),
            operation: "submission_create".to_string(),
            idempotency_key: IdempotencyKey::parse("request-0001").unwrap(),
            request_fingerprint: RequestFingerprint::from_bytes(b"create-update"),
            room_id: room.clone(),
            resource_id: resource.clone(),
            expected_room_revision: Some(Revision::zero()),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"filed"}"#.to_string(),
            occurred_at: "2026-01-01T00:00:01Z".to_string(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_create.0001").unwrap(),
                    "submission.filing",
                    serde_json::json!({
                        "submission_id": "res_brief",
                        "step_id": "step_filing",
                        "label": "File submission",
                        "status": "active"
                    })
                    .to_string(),
                    "2026-01-01T00:00:01Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("create resource before upgrade");
    assert_eq!(created.receipt().room_revision(), Revision::new(1).unwrap());
    assert_eq!(
        created.receipt().entity_revision(),
        Revision::new(1).unwrap()
    );

    let updated = store
        .update_resource(UpdateResourceMutation {
            actor_principal_id: owner,
            room_id: room,
            resource_id: resource,
            expected_room_revision: Some(Revision::new(1).unwrap()),
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"complete"}"#.to_string(),
            occurred_at: "2026-01-01T00:00:02Z".to_string(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_update.0001").unwrap(),
                    "submission.filing",
                    serde_json::json!({
                        "submission_id": "res_brief",
                        "step_id": "step_filing",
                        "label": "File submission",
                        "status": "complete"
                    })
                    .to_string(),
                    "2026-01-01T00:00:02Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("update resource before upgrade");
    assert_eq!(updated.room_revision(), Revision::new(2).unwrap());
    assert_eq!(updated.entity_revision(), Revision::new(2).unwrap());
    let history: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT revision FROM resource_states WHERE resource_id = 'res_brief'),
                (SELECT revision FROM room_mutation_heads WHERE room_id = 'room_wire'),
                (SELECT MAX(entity_revision) FROM durable_events WHERE room_id = 'room_wire'),
                (SELECT COUNT(*) FROM idempotency_records WHERE room_id = 'room_wire')",
    )
    .fetch_one(&pool)
    .await
    .expect("read create+update history");
    assert_eq!(history, (2, 2, 2, 1));

    let report = migrate(&pool).await.expect("upgrade with update history");
    assert_eq!(report.from_version, 1);
    assert_eq!(report.to_version, terminalq_store::STORE_SCHEMA_VERSION);
    assert_eq!(
        report.applied_versions,
        (2..=terminalq_store::STORE_SCHEMA_VERSION).collect::<Vec<_>>()
    );
    assert_eq!(
        inspect(&pool)
            .await
            .expect("inspect upgraded store")
            .version,
        terminalq_store::STORE_SCHEMA_VERSION
    );
    let floor: i64 = sqlx::query_scalar(
        "SELECT first_retained_sequence FROM durable_event_retention_floors
         WHERE room_id = 'room_wire'",
    )
    .fetch_one(&pool)
    .await
    .expect("read registered retention floor");
    assert_eq!(floor, 1);
    assert_eq!(
        sqlx::query_as::<_, (String, i64)>(
            "SELECT state_json, revision FROM resource_states WHERE resource_id = 'res_brief'",
        )
        .fetch_one(&pool)
        .await
        .expect("read preserved update state"),
        (r#"{"status":"complete"}"#.to_string(), 2)
    );
}

#[tokio::test]
async fn preference_store_open_initializes_without_synthetic_sqlx_migrations_table() {
    let directory = TestDirectory::new();
    let path = directory.path().join("fresh-preferences.sqlite3");

    let store = PreferenceStore::open(&path)
        .await
        .expect("open and initialize fresh preference store");
    assert_eq!(
        inspect(store.pool())
            .await
            .expect("inspect fresh preference store")
            .version,
        terminalq_store::STORE_SCHEMA_VERSION
    );
    let has_sqlx_table: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE name = '_sqlx_migrations'")
            .fetch_one(store.pool())
            .await
            .expect("check sqlite_schema for _sqlx_migrations");
    assert_eq!(
        has_sqlx_table, 0,
        "PreferenceStore::open must use migrate() without creating a synthetic _sqlx_migrations table"
    );
    store.close().await;
}
