use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_cli::backup::{create_verified_backup, restore_verified_backup, verify_backup};
use terminalq_store::migrations::{inspect, migrate};

const INITIAL_MIGRATION: &str = include_str!("../../terminalq-store/migrations/0001_initial.sql");
static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(1);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "terminalq-backup-{}-{sequence}",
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

async fn connect(path: &Path, create: bool) -> sqlx::SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(create)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("connect database")
}

async fn seed_v1(path: &Path) -> sqlx::SqlitePool {
    let pool = connect(path, true).await;
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&pool)
        .await
        .expect("apply version one schema");
    sqlx::raw_sql(
        "INSERT INTO principals (id, kind, display_name, created_at)
             VALUES ('prn_owner', 'human', 'Desk Owner', '2026-01-01T00:00:00Z');
         INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_wire', 'prn_owner', 'Night Wire', '2026-01-01T00:00:00Z');
         INSERT INTO resources (id, owner_principal_id, room_id, created_at)
             VALUES ('res_brief', NULL, 'room_wire', '2026-01-01T00:00:00Z');
         INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence)
             VALUES ('room_wire', 3, 5);
         INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at)
             VALUES ('res_brief', 'room_wire', 3, '{\"status\":\"before-upgrade\"}', '2026-01-01T00:00:03Z');
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_before', 'room_wire', 5, 'brief.updated', 'res_brief', 3,
             'mutation', 'prn_owner', '2026-01-01T00:00:03Z', '{\"status\":\"before-upgrade\"}'
         );
         INSERT INTO idempotency_records (
             principal_id, room_id, operation, idempotency_key, request_fingerprint,
             resource_id, room_revision, entity_revision, first_event_sequence,
             last_event_sequence, created_at
         ) VALUES (
             'prn_owner', 'room_wire', 'brief.update', 'request-0001', zeroblob(32),
             'res_brief', 3, 3, 5, 5, '2026-01-01T00:00:03Z'
         );",
    )
    .execute(&pool)
    .await
    .expect("seed committed state");
    pool
}

async fn state_and_history(pool: &sqlx::SqlitePool) -> (String, i64, i64, String) {
    sqlx::query_as(
        "SELECT resource_states.state_json, resource_states.revision,
                durable_events.room_sequence, durable_events.payload_json
         FROM resource_states
         JOIN durable_events ON durable_events.entity_id = resource_states.resource_id
         WHERE resource_states.resource_id = 'res_brief'",
    )
    .fetch_one(pool)
    .await
    .expect("read state and history")
}

#[tokio::test]
async fn verified_pre_upgrade_backup_restores_committed_state_and_history() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let backup_path = directory.path().join("store-v1.backup.sqlite3");
    let original = seed_v1(&store_path).await;
    let expected = state_and_history(&original).await;

    // Keep a connection open so backup must include committed WAL state rather than copying one file.
    let backup = create_verified_backup(&store_path, &backup_path)
        .await
        .expect("create verified online backup");
    assert_eq!(backup.schema_version, 1);
    assert_eq!(backup.sha256.len(), 64);
    assert!(backup.bytes > 0);
    assert_eq!(verify_backup(&backup_path).await.unwrap(), backup);
    original.close().await;

    let upgraded = connect(&store_path, false).await;
    migrate(&upgraded)
        .await
        .expect("upgrade source after backup");
    sqlx::raw_sql(
        "UPDATE resource_states
             SET state_json = '{\"status\":\"after-upgrade\"}', revision = 4,
                 updated_at = '2026-01-01T00:00:04Z';
         UPDATE room_mutation_heads SET revision = 4, last_event_sequence = 6;
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_after', 'room_wire', 6, 'brief.updated', 'res_brief', 4,
             'mutation', 'prn_owner', '2026-01-01T00:00:04Z', '{\"status\":\"after-upgrade\"}'
         );",
    )
    .execute(&upgraded)
    .await
    .unwrap();
    upgraded.close().await;

    let restored = restore_verified_backup(&backup_path, &store_path)
        .await
        .expect("restore verified pre-upgrade backup");
    assert_eq!(restored.sha256, backup.sha256);
    assert_eq!(restored.schema_version, 1);

    let recovered = connect(&store_path, false).await;
    assert_eq!(state_and_history(&recovered).await, expected);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM durable_events")
            .fetch_one(&recovered)
            .await
            .unwrap(),
        1
    );
    migrate(&recovered).await.expect("upgrade restored backup");
    assert_eq!(inspect(&recovered).await.unwrap().version, 2);
    assert_eq!(state_and_history(&recovered).await, expected);
}

#[tokio::test]
async fn corrupt_or_unverified_backup_never_replaces_the_existing_store() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let corrupt_path = directory.path().join("corrupt.backup.sqlite3");
    let current = seed_v1(&store_path).await;
    let expected = state_and_history(&current).await;
    current.close().await;
    std::fs::write(&corrupt_path, b"not a sqlite backup").expect("write corrupt backup");

    assert!(
        restore_verified_backup(&corrupt_path, &store_path)
            .await
            .is_err()
    );

    let unchanged = connect(&store_path, false).await;
    assert_eq!(state_and_history(&unchanged).await, expected);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&unchanged)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn backup_destination_must_be_new_and_backup_source_must_be_supported() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let backup_path = directory.path().join("existing.backup.sqlite3");
    let source = seed_v1(&store_path).await;
    source.close().await;
    std::fs::write(&backup_path, b"do not replace").unwrap();

    assert!(
        create_verified_backup(&store_path, &backup_path)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&backup_path).unwrap(), b"do not replace");

    let unsupported_path = directory.path().join("unsupported.sqlite3");
    let unsupported = connect(&unsupported_path, true).await;
    sqlx::query("CREATE TABLE other (id INTEGER PRIMARY KEY)")
        .execute(&unsupported)
        .await
        .unwrap();
    unsupported.close().await;
    let new_backup = directory.path().join("unsupported.backup.sqlite3");
    assert!(
        create_verified_backup(&unsupported_path, &new_backup)
            .await
            .is_err()
    );
    assert!(!new_backup.exists());
}
