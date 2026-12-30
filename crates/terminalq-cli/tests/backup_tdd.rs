use sha2::{Digest, Sha256};
use sqlx::Row;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_cli::backup::{
    BackupError, BackupOutcome, StoreInitializationError, create_verified_backup,
    initialize_application_store, initialize_application_store_for_runtime, open_coordinated_pool,
    restore_verified_backup, verify_backup,
};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::migrations::{inspect, migrate};
use terminalq_store::tx::{
    AtomicMutationStore, CreateResourceMutation, NewEvent, UpdateResourceMutation,
};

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

async fn connect_read_only(path: &Path) -> sqlx::SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .read_only(true)
        .foreign_keys(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("connect read-only database")
}

fn sha256(path: &Path) -> String {
    let mut file = std::fs::File::open(path).expect("open artifact for digest");
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = file.read(&mut buffer).expect("hash artifact");
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    format!("{:x}", hasher.finalize())
}

fn recovery_artifacts(directory: &Path, destination: &Path) -> Vec<PathBuf> {
    let prefix = format!(
        ".{}.recovery-",
        destination
            .file_name()
            .expect("destination file name")
            .to_string_lossy()
    );
    std::fs::read_dir(directory)
        .expect("read test directory")
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&prefix)
                .then(|| entry.path())
        })
        .collect()
}

fn restore_workspace_has_file(directory: &Path, destination: &Path, file: &str) -> bool {
    let prefix = format!(
        ".{}.restore-",
        destination
            .file_name()
            .expect("destination file name")
            .to_string_lossy()
    );
    std::fs::read_dir(directory)
        .expect("read test directory")
        .flatten()
        .any(|entry| {
            entry.file_name().to_string_lossy().starts_with(&prefix)
                && entry.path().join(file).is_file()
        })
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
             VALUES ('room_wire', 3, 1);
         INSERT INTO resource_states (resource_id, room_id, revision, state_json, updated_at)
             VALUES ('res_brief', 'room_wire', 3, '{\"status\":\"before-upgrade\"}', '2026-01-01T00:00:03Z');
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_before', 'room_wire', 1, 'brief.updated', 'res_brief', 3,
             'mutation', 'prn_owner', '2026-01-01T00:00:03Z', '{\"status\":\"before-upgrade\"}'
         );
         INSERT INTO idempotency_records (
             principal_id, room_id, operation, idempotency_key, request_fingerprint,
             resource_id, room_revision, entity_revision, first_event_sequence,
             last_event_sequence, created_at
         ) VALUES (
             'prn_owner', 'room_wire', 'brief.update', 'request-0001', zeroblob(32),
             'res_brief', 3, 3, 1, 1, '2026-01-01T00:00:03Z'
         );",
    )
    .execute(&pool)
    .await
    .expect("seed committed state");
    pool
}

#[derive(Debug, PartialEq, Eq)]
struct RecoverySnapshot {
    owner_principal_id: String,
    owner_role: String,
    member_count: i64,
    state_json: String,
    resource_revision: i64,
    event_sequence: i64,
    event_payload_json: String,
    idempotency_principal_id: String,
    idempotency_operation: String,
    idempotency_key: String,
    request_fingerprint: Vec<u8>,
    idempotency_room_revision: i64,
    idempotency_entity_revision: i64,
    first_event_sequence: i64,
    last_event_sequence: i64,
}

async fn recovery_snapshot(pool: &sqlx::SqlitePool) -> RecoverySnapshot {
    let row = sqlx::query(
        "SELECT rooms.owner_principal_id,
                owner_membership.role AS owner_role,
                (SELECT COUNT(*) FROM room_members WHERE room_id = rooms.id) AS member_count,
                resource_states.state_json,
                resource_states.revision AS resource_revision,
                durable_events.room_sequence AS event_sequence,
                durable_events.payload_json AS event_payload_json,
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
         JOIN resource_states ON resource_states.room_id = rooms.id
         JOIN durable_events ON durable_events.entity_id = resource_states.resource_id
         JOIN idempotency_records
           ON idempotency_records.room_id = rooms.id
          AND idempotency_records.resource_id = resource_states.resource_id
         WHERE resource_states.resource_id = 'res_brief'
         ORDER BY idempotency_records.idempotency_key
         LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("read recovery snapshot");
    RecoverySnapshot {
        owner_principal_id: row.get("owner_principal_id"),
        owner_role: row.get("owner_role"),
        member_count: row.get("member_count"),
        state_json: row.get("state_json"),
        resource_revision: row.get("resource_revision"),
        event_sequence: row.get("event_sequence"),
        event_payload_json: row.get("event_payload_json"),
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

fn assert_ownership_membership_and_idempotency(snapshot: &RecoverySnapshot) {
    assert_eq!(snapshot.owner_principal_id, "prn_owner");
    assert_eq!(snapshot.owner_role, "owner");
    assert_eq!(snapshot.member_count, 1);
    assert_eq!(snapshot.idempotency_principal_id, "prn_owner");
    assert_eq!(snapshot.idempotency_operation, "brief.update");
    assert_eq!(snapshot.idempotency_key, "request-0001");
    assert_eq!(snapshot.request_fingerprint, vec![0; 32]);
    assert_eq!(snapshot.idempotency_room_revision, 3);
    assert_eq!(snapshot.idempotency_entity_revision, 3);
    assert_eq!(snapshot.first_event_sequence, 1);
    assert_eq!(snapshot.last_event_sequence, 1);
}

#[tokio::test]
async fn application_upgrade_retains_verified_pre_upgrade_recovery() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let source = seed_v1(&store_path).await;
    let before = recovery_snapshot(&source).await;
    assert_ownership_membership_and_idempotency(&before);
    source.close().await;

    let initialization = initialize_application_store(&store_path)
        .await
        .expect("application initialization must back up before upgrading");
    assert_eq!(initialization.migration.from_version, 1);
    assert_eq!(initialization.migration.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(
        initialization.migration.applied_versions,
        (2..=STORE_SCHEMA_VERSION).collect::<Vec<_>>()
    );
    let recovery = initialization
        .recovery_backup
        .expect("supported upgrade must retain a recovery artifact");
    assert_eq!(recovery.schema_version, 1);
    assert_eq!(recovery.outcome, BackupOutcome::VerifiedDurable);
    assert_eq!(verify_backup(&recovery.path).await.unwrap(), recovery);

    let retained = connect_read_only(&recovery.path).await;
    assert_eq!(recovery_snapshot(&retained).await, before);
    retained.close().await;

    let upgraded = connect_read_only(&store_path).await;
    assert_eq!(
        inspect(&upgraded).await.unwrap().version,
        STORE_SCHEMA_VERSION
    );
    assert_eq!(recovery_snapshot(&upgraded).await, before);
}

#[tokio::test]
async fn failed_application_upgrade_restores_the_retained_recovery_backup() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let source = seed_v1(&store_path).await;
    let before = recovery_snapshot(&source).await;
    assert_ownership_membership_and_idempotency(&before);

    let journal: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&source)
        .await
        .expect("materialize source before startup");
    assert_eq!(journal, "delete");
    source.close().await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&store_path).unwrap().permissions();
        permissions.set_mode(0o400);
        std::fs::set_permissions(&store_path, permissions)
            .expect("make migration writes fail after backup remains readable");
    }

    let error = initialize_application_store(&store_path).await.unwrap_err();
    let (migration, recovery, restore) = match error {
        StoreInitializationError::MigrationRecovered {
            migration,
            recovery_backup,
            restore,
        } => (migration, recovery_backup, restore),
        other => panic!("expected migration recovery, got {other}"),
    };
    assert!(matches!(
        migration,
        terminalq_store::migrations::MigrationError::MigrationFailed { version: 2, .. }
    ));
    assert!(recovery.path.is_file());
    assert_eq!(verify_backup(&recovery.path).await.unwrap(), recovery);
    assert_eq!(restore.restored.schema_version, 1);

    let reopened = connect_read_only(&store_path).await;
    assert_eq!(inspect(&reopened).await.unwrap().version, 1);
    assert_eq!(recovery_snapshot(&reopened).await, before);
}

#[tokio::test]
async fn older_verified_backup_is_refused_without_losing_post_upgrade_work() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let backup_path = directory.path().join("store-v1.backup.sqlite3");
    let original = seed_v1(&store_path).await;
    let expected = recovery_snapshot(&original).await;
    assert_ownership_membership_and_idempotency(&expected);

    // Keep a connection open so backup must include committed WAL state rather than copying one file.
    let backup = create_verified_backup(&store_path, &backup_path)
        .await
        .expect("create verified online backup");
    assert_eq!(backup.schema_version, 1);
    assert_eq!(backup.outcome, BackupOutcome::VerifiedDurable);
    assert_eq!(backup.sha256.len(), 64);
    assert!(backup.bytes > 0);
    assert_eq!(verify_backup(&backup_path).await.unwrap(), backup);
    let artifact = connect_read_only(&backup_path).await;
    assert_eq!(recovery_snapshot(&artifact).await, expected);
    artifact.close().await;
    original.close().await;

    let upgraded = connect(&store_path, false).await;
    migrate(&upgraded)
        .await
        .expect("upgrade source after backup");
    sqlx::raw_sql(
        "UPDATE resource_states
             SET state_json = '{\"status\":\"after-upgrade\"}', revision = 4,
                 updated_at = '2026-01-01T00:00:04Z';
         UPDATE room_mutation_heads SET revision = 4, last_event_sequence = 2;
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_after', 'room_wire', 2, 'brief.updated', 'res_brief', 4,
             'mutation', 'prn_owner', '2026-01-01T00:00:04Z', '{\"status\":\"after-upgrade\"}'
         );
         INSERT INTO idempotency_records (
             principal_id, room_id, operation, idempotency_key, request_fingerprint,
             resource_id, room_revision, entity_revision, first_event_sequence,
             last_event_sequence, created_at
         ) VALUES (
             'prn_owner', 'room_wire', 'brief.update', 'request-0002', zeroblob(32),
             'res_brief', 4, 4, 2, 2, '2026-01-01T00:00:04Z'
         );",
    )
    .execute(&upgraded)
    .await
    .unwrap();
    upgraded.close().await;

    let error = restore_verified_backup(&backup_path, &backup.sha256, &store_path)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("older") || error.contains("downgrade"),
        "unexpected error: {error}"
    );

    let unchanged = connect(&store_path, false).await;
    assert_eq!(
        inspect(&unchanged).await.unwrap().version,
        STORE_SCHEMA_VERSION
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'",
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        "{\"status\":\"after-upgrade\"}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM durable_events")
            .fetch_one(&unchanged)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM idempotency_records
             WHERE idempotency_key = 'request-0002'
               AND room_revision = 4
               AND entity_revision = 4
               AND first_event_sequence = 2
               AND last_event_sequence = 2",
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        1
    );
    let ownership = recovery_snapshot(&unchanged).await;
    assert_ownership_membership_and_idempotency(&ownership);
}

#[tokio::test]
async fn idempotency_receipt_revision_mismatch_is_not_a_verified_or_restorable_backup() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let artifact_path = directory.path().join("history.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");

    let source = seed_v1(&source_path).await;
    create_verified_backup(&source_path, &artifact_path)
        .await
        .expect("create official backup before adversarial mutation");
    source.close().await;

    let artifact = connect(&artifact_path, false).await;
    sqlx::query("UPDATE idempotency_records SET entity_revision = 1")
        .execute(&artifact)
        .await
        .expect("create structurally valid but misbound receipt");
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&artifact)
        .await
        .expect("materialize adversarial artifact");
    assert_eq!(journal, "delete");
    artifact.close().await;
    let adversarial_digest = sha256(&artifact_path);

    let destination = seed_v1(&destination_path).await;
    let before = recovery_snapshot(&destination).await;
    destination.close().await;

    let verification_error = verify_backup(&artifact_path).await.unwrap_err().to_string();
    assert!(
        verification_error.contains("history") || verification_error.contains("idempotency"),
        "unexpected verification error: {verification_error}"
    );
    assert!(
        restore_verified_backup(&artifact_path, &adversarial_digest, &destination_path)
            .await
            .is_err(),
        "restore must reject an idempotency receipt bound to the wrong entity revision"
    );

    let unchanged = connect(&destination_path, false).await;
    assert_eq!(recovery_snapshot(&unchanged).await, before);
}

async fn assert_history_corruption_is_not_verified_or_restored(update_sql: &str) {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let artifact_path = directory.path().join("history.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");

    let source = seed_v1(&source_path).await;
    create_verified_backup(&source_path, &artifact_path)
        .await
        .expect("create official backup before adversarial mutation");
    source.close().await;

    let artifact = connect(&artifact_path, false).await;
    sqlx::query(update_sql)
        .execute(&artifact)
        .await
        .expect("create structurally valid but inconsistent history");
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&artifact)
        .await
        .expect("materialize adversarial artifact");
    assert_eq!(journal, "delete");
    artifact.close().await;
    let adversarial_digest = sha256(&artifact_path);

    let destination = seed_v1(&destination_path).await;
    let before = recovery_snapshot(&destination).await;
    destination.close().await;

    let verification_error = verify_backup(&artifact_path).await.unwrap_err().to_string();
    assert!(
        verification_error.contains("history"),
        "unexpected verification error: {verification_error}"
    );
    assert!(
        restore_verified_backup(&artifact_path, &adversarial_digest, &destination_path)
            .await
            .is_err(),
        "restore must reject an artifact with inconsistent durable history"
    );

    let unchanged = connect(&destination_path, false).await;
    assert_eq!(recovery_snapshot(&unchanged).await, before);
}

#[tokio::test]
async fn latest_event_and_receipt_revisions_must_equal_the_current_resource_revision() {
    assert_history_corruption_is_not_verified_or_restored(
        "UPDATE durable_events SET entity_revision = 2 WHERE entity_id = 'res_brief';
         UPDATE idempotency_records SET entity_revision = 2 WHERE resource_id = 'res_brief'",
    )
    .await;
}

#[tokio::test]
async fn authoritative_resource_and_head_revisions_cannot_lead_latest_history() {
    assert_history_corruption_is_not_verified_or_restored(
        "UPDATE resource_states SET revision = 4 WHERE resource_id = 'res_brief';
         UPDATE room_mutation_heads SET revision = 4 WHERE room_id = 'room_wire'",
    )
    .await;
}

#[tokio::test]
async fn head_revision_must_match_the_latest_idempotency_room_revision() {
    assert_history_corruption_is_not_verified_or_restored(
        "UPDATE room_mutation_heads SET revision = 4 WHERE room_id = 'room_wire'",
    )
    .await;
}

#[tokio::test]
async fn event_and_receipt_revisions_cannot_exceed_the_resource_state_revision() {
    assert_history_corruption_is_not_verified_or_restored(
        "UPDATE resource_states SET revision = 1 WHERE resource_id = 'res_brief'",
    )
    .await;
}

#[tokio::test]
async fn idempotency_room_revision_cannot_precede_its_entity_revision() {
    assert_history_corruption_is_not_verified_or_restored(
        "UPDATE idempotency_records SET room_revision = 1 WHERE resource_id = 'res_brief'",
    )
    .await;
}

#[tokio::test]
async fn durable_history_deletion_is_rejected_against_the_persisted_retention_floor() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let artifact_path = directory.path().join("history.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");
    let source = seed_v1(&source_path).await;
    migrate(&source).await.expect("persist retention floor");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT first_retained_sequence FROM durable_event_retention_floors
             WHERE room_id = 'room_wire'"
        )
        .fetch_one(&source)
        .await
        .expect("read authoritative retention floor"),
        1
    );
    create_verified_backup(&source_path, &artifact_path)
        .await
        .expect("create official backup before adversarial deletion");
    source.close().await;

    let artifact = connect(&artifact_path, false).await;
    sqlx::raw_sql(
        "UPDATE durable_events SET room_sequence = 2 WHERE event_id = 'evt_before';
         UPDATE room_mutation_heads SET last_event_sequence = 2 WHERE room_id = 'room_wire';
         UPDATE idempotency_records
            SET first_event_sequence = 2, last_event_sequence = 2
          WHERE resource_id = 'res_brief'",
    )
    .execute(&artifact)
    .await
    .expect("delete the retained prefix without advancing its floor");
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&artifact)
        .await
        .expect("materialize adversarial artifact");
    assert_eq!(journal, "delete");
    artifact.close().await;
    let adversarial_digest = sha256(&artifact_path);

    let destination = seed_v1(&destination_path).await;
    let before = recovery_snapshot(&destination).await;
    destination.close().await;
    assert!(verify_backup(&artifact_path).await.is_err());
    assert!(
        restore_verified_backup(&artifact_path, &adversarial_digest, &destination_path)
            .await
            .is_err()
    );
    let unchanged = connect(&destination_path, false).await;
    assert_eq!(recovery_snapshot(&unchanged).await, before);
}

#[tokio::test]
async fn startup_upgrade_accepts_a_supported_pruned_legacy_history_and_registers_its_floor() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("pruned-v1.sqlite3");
    let store = seed_v1(&store_path).await;
    sqlx::raw_sql(
        "UPDATE durable_events SET room_sequence = 11 WHERE event_id = 'evt_before';
         UPDATE room_mutation_heads SET last_event_sequence = 11 WHERE room_id = 'room_wire';
         UPDATE idempotency_records
            SET first_event_sequence = 11, last_event_sequence = 11
          WHERE resource_id = 'res_brief'",
    )
    .execute(&store)
    .await
    .expect("seed supported retained suffix");
    store.close().await;

    let receipt = initialize_application_store(&store_path)
        .await
        .expect("startup must back up and upgrade the supported retained suffix");
    assert_eq!(receipt.migration.from_version, 1);
    assert_eq!(receipt.migration.to_version, STORE_SCHEMA_VERSION);
    assert!(receipt.recovery_backup.is_some());

    let upgraded = connect_read_only(&store_path).await;
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT first_retained_sequence FROM durable_event_retention_floors
             WHERE room_id = 'room_wire'"
        )
        .fetch_one(&upgraded)
        .await
        .expect("read migrated retention floor"),
        11
    );
    upgraded.close().await;
}

#[tokio::test]
async fn corrupt_or_unverified_backup_never_replaces_the_existing_store() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let corrupt_path = directory.path().join("corrupt.backup.sqlite3");
    let current = seed_v1(&store_path).await;
    let expected = recovery_snapshot(&current).await;
    assert_ownership_membership_and_idempotency(&expected);
    let trusted = create_verified_backup(&store_path, &corrupt_path)
        .await
        .expect("create trusted backup before corruption");
    current.close().await;
    std::fs::write(&corrupt_path, b"not a sqlite backup").expect("corrupt trusted backup");

    assert!(
        restore_verified_backup(&corrupt_path, &trusted.sha256, &store_path)
            .await
            .is_err()
    );

    let unchanged = connect(&store_path, false).await;
    assert_eq!(recovery_snapshot(&unchanged).await, expected);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&unchanged)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn truncated_or_digest_mismatched_artifacts_never_replace_the_store() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let truncated_path = directory.path().join("truncated.backup.sqlite3");
    let tampered_path = directory.path().join("tampered.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");

    let source = seed_v1(&source_path).await;
    let truncated_receipt = create_verified_backup(&source_path, &truncated_path)
        .await
        .expect("create trusted history backup");
    let tampered_receipt = create_verified_backup(&source_path, &tampered_path)
        .await
        .expect("create trusted digest backup");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    let destination_before = recovery_snapshot(&destination).await;
    destination.close().await;

    let rollback_options = SqliteConnectOptions::new()
        .filename(&truncated_path)
        .create_if_missing(false)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Delete);
    let truncated = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(rollback_options)
        .await
        .unwrap();
    sqlx::raw_sql("DELETE FROM idempotency_records; DELETE FROM durable_events;")
        .execute(&truncated)
        .await
        .expect("truncate durable history while retaining a valid schema");
    truncated.close().await;

    let history_error = verify_backup(&truncated_path)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        history_error.contains("durable history"),
        "unexpected error: {history_error}"
    );
    assert!(
        restore_verified_backup(
            &truncated_path,
            &truncated_receipt.sha256,
            &destination_path,
        )
        .await
        .is_err()
    );

    let tampered_options = SqliteConnectOptions::new()
        .filename(&tampered_path)
        .create_if_missing(false)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Delete);
    let tampered = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(tampered_options)
        .await
        .unwrap();
    sqlx::query("UPDATE principals SET display_name = 'Altered Owner' WHERE id = 'prn_owner'")
        .execute(&tampered)
        .await
        .expect("tamper with structurally valid backup content");
    tampered.close().await;
    let fresh = verify_backup(&tampered_path)
        .await
        .expect("tampered artifact remains structurally consistent");
    assert_ne!(fresh.sha256, tampered_receipt.sha256);
    let digest_error =
        restore_verified_backup(&tampered_path, &tampered_receipt.sha256, &destination_path)
            .await
            .unwrap_err()
            .to_string();
    assert!(
        digest_error.contains("digest"),
        "unexpected error: {digest_error}"
    );

    let unchanged = connect(&destination_path, false).await;
    assert_eq!(recovery_snapshot(&unchanged).await, destination_before);
}

#[tokio::test]
async fn same_path_restore_is_rejected_before_maintenance_lock_acquisition() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create trusted backup");
    source.close().await;

    let options = SqliteConnectOptions::new()
        .filename(&backup_path)
        .create_if_missing(false)
        .foreign_keys(true);
    let lease = open_coordinated_pool(options)
        .await
        .expect("hold backup maintenance lease");
    let error = restore_verified_backup(&backup_path, &trusted.sha256, &backup_path)
        .await
        .unwrap_err();
    match error {
        BackupError::UnsafePath(message) => assert_eq!(
            message,
            "backup and restore destination must be different files"
        ),
        other => panic!("expected explicit same-path error before lock acquisition, got {other}"),
    }
    lease.close().await.unwrap();
}

#[tokio::test]
async fn backup_with_committed_wal_sidecar_is_rejected_without_replacing_destination() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("official.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");

    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create official backup artifact");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    sqlx::query("UPDATE resource_states SET state_json = '{\"status\":\"destination\"}'")
        .execute(&destination)
        .await
        .unwrap();
    let destination_before = recovery_snapshot(&destination).await;
    destination.close().await;

    let artifact = connect(&backup_path, false).await;
    sqlx::query("PRAGMA wal_autocheckpoint = 0")
        .execute(&artifact)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('bot_wal', 'bot', 'Committed in WAL', '2026-01-01T00:00:05Z')",
    )
    .execute(&artifact)
    .await
    .expect("commit row to backup WAL");
    assert!(PathBuf::from(format!("{}-wal", backup_path.display())).is_file());

    assert!(verify_backup(&backup_path).await.is_err());
    assert!(
        restore_verified_backup(&backup_path, &trusted.sha256, &destination_path)
            .await
            .is_err()
    );
    let unchanged = connect(&destination_path, false).await;
    assert_eq!(recovery_snapshot(&unchanged).await, destination_before);
    unchanged.close().await;
    artifact.close().await;
}

#[tokio::test]
async fn empty_and_uninitialized_files_are_never_verified_or_restored() {
    let directory = TestDirectory::new();
    let empty_path = directory.path().join("empty.sqlite3");
    let uninitialized_path = directory.path().join("uninitialized.sqlite3");
    let trusted_source_path = directory.path().join("trusted-source.sqlite3");
    let trusted_path = directory.path().join("trusted.backup.sqlite3");
    std::fs::write(&empty_path, []).unwrap();
    let uninitialized = connect(&uninitialized_path, true).await;
    uninitialized.close().await;
    let trusted_source = seed_v1(&trusted_source_path).await;
    let trusted = create_verified_backup(&trusted_source_path, &trusted_path)
        .await
        .expect("create trusted expectation");
    trusted_source.close().await;

    for (index, artifact) in [empty_path, uninitialized_path].iter().enumerate() {
        assert!(verify_backup(artifact).await.is_err());
        let destination_path = directory
            .path()
            .join(format!("destination-{index}.sqlite3"));
        let destination = seed_v1(&destination_path).await;
        let before = recovery_snapshot(&destination).await;
        destination.close().await;
        assert!(
            restore_verified_backup(artifact, &trusted.sha256, &destination_path)
                .await
                .is_err()
        );
        let unchanged = connect(&destination_path, false).await;
        assert_eq!(recovery_snapshot(&unchanged).await, before);
        unchanged.close().await;
    }
}

#[tokio::test]
async fn every_sqlite_sidecar_is_rejected_for_artifacts_and_restore_destinations() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("sidecar.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");
    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create official backup artifact");
    source.close().await;
    let destination = seed_v1(&destination_path).await;
    let before = recovery_snapshot(&destination).await;
    destination.close().await;

    for suffix in ["-wal", "-shm", "-journal"] {
        let artifact_sidecar = PathBuf::from(format!("{}{suffix}", backup_path.display()));
        std::fs::write(&artifact_sidecar, b"sidecar").unwrap();
        let error = verify_backup(&backup_path).await.unwrap_err().to_string();
        assert!(error.contains("sidecar"), "unexpected error: {error}");
        std::fs::remove_file(&artifact_sidecar).unwrap();

        let destination_sidecar = PathBuf::from(format!("{}{suffix}", destination_path.display()));
        std::fs::write(&destination_sidecar, b"sidecar").unwrap();
        let error = restore_verified_backup(&backup_path, &trusted.sha256, &destination_path)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("sidecar"), "unexpected error: {error}");
        std::fs::remove_file(&destination_sidecar).unwrap();
    }

    let unchanged = connect(&destination_path, false).await;
    assert_eq!(recovery_snapshot(&unchanged).await, before);
}

#[tokio::test]
async fn busy_current_destination_is_not_misclassified_as_damaged_or_downgraded() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("v1-source.sqlite3");
    let backup_path = directory.path().join("v1.backup.sqlite3");
    let destination_path = directory.path().join("v2-destination.sqlite3");

    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create older trusted backup");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    migrate(&destination)
        .await
        .expect("upgrade destination to v2");
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&destination)
        .await
        .unwrap();
    assert_eq!(mode, "delete");
    let mut exclusive = destination.acquire().await.unwrap();
    sqlx::query("BEGIN EXCLUSIVE")
        .execute(&mut *exclusive)
        .await
        .unwrap();

    let result = restore_verified_backup(&backup_path, &trusted.sha256, &destination_path).await;
    assert!(
        result.is_err(),
        "SQLITE_BUSY/LOCKED must not route a healthy v2 destination through damaged replacement"
    );
    sqlx::query("ROLLBACK")
        .execute(&mut *exclusive)
        .await
        .unwrap();
    drop(exclusive);
    destination.close().await;

    let reopened = connect_read_only(&destination_path).await;
    assert_eq!(
        inspect(&reopened).await.unwrap().version,
        STORE_SCHEMA_VERSION
    );
    reopened.close().await;
}

#[tokio::test]
async fn recovery_snapshot_includes_commits_that_precede_the_destination_lock() {
    use std::task::Poll;

    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");

    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create trusted backup");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = MEMORY")
        .fetch_one(&destination)
        .await
        .unwrap();
    assert_eq!(mode, "memory");
    let mut writer = destination.acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *writer)
        .await
        .unwrap();
    sqlx::query("UPDATE resource_states SET state_json = '{\"status\":\"committed-before-lock\"}'")
        .execute(&mut *writer)
        .await
        .unwrap();

    let restore = || restore_verified_backup(&backup_path, &trusted.sha256, &destination_path);
    // BEGIN IMMEDIATE allows inspection, but recovery must wait for the exclusive lock.
    let blocked = restore().await.expect_err("writer must block restore");
    assert!(
        matches!(&blocked, BackupError::Sqlite(sqlx::Error::Database(error)) if error.code().as_deref() == Some("5")),
        "expected SQLITE_BUSY, got {blocked:?}"
    );
    assert!(recovery_artifacts(directory.path(), &destination_path).is_empty());

    // Pause this restore after staging and commit before letting it request the lock.
    // The writer never has to beat SQLite's busy timeout.
    let mut pending_restore = std::pin::pin!(restore());
    std::future::poll_fn(|cx| {
        if let Poll::Ready(result) = pending_restore.as_mut().poll(cx) {
            panic!("restore finished before the writer committed: {result:?}");
        }
        if restore_workspace_has_file(directory.path(), &destination_path, "replacement.sqlite3") {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    sqlx::query("COMMIT").execute(&mut *writer).await.unwrap();
    drop(writer);
    let restored = pending_restore
        .await
        .expect("restore after the raw writer commits");
    destination.close().await;
    let recovery = restored.recovery.expect("existing destination recovery");
    let recovery_pool = connect_read_only(&recovery.path).await;
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'"
        )
        .fetch_one(&recovery_pool)
        .await
        .unwrap(),
        "{\"status\":\"committed-before-lock\"}",
        "recovery snapshot omitted a commit completed before BEGIN EXCLUSIVE"
    );
    recovery_pool.close().await;
}

#[tokio::test]
async fn restore_refuses_an_open_rollback_journal_store_without_switching_files() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");
    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create restore source");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    sqlx::query("UPDATE resource_states SET state_json = '{\"status\":\"open-destination\"}'")
        .execute(&destination)
        .await
        .unwrap();
    destination.close().await;
    let rollback_options = SqliteConnectOptions::new()
        .filename(&destination_path)
        .create_if_missing(false)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Delete);
    let rollback_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(rollback_options)
        .await
        .unwrap();
    let before = recovery_snapshot(&rollback_pool).await;
    let mut open_connection = rollback_pool.acquire().await.unwrap();
    sqlx::query("BEGIN")
        .execute(&mut *open_connection)
        .await
        .unwrap();
    sqlx::query("SELECT state_json FROM resource_states")
        .fetch_one(&mut *open_connection)
        .await
        .unwrap();

    assert!(
        restore_verified_backup(&backup_path, &trusted.sha256, &destination_path)
            .await
            .is_err()
    );
    sqlx::query("ROLLBACK")
        .execute(&mut *open_connection)
        .await
        .unwrap();
    drop(open_connection);
    rollback_pool.close().await;
    let reopened = connect(&destination_path, false).await;
    assert_eq!(recovery_snapshot(&reopened).await, before);
}

#[cfg(unix)]
#[tokio::test]
async fn closing_one_coordinated_pool_does_not_retire_another_pools_sqlite_sidecars() {
    use std::os::unix::fs::MetadataExt;

    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let seeded = seed_v1(&store_path).await;
    seeded.close().await;

    let options = || {
        SqliteConnectOptions::new()
            .filename(&store_path)
            .create_if_missing(false)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
    };
    let first = open_coordinated_pool(options()).await.unwrap();
    let second = open_coordinated_pool(options()).await.unwrap();
    let mut second_connection = second.acquire().await.unwrap();
    sqlx::query("UPDATE resource_states SET state_json = '{\"status\":\"second-live\"}'")
        .execute(&mut *second_connection)
        .await
        .unwrap();
    let wal_path = PathBuf::from(format!("{}-wal", store_path.display()));
    let shm_path = PathBuf::from(format!("{}-shm", store_path.display()));
    let wal_inode = std::fs::metadata(&wal_path).unwrap().ino();
    let shm_inode = std::fs::metadata(&shm_path).unwrap().ino();

    first
        .close()
        .await
        .expect("one shared lease must not checkpoint, change journal mode, or unlink sidecars");
    assert_eq!(
        std::fs::metadata(&wal_path).unwrap().ino(),
        wal_inode,
        "closing an independent pool replaced the live WAL"
    );
    assert_eq!(
        std::fs::metadata(&shm_path).unwrap().ino(),
        shm_inode,
        "closing an independent pool replaced the live SHM"
    );
    sqlx::query("UPDATE resource_states SET state_json = '{\"status\":\"second-still-live\"}'")
        .execute(&mut *second_connection)
        .await
        .expect("the independent coordinated pool must remain usable");
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'"
        )
        .fetch_one(&mut *second_connection)
        .await
        .unwrap(),
        "{\"status\":\"second-still-live\"}"
    );
    drop(second_connection);
    second.close().await.unwrap();
}

#[tokio::test]
async fn production_runtime_pool_retains_restore_maintenance_ownership() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let store_path = directory.path().join("production.sqlite3");

    let source = seed_v1(&source_path).await;
    migrate(&source).await.unwrap();
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create current-schema restore artifact");
    source.close().await;
    let production = seed_v1(&store_path).await;
    production.close().await;

    let (_receipt, runtime_pool) = initialize_application_store_for_runtime(&store_path)
        .await
        .expect("initialize and open production runtime pool");
    let error = restore_verified_backup(&backup_path, &trusted.sha256, &store_path)
        .await
        .expect_err("restore must not interleave the live production pool")
        .to_string();
    assert!(
        error.contains("maintenance") || error.contains("sidecar"),
        "unexpected live runtime restore error: {error}"
    );
    runtime_pool.close().await.unwrap();
}

#[tokio::test]
async fn restore_requires_coordinated_store_pools_to_close_before_replacement() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");

    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create restore source");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    sqlx::query("UPDATE resource_states SET state_json = '{\"status\":\"stale-handle\"}'")
        .execute(&destination)
        .await
        .unwrap();
    destination.close().await;

    let options = SqliteConnectOptions::new()
        .filename(&destination_path)
        .create_if_missing(false)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal);
    let coordinated_pool = open_coordinated_pool(options)
        .await
        .expect("open application-coordinated store pool");
    let detached_clone = coordinated_pool.clone();
    let mut detached_connection = detached_clone
        .acquire()
        .await
        .expect("acquire lease-bound connection");
    let stale_before: String = sqlx::query_scalar(
        "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'",
    )
    .fetch_one(&mut *detached_connection)
    .await
    .unwrap();

    assert!(
        coordinated_pool.close().await.is_err(),
        "closing one clone must not release another clone's lease"
    );
    let error = restore_verified_backup(&backup_path, &trusted.sha256, &destination_path)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("maintenance") || error.contains("open"),
        "unexpected error: {error}"
    );
    let stale_after: String = sqlx::query_scalar(
        "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'",
    )
    .fetch_one(&mut *detached_connection)
    .await
    .unwrap();
    assert_eq!(stale_after, stale_before);
    drop(detached_connection);

    assert!(
        restore_verified_backup(&backup_path, &trusted.sha256, &destination_path)
            .await
            .is_err(),
        "detached coordinated pool clone must keep maintenance lease"
    );
    detached_clone.close().await.unwrap();
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", destination_path.display()));
        assert!(
            !sidecar.exists(),
            "coordinated close left sidecar {sidecar:?} with metadata {:?}",
            std::fs::symlink_metadata(&sidecar).ok()
        );
    }

    restore_verified_backup(&backup_path, &trusted.sha256, &destination_path)
        .await
        .expect("restore after every coordinated pool is closed");
    let fresh = connect(&destination_path, false).await;
    assert_eq!(
        recovery_snapshot(&fresh).await.state_json,
        "{\"status\":\"before-upgrade\"}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn destination_replaced_after_recovery_publication_is_not_overwritten() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");

    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create trusted restore artifact");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    let padding = format!("{{\"padding\":\"{}\"}}", "x".repeat(64 * 1024 * 1024));
    sqlx::query("UPDATE resource_states SET state_json = ?")
        .bind(&padding)
        .execute(&destination)
        .await
        .unwrap();
    sqlx::query("UPDATE durable_events SET payload_json = ?")
        .bind(&padding)
        .execute(&destination)
        .await
        .unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&destination)
        .await
        .unwrap();
    assert_eq!(mode, "delete");
    destination.close().await;
    let original_digest = sha256(&destination_path);

    let parent = directory.path().to_path_buf();
    let destination_for_race = destination_path.clone();
    let racer = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !restore_workspace_has_file(
            &parent,
            &destination_for_race,
            "displaced-destination.sqlite3",
        ) {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
        std::fs::write(&destination_for_race, b"concurrent replacement").unwrap();
        true
    });

    let restore = restore_verified_backup(&backup_path, &trusted.sha256, &destination_path).await;
    assert!(
        racer.join().unwrap(),
        "restore never anchored the displaced destination"
    );

    assert!(
        restore.is_err(),
        "restore must reject a destination inode replaced before the switch"
    );
    assert_eq!(
        std::fs::read(&destination_path).unwrap(),
        b"concurrent replacement"
    );
    let retained = recovery_artifacts(directory.path(), &destination_path);
    assert_eq!(
        retained.len(),
        1,
        "a pre-switch failure that cannot restore the displaced original must retain durable recovery"
    );
    assert_eq!(
        sha256(&retained[0]),
        original_digest,
        "retained recovery must preserve the displaced original destination"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn wal_destination_concurrent_replacement_leaves_no_sidecars_and_preserves_concurrent_file() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");

    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create trusted restore artifact");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    let padding = format!("{{\"padding\":\"{}\"}}", "x".repeat(64 * 1024 * 1024));
    sqlx::query("UPDATE resource_states SET state_json = ?")
        .bind(&padding)
        .execute(&destination)
        .await
        .unwrap();
    sqlx::query("UPDATE durable_events SET payload_json = ?")
        .bind(&padding)
        .execute(&destination)
        .await
        .unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&destination)
        .await
        .unwrap();
    assert_eq!(mode, "wal");
    destination.close().await;
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", destination_path.display()));
        assert_eq!(
            std::fs::symlink_metadata(&sidecar).unwrap_err().kind(),
            std::io::ErrorKind::NotFound,
            "wal destination had an unexpected pre-restore sidecar: {}",
            sidecar.display()
        );
    }

    let concurrent_content = b"concurrent replacement beside wal destination";
    let parent = directory.path().to_path_buf();
    let destination_for_race = destination_path.clone();
    let racer = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !restore_workspace_has_file(
            &parent,
            &destination_for_race,
            "displaced-destination.sqlite3",
        ) {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
        std::fs::write(&destination_for_race, concurrent_content).unwrap();
        true
    });

    let restore = restore_verified_backup(&backup_path, &trusted.sha256, &destination_path).await;
    assert!(
        racer.join().unwrap(),
        "restore never anchored the displaced destination"
    );
    assert!(
        restore.is_err(),
        "restore must reject a concurrent destination replacement"
    );
    assert_eq!(
        std::fs::read(&destination_path).unwrap(),
        concurrent_content,
        "restore overwrote the concurrently created destination"
    );
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", destination_path.display()));
        assert_eq!(
            std::fs::symlink_metadata(&sidecar).unwrap_err().kind(),
            std::io::ErrorKind::NotFound,
            "failed WAL restore created a sidecar beside the concurrent file: {}",
            sidecar.display()
        );
    }
    let retained = recovery_artifacts(directory.path(), &destination_path);
    assert_eq!(
        retained.len(),
        1,
        "a displaced WAL original that cannot be restored must retain durable recovery"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn intact_destination_wal_revert_failure_is_reported() {
    use std::os::unix::fs::PermissionsExt;

    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");

    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create trusted restore artifact");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    let padding = format!("{{\"padding\":\"{}\"}}", "x".repeat(64 * 1024 * 1024));
    sqlx::query("UPDATE durable_events SET payload_json = ?")
        .bind(&padding)
        .execute(&destination)
        .await
        .unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&destination)
        .await
        .unwrap();
    assert_eq!(mode, "wal");
    let destination_before = {
        let state: String = sqlx::query_scalar(
            "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'",
        )
        .fetch_one(&destination)
        .await
        .unwrap();
        let revision: i64 = sqlx::query_scalar(
            "SELECT revision FROM room_mutation_heads WHERE room_id = 'room_wire'",
        )
        .fetch_one(&destination)
        .await
        .unwrap();
        (state, revision)
    };
    destination.close().await;
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", destination_path.display()));
        assert_eq!(
            std::fs::symlink_metadata(&sidecar).unwrap_err().kind(),
            std::io::ErrorKind::NotFound,
            "wal destination had an unexpected pre-restore sidecar: {}",
            sidecar.display()
        );
    }

    let parent = directory.path().to_path_buf();
    let destination_for_race = destination_path.clone();
    let blocker = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !restore_workspace_has_file(&parent, &destination_for_race, "recovery.sqlite3") {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
        let mut permissions = std::fs::metadata(&parent).unwrap().permissions();
        permissions.set_mode(0o555);
        std::fs::set_permissions(&parent, permissions).unwrap();
        true
    });

    let restore = restore_verified_backup(&backup_path, &trusted.sha256, &destination_path).await;
    let mut permissions = std::fs::metadata(directory.path()).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(directory.path(), permissions).unwrap();
    assert!(
        blocker.join().unwrap(),
        "restore never published a recovery snapshot before failing"
    );
    let error = restore
        .expect_err("restore must fail while the destination directory is unwritable")
        .to_string();
    assert!(
        error.contains("failed to restore WAL journal mode"),
        "revert failure was hidden from the restore error: {error}"
    );
    let pool = connect_read_only(&destination_path).await;
    let state: String = sqlx::query_scalar(
        "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = 'room_wire'")
            .fetch_one(&pool)
            .await
            .unwrap();
    pool.close().await;
    assert_eq!(
        (state, revision),
        destination_before,
        "destination changed despite an intact pre-switch restore failure"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn damaged_destination_pre_switch_failure_removes_published_recovery() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let destination_path = directory.path().join("damaged.sqlite3");
    let mut sidecar_name = destination_path.as_os_str().to_owned();
    sidecar_name.push("-wal");
    let sidecar_path = PathBuf::from(sidecar_name);

    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create trusted restore artifact");
    source.close().await;

    let damaged = std::fs::File::create(&destination_path).unwrap();
    damaged.set_len(64 * 1024 * 1024).unwrap();
    damaged.sync_all().unwrap();
    let damaged_digest = sha256(&destination_path);

    let parent = directory.path().to_path_buf();
    let destination_for_probe = destination_path.clone();
    let sidecar_for_probe = sidecar_path.clone();
    let probe = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if restore_workspace_has_file(&parent, &destination_for_probe, "recovery.sqlite3") {
                std::fs::write(&sidecar_for_probe, b"concurrent sidecar").unwrap();
                return true;
            }
            std::thread::yield_now();
        }
        false
    });

    let result = restore_verified_backup(&backup_path, &trusted.sha256, &destination_path).await;
    assert!(
        probe.join().unwrap(),
        "damaged restore probe never reached recovery copy creation"
    );
    assert!(
        result.is_err(),
        "a damaged destination with a concurrent sidecar must fail before switching"
    );
    assert_eq!(sha256(&destination_path), damaged_digest);
    assert!(
        recovery_artifacts(directory.path(), &destination_path).is_empty(),
        "damaged pre-switch failure leaked an owned recovery artifact"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn recovery_copy_is_bound_to_the_validated_destination_descriptor() {
    use std::os::unix::fs::symlink;

    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");
    let displaced_path = directory.path().join("destination.displaced.sqlite3");
    let secret_path = directory.path().join("not-the-destination.txt");

    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create trusted restore artifact");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    let padding = format!("{{\"padding\":\"{}\"}}", "x".repeat(64 * 1024 * 1024));
    sqlx::query("UPDATE resource_states SET state_json = ?")
        .bind(&padding)
        .execute(&destination)
        .await
        .unwrap();
    sqlx::query("UPDATE durable_events SET payload_json = ?")
        .bind(&padding)
        .execute(&destination)
        .await
        .unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&destination)
        .await
        .unwrap();
    assert_eq!(mode, "delete");
    destination.close().await;
    std::fs::write(&secret_path, b"private unrelated bytes").unwrap();

    let parent = directory.path().to_path_buf();
    let destination_for_swap = destination_path.clone();
    let displaced_for_swap = displaced_path.clone();
    let secret_for_swap = secret_path.clone();
    let destination_for_probe = destination_path.clone();
    let swapper = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if restore_workspace_has_file(&parent, &destination_for_probe, "recovery.sqlite3") {
                std::fs::rename(&destination_for_swap, &displaced_for_swap).unwrap();
                symlink(&secret_for_swap, &destination_for_swap).unwrap();
                return true;
            }
            std::thread::yield_now();
        }
        false
    });

    let result = restore_verified_backup(&backup_path, &trusted.sha256, &destination_path).await;
    let swapped = swapper.join().unwrap();
    assert!(
        swapped,
        "restore race probe never swapped the path: {result:?}"
    );
    assert!(
        result.is_err(),
        "restore must reject a path changed to a symlink after descriptor validation"
    );
    assert_eq!(
        std::fs::read(&secret_path).unwrap(),
        b"private unrelated bytes"
    );
    assert!(
        std::fs::symlink_metadata(&destination_path)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        recovery_artifacts(directory.path(), &destination_path).is_empty(),
        "rejected symlink race leaked a recovery artifact"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn restore_rejects_backup_path_replaced_after_validation() {
    use std::os::unix::fs::symlink;

    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let saved_path = directory.path().join("source.backup.saved.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");

    let source = seed_v1(&source_path).await;
    let padding = format!("{{\"padding\":\"{}\"}}", "x".repeat(8 * 1024 * 1024));
    sqlx::query("UPDATE resource_states SET state_json = ?")
        .bind(&padding)
        .execute(&source)
        .await
        .unwrap();
    sqlx::query("UPDATE durable_events SET payload_json = ?")
        .bind(&padding)
        .execute(&source)
        .await
        .unwrap();
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create large trusted artifact");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    let before = recovery_snapshot(&destination).await;
    destination.close().await;

    let parent = directory.path().to_path_buf();
    let backup_for_swap = backup_path.clone();
    let saved_for_swap = saved_path.clone();
    let destination_name = destination_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let swapper = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let restore_workspace_exists =
                std::fs::read_dir(&parent).unwrap().flatten().any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(&format!(".{destination_name}.restore-"))
                });
            if restore_workspace_exists {
                std::fs::rename(&backup_for_swap, &saved_for_swap).unwrap();
                symlink(&saved_for_swap, &backup_for_swap).unwrap();
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        false
    });

    assert!(
        restore_verified_backup(&backup_path, &trusted.sha256, &destination_path)
            .await
            .is_err(),
        "restore must reject a path replaced after its initial validation"
    );
    assert!(
        swapper.join().unwrap(),
        "swap probe never observed restore workspace"
    );

    let unchanged = connect(&destination_path, false).await;
    assert_eq!(recovery_snapshot(&unchanged).await, before);
}

#[tokio::test]
async fn verification_rejects_nonzero_revisions_without_event_and_idempotency_history() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("history-gap.backup.sqlite3");
    let source = seed_v1(&source_path).await;
    create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create baseline backup");
    source.close().await;

    let artifact = connect(&backup_path, false).await;
    sqlx::raw_sql(
        "DELETE FROM durable_events;\
         DELETE FROM idempotency_records;\
         UPDATE room_mutation_heads SET last_event_sequence = 0;",
    )
    .execute(&artifact)
    .await
    .unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&artifact)
        .await
        .unwrap();
    assert_eq!(mode, "delete");
    artifact.close().await;

    let error = verify_backup(&backup_path).await.unwrap_err().to_string();
    assert!(
        error.contains("durable history"),
        "nonzero resource and room revisions without history were accepted: {error}"
    );
}

#[tokio::test]
async fn concurrent_destination_creation_is_preserved() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("race.backup.sqlite3");
    let source = seed_v1(&source_path).await;
    let parent = directory.path().to_path_buf();
    let concurrent_path = backup_path.clone();
    let publisher = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            let workspace_exists = std::fs::read_dir(&parent).unwrap().flatten().any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".race.backup.sqlite3.backup-")
            });
            if workspace_exists {
                std::fs::write(&concurrent_path, b"concurrent destination").unwrap();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::fs::write(&concurrent_path, b"concurrent destination").unwrap();
    });

    let result = create_verified_backup(&source_path, &backup_path).await;
    publisher.join().unwrap();
    assert!(result.is_err());
    assert_eq!(
        std::fs::read(&backup_path).unwrap(),
        b"concurrent destination"
    );
    source.close().await;
}

#[tokio::test]
async fn bare_relative_backup_paths_are_supported() {
    const CHILD: &str = "TERMINALQ_RELATIVE_BACKUP_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let source = seed_v1(Path::new("relative-source.sqlite3")).await;
        let expected = recovery_snapshot(&source).await;
        let trusted = create_verified_backup(
            Path::new("relative-source.sqlite3"),
            Path::new("relative.backup.sqlite3"),
        )
        .await
        .expect("create backup with bare relative paths");
        source.close().await;
        restore_verified_backup(
            Path::new("relative.backup.sqlite3"),
            &trusted.sha256,
            Path::new("relative-restored.sqlite3"),
        )
        .await
        .expect("restore backup with bare relative paths");
        let restored = connect(Path::new("relative-restored.sqlite3"), false).await;
        assert_eq!(recovery_snapshot(&restored).await, expected);
        return;
    }

    let directory = TestDirectory::new();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "bare_relative_backup_paths_are_supported",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .current_dir(directory.path())
        .output()
        .expect("run relative-path child test");
    assert!(
        output.status.success(),
        "relative-path child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn backup_and_restore_destinations_cannot_collide_with_source_sidecars() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let source = seed_v1(&source_path).await;
    let trusted_backup = directory.path().join("trusted.backup.sqlite3");
    let trusted = create_verified_backup(&source_path, &trusted_backup)
        .await
        .expect("create trusted restore artifact");
    source.close().await;
    let source_digest = sha256(&source_path);

    for suffix in ["-wal", "-shm", "-journal"] {
        let reserved_backup = PathBuf::from(format!("{}{suffix}", source_path.display()));
        assert!(!reserved_backup.exists());
        let error = create_verified_backup(&source_path, &reserved_backup)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("sidecar"),
            "reserved backup destination was not rejected as a source sidecar: {error}"
        );
        assert!(!reserved_backup.exists());
        assert_eq!(sha256(&source_path), source_digest);

        let reserved_destination = PathBuf::from(format!("{}{suffix}", trusted_backup.display()));
        assert!(!reserved_destination.exists());
        let error =
            restore_verified_backup(&trusted_backup, &trusted.sha256, &reserved_destination)
                .await
                .unwrap_err()
                .to_string();
        assert!(
            error.contains("sidecar"),
            "reserved restore destination was not rejected as a backup sidecar: {error}"
        );
        assert!(!reserved_destination.exists());
    }
}

#[tokio::test]
async fn preexisting_backup_destination_sidecars_block_publication() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let source = seed_v1(&source_path).await;
    source.close().await;

    for (index, suffix) in ["-wal", "-shm", "-journal"].iter().enumerate() {
        let backup_path = directory.path().join(format!("backup-{index}.sqlite3"));
        let sidecar_path = PathBuf::from(format!("{}{suffix}", backup_path.display()));
        std::fs::write(&sidecar_path, b"preexisting sidecar").unwrap();

        let error = create_verified_backup(&source_path, &backup_path)
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains("sidecar"), "unexpected error: {error}");
        assert!(!backup_path.exists());
        assert_eq!(
            std::fs::read(&sidecar_path).unwrap(),
            b"preexisting sidecar"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn backup_reads_a_non_wal_source_without_requiring_write_access_or_changing_journal_mode() {
    use std::os::unix::fs::PermissionsExt;

    let directory = TestDirectory::new();
    let source_path = directory.path().join("delete-journal-source.sqlite3");
    let backup_path = directory.path().join("delete-journal.backup.sqlite3");
    let source = seed_v1(&source_path).await;
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&source)
        .await
        .expect("switch source to rollback journal mode");
    assert_eq!(mode.to_ascii_lowercase(), "delete");
    source.close().await;

    std::fs::set_permissions(&source_path, std::fs::Permissions::from_mode(0o400)).unwrap();
    let backup = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("back up read-only rollback-journal source");
    std::fs::set_permissions(&source_path, std::fs::Permissions::from_mode(0o600)).unwrap();

    assert_eq!(backup.schema_version, 1);
    let source_read_only = connect_read_only(&source_path).await;
    let mode_after: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&source_read_only)
        .await
        .expect("read source journal mode after backup");
    assert_eq!(mode_after.to_ascii_lowercase(), "delete");
    assert_eq!(
        recovery_snapshot(&source_read_only).await,
        recovery_snapshot(&connect_read_only(&backup_path).await).await
    );
}

#[tokio::test]
async fn failed_restore_preserves_non_wal_destination_journal_state() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let destination_path = directory.path().join("destination.sqlite3");
    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create restore source");
    source.close().await;

    let destination = seed_v1(&destination_path).await;
    let delete_mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&destination)
        .await
        .expect("switch destination to rollback journal mode");
    assert_eq!(delete_mode.to_ascii_lowercase(), "delete");
    destination.close().await;

    let rollback_options = SqliteConnectOptions::new()
        .filename(&destination_path)
        .create_if_missing(false)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Truncate);
    let rollback_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(rollback_options)
        .await
        .unwrap();
    let before = recovery_snapshot(&rollback_pool).await;
    let mode_before: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&rollback_pool)
        .await
        .unwrap();
    assert_eq!(mode_before.to_ascii_lowercase(), "truncate");
    let mut reader = rollback_pool.acquire().await.unwrap();
    sqlx::query("BEGIN").execute(&mut *reader).await.unwrap();
    sqlx::query("SELECT state_json FROM resource_states")
        .fetch_one(&mut *reader)
        .await
        .unwrap();

    assert!(
        restore_verified_backup(&backup_path, &trusted.sha256, &destination_path)
            .await
            .is_err()
    );
    let mode_after: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    assert_eq!(mode_after.to_ascii_lowercase(), "truncate");
    sqlx::query("ROLLBACK").execute(&mut *reader).await.unwrap();
    drop(reader);
    assert_eq!(recovery_snapshot(&rollback_pool).await, before);
    rollback_pool.close().await;

    let reopened = connect_read_only(&destination_path).await;
    let persisted_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&reopened)
        .await
        .expect("read destination mode after failed maintenance");
    assert_eq!(persisted_mode.to_ascii_lowercase(), "delete");
    reopened.close().await;
}

#[tokio::test]
async fn verified_backup_restores_over_damaged_or_uninitialized_destinations() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let source = seed_v1(&source_path).await;
    let expected = recovery_snapshot(&source).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create trusted restore source");
    source.close().await;

    for case in [
        "corrupt",
        "corrupt-page-one",
        "empty",
        "version-zero",
        "history-inconsistent",
    ] {
        let destination_path = directory.path().join(format!("{case}.sqlite3"));
        match case {
            "corrupt" => std::fs::write(&destination_path, b"not a sqlite database").unwrap(),
            "corrupt-page-one" => {
                let pool = seed_v1(&destination_path).await;
                let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(mode, "delete");
                pool.close().await;
                let mut file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&destination_path)
                    .unwrap();
                let mut header = [0_u8; 16];
                file.read_exact(&mut header).unwrap();
                assert_eq!(&header, b"SQLite format 3\0");
                file.seek(SeekFrom::Start(100)).unwrap();
                file.write_all(&[0]).unwrap();
                file.sync_all().unwrap();
            }
            "empty" => std::fs::write(&destination_path, []).unwrap(),
            "version-zero" => {
                let options = SqliteConnectOptions::new()
                    .filename(&destination_path)
                    .create_if_missing(true)
                    .foreign_keys(true);
                let pool = SqlitePoolOptions::new()
                    .max_connections(1)
                    .connect_with(options)
                    .await
                    .unwrap();
                sqlx::query("VACUUM").execute(&pool).await.unwrap();
                pool.close().await;
                assert!(std::fs::metadata(&destination_path).unwrap().len() > 0);
            }
            "history-inconsistent" => {
                let pool = seed_v1(&destination_path).await;
                sqlx::query(
                    "UPDATE resource_states SET revision = 1 WHERE resource_id = 'res_brief'",
                )
                .execute(&pool)
                .await
                .unwrap();
                let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(mode, "delete");
                pool.close().await;
            }
            _ => unreachable!(),
        }
        let damaged_sha = sha256(&destination_path);
        let damaged_bytes = std::fs::metadata(&destination_path).unwrap().len();

        let restored = restore_verified_backup(&backup_path, &trusted.sha256, &destination_path)
            .await
            .unwrap_or_else(|error| panic!("restore over {case} destination failed: {error}"));

        let recovery = restored
            .recovery
            .expect("existing damaged destination must retain a raw recovery artifact");
        assert_eq!(recovery.outcome, BackupOutcome::UnverifiedRecovery);
        assert_eq!(recovery.sha256, damaged_sha);
        assert_eq!(recovery.bytes, damaged_bytes);
        assert!(recovery.path.is_file());
        assert_eq!(sha256(&recovery.path), damaged_sha);
        let reopened = connect_read_only(&destination_path).await;
        assert_eq!(recovery_snapshot(&reopened).await, expected);
        reopened.close().await;
    }
}

#[tokio::test]
async fn migration_damage_is_restored_from_the_verified_pre_upgrade_backup() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let source = seed_v1(&store_path).await;
    let padding = format!("{{\"padding\":\"{}\"}}", "x".repeat(8 * 1024 * 1024));
    sqlx::query("UPDATE resource_states SET state_json = ?")
        .bind(&padding)
        .execute(&source)
        .await
        .unwrap();
    sqlx::query("UPDATE durable_events SET payload_json = ?")
        .bind(&padding)
        .execute(&source)
        .await
        .unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&source)
        .await
        .unwrap();
    assert_eq!(mode, "delete");
    let before = recovery_snapshot(&source).await;
    source.close().await;

    let parent = directory.path().to_path_buf();
    let store_for_damage = store_path.clone();
    let damager = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let recovery_exists = std::fs::read_dir(&parent).unwrap().flatten().any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("store.sqlite3.pre-upgrade-v1-")
            });
            if recovery_exists {
                std::fs::write(&store_for_damage, b"migration damaged this store").unwrap();
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        false
    });

    let error = initialize_application_store(&store_path)
        .await
        .expect_err("damaged migration target must trigger verified recovery");
    assert!(
        damager.join().unwrap(),
        "damage probe missed the upgrade window"
    );
    assert!(
        matches!(error, StoreInitializationError::MigrationRecovered { .. }),
        "verified recovery did not restore migration damage: {error}"
    );
    let reopened = connect_read_only(&store_path).await;
    assert_eq!(inspect(&reopened).await.unwrap().version, 1);
    assert_eq!(recovery_snapshot(&reopened).await, before);
}

#[cfg(unix)]
#[tokio::test]
async fn standalone_verification_binds_schema_validation_and_hashing_to_one_descriptor() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("verify-source.sqlite3");
    let unique = directory.path().file_name().unwrap().to_string_lossy();
    let backup_path = directory
        .path()
        .join(format!("verify-race-{unique}.sqlite3"));
    let saved_path = directory.path().join("verify-race.saved.sqlite3");
    let source = seed_v1(&source_path).await;
    let padding = format!("{{\"padding\":\"{}\"}}", "x".repeat(32 * 1024 * 1024));
    sqlx::query("UPDATE resource_states SET state_json = ?")
        .bind(&padding)
        .execute(&source)
        .await
        .unwrap();
    sqlx::query("UPDATE durable_events SET payload_json = ?")
        .bind(&padding)
        .execute(&source)
        .await
        .unwrap();
    create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create large verification artifact");
    source.close().await;

    let workspace_prefix = format!(
        ".{}.verify-",
        backup_path.file_name().unwrap().to_string_lossy()
    );
    let backup_for_swap = backup_path.clone();
    let saved_for_swap = saved_path.clone();
    let swapper = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let staged = std::fs::read_dir(std::env::temp_dir())
                .unwrap()
                .flatten()
                .any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(&workspace_prefix)
                });
            if staged {
                std::fs::rename(&backup_for_swap, &saved_for_swap).unwrap();
                std::fs::write(&backup_for_swap, b"concurrent verification replacement").unwrap();
                return true;
            }
            std::thread::yield_now();
        }
        false
    });

    let result = verify_backup(&backup_path).await;
    assert!(
        swapper.join().unwrap(),
        "verification staging was not observed"
    );
    assert!(
        result.is_err(),
        "verification accepted a public path replaced between validation and hashing"
    );
    assert_eq!(
        std::fs::read(&backup_path).unwrap(),
        b"concurrent verification replacement"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn standalone_verification_is_read_only_and_creates_no_maintenance_file() {
    use std::os::unix::fs::PermissionsExt;

    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create trusted backup");
    source.close().await;
    let lock_path = directory
        .path()
        .join(".source.backup.sqlite3.terminalq-maintenance.lock");
    if lock_path.exists() {
        std::fs::remove_file(&lock_path).unwrap();
    }

    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let verification = verify_backup(&backup_path).await;
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

    assert_eq!(verification.unwrap(), trusted);
    assert!(
        !lock_path.exists(),
        "standalone verification created a permanent maintenance file"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn live_maintenance_files_are_private_single_link_files() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let source = seed_v1(&store_path).await;
    source.close().await;
    let options = SqliteConnectOptions::new()
        .filename(&store_path)
        .create_if_missing(false)
        .foreign_keys(true);
    let pool = open_coordinated_pool(options).await.unwrap();
    let lock_path = directory
        .path()
        .join(".store.sqlite3.terminalq-maintenance.lock");
    let metadata = std::fs::symlink_metadata(&lock_path).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    assert_eq!(metadata.nlink(), 1);
    pool.close().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn coordinated_pool_alias_uses_the_canonical_store_maintenance_lock() {
    use std::os::unix::fs::symlink;

    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let alias_path = directory.path().join("store-alias.sqlite3");
    let source = seed_v1(&store_path).await;
    source.close().await;
    symlink(&store_path, &alias_path).expect("create store alias");

    let options = SqliteConnectOptions::new()
        .filename(&alias_path)
        .create_if_missing(false)
        .foreign_keys(true);
    let pool = open_coordinated_pool(options)
        .await
        .expect("open coordinated pool through a stable alias");

    let canonical_lock = directory
        .path()
        .join(".store.sqlite3.terminalq-maintenance.lock");
    let alias_lock = directory
        .path()
        .join(".store-alias.sqlite3.terminalq-maintenance.lock");
    assert!(canonical_lock.is_file());
    assert!(
        !alias_lock.exists(),
        "a store alias must not create an independent maintenance domain"
    );
    let error = initialize_application_store(&store_path)
        .await
        .expect_err("canonical maintenance must be blocked by the aliased pool")
        .to_string();
    assert!(
        error.contains("maintenance") || error.contains("closed"),
        "unexpected canonical maintenance error: {error}"
    );
    pool.close().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn hard_link_store_alias_is_rejected_before_creating_a_lock() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("store.sqlite3");
    let alias_path = directory.path().join("store-hard-link.sqlite3");
    let source = seed_v1(&store_path).await;
    source.close().await;
    std::fs::hard_link(&store_path, &alias_path).expect("create ambiguous store alias");

    let options = SqliteConnectOptions::new()
        .filename(&alias_path)
        .create_if_missing(false)
        .foreign_keys(true);
    let error = open_coordinated_pool(options)
        .await
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("hard-linked"),
        "unexpected alias error: {error}"
    );
    assert!(
        !directory
            .path()
            .join(".store-hard-link.sqlite3.terminalq-maintenance.lock")
            .exists(),
        "an ambiguous alias must fail before deriving a maintenance lock"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn version_zero_store_path_swap_never_redirects_permission_tightening_to_the_alias() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let directory = TestDirectory::new();
    let store_path = directory.path().join("version-zero.sqlite3");
    let saved_path = directory.path().join("version-zero.saved.sqlite3");
    let alias_path = directory.path().join("alias-target.sqlite3");
    let lock_path = directory
        .path()
        .join(".version-zero.sqlite3.terminalq-maintenance.lock");

    let pool = connect(&store_path, true).await;
    sqlx::query("VACUUM").execute(&pool).await.unwrap();
    pool.close().await;
    let alias_bytes = b"alias target outside the application store";
    std::fs::write(&alias_path, alias_bytes).unwrap();
    std::fs::set_permissions(&store_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::set_permissions(&alias_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let store_for_swap = store_path.clone();
    let saved_for_swap = saved_path.clone();
    let alias_for_swap = alias_path.clone();
    let swapper = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::fs::symlink_metadata(&lock_path).is_err() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
        std::fs::rename(&store_for_swap, &saved_for_swap).unwrap();
        symlink(&alias_for_swap, &store_for_swap).unwrap();
        true
    });

    let result = initialize_application_store(&store_path).await;
    assert!(
        swapper.join().unwrap(),
        "swap probe never reached initialization"
    );
    assert!(
        result.is_err(),
        "initialization accepted a store path replaced by a symlink alias"
    );
    assert_eq!(
        std::fs::metadata(&alias_path).unwrap().permissions().mode() & 0o777,
        0o644,
        "path swap redirected permission tightening to the alias target"
    );
    assert_eq!(std::fs::read(&alias_path).unwrap(), alias_bytes);
    assert!(
        std::fs::symlink_metadata(&store_path)
            .unwrap()
            .file_type()
            .is_symlink(),
        "swap probe did not leave the alias at the public store path"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn backup_source_concurrent_path_swap_is_rejected_without_backing_up_the_alias() {
    use std::os::unix::fs::symlink;

    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let saved_path = directory.path().join("source.saved.sqlite3");
    let alias_path = directory.path().join("alias-target.sqlite3");
    let backup_path = directory.path().join("race.backup.sqlite3");
    let lock_path = directory
        .path()
        .join(".source.sqlite3.terminalq-maintenance.lock");

    let source = seed_v1(&source_path).await;
    let padding = format!("{{\"padding\":\"{}\"}}", "x".repeat(8 * 1024 * 1024));
    sqlx::query("UPDATE durable_events SET payload_json = ?")
        .bind(&padding)
        .execute(&source)
        .await
        .unwrap();
    source.close().await;
    let source_digest = sha256(&source_path);

    let alias = seed_v1(&alias_path).await;
    alias.close().await;
    let alias_digest = sha256(&alias_path);

    let source_for_swap = source_path.clone();
    let saved_for_swap = saved_path.clone();
    let alias_for_swap = alias_path.clone();
    let swapper = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::fs::symlink_metadata(&lock_path).is_err() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
        std::fs::rename(&source_for_swap, &saved_for_swap).unwrap();
        symlink(&alias_for_swap, &source_for_swap).unwrap();
        true
    });

    let result = create_verified_backup(&source_path, &backup_path).await;
    assert!(swapper.join().unwrap(), "swap probe never reached backup");
    assert!(
        result.is_err(),
        "backup accepted a source path swapped to a symlink alias"
    );
    assert!(
        !backup_path.exists(),
        "backup published an artifact after the source path was swapped"
    );
    assert_eq!(
        sha256(&alias_path),
        alias_digest,
        "backup read or modified the swapped alias target"
    );
    assert_eq!(
        sha256(&saved_path),
        source_digest,
        "backup modified the validated original source"
    );
}

#[tokio::test]
async fn initialization_is_exclusive_for_current_and_version_zero_stores() {
    let directory = TestDirectory::new();
    for case in ["current", "version-zero"] {
        let store_path = directory.path().join(format!("{case}.sqlite3"));
        if case == "current" {
            let pool = seed_v1(&store_path).await;
            migrate(&pool).await.unwrap();
            pool.close().await;
        } else {
            let pool = connect(&store_path, true).await;
            sqlx::query("VACUUM").execute(&pool).await.unwrap();
            pool.close().await;
        }
        let options = SqliteConnectOptions::new()
            .filename(&store_path)
            .create_if_missing(false)
            .foreign_keys(true);
        let lease = open_coordinated_pool(options).await.unwrap();

        let error = initialize_application_store(&store_path)
            .await
            .expect_err("initialization must not bypass an active shared maintenance lease")
            .to_string();
        assert!(
            error.contains("maintenance") || error.contains("closed"),
            "unexpected {case} initialization error: {error}"
        );
        lease.close().await.unwrap();
    }
}

#[tokio::test]
async fn initialization_is_exclusive_even_before_a_fresh_store_exists() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("fresh-blocked.sqlite3");
    let lock_path = directory
        .path()
        .join(".fresh-blocked.sqlite3.terminalq-maintenance.lock");
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&lock_path)
            .unwrap();
    }
    #[cfg(not(unix))]
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .unwrap();
    let options = SqliteConnectOptions::new()
        .filename(&lock_path)
        .create_if_missing(false);
    let lock_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let mut reader = lock_pool.acquire().await.unwrap();
    sqlx::query("BEGIN").execute(&mut *reader).await.unwrap();
    sqlx::query("SELECT COUNT(*) FROM sqlite_schema")
        .execute(&mut *reader)
        .await
        .unwrap();

    let error = initialize_application_store(&store_path)
        .await
        .expect_err("fresh initialization must acquire the exclusive maintenance protocol")
        .to_string();
    assert!(
        error.contains("maintenance") || error.contains("closed"),
        "unexpected fresh initialization error: {error}"
    );
    assert!(!store_path.exists());
    sqlx::query("ROLLBACK").execute(&mut *reader).await.unwrap();
    drop(reader);
    lock_pool.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn concurrent_fresh_initialization_serializes_and_creates_a_private_store() {
    use std::os::unix::fs::PermissionsExt;

    let directory = TestDirectory::new();
    let store_path = directory.path().join("fresh.sqlite3");
    let (left, right) = tokio::join!(
        initialize_application_store(&store_path),
        initialize_application_store(&store_path)
    );
    left.expect("first initializer");
    right.expect("second initializer");
    assert_eq!(
        std::fs::metadata(&store_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let reopened = connect_read_only(&store_path).await;
    assert_eq!(
        inspect(&reopened).await.unwrap().version,
        STORE_SCHEMA_VERSION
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

fn relative_path_from_current_dir(target: &Path) -> PathBuf {
    let current = std::env::current_dir().expect("read current directory");
    let mut relative = PathBuf::new();
    let mut base = current.as_path();
    loop {
        if let Ok(rest) = target.strip_prefix(base) {
            relative.push(rest);
            return relative;
        }
        if let Some(parent) = base.parent() {
            relative.push("..");
            base = parent;
        } else {
            return target.to_path_buf();
        }
    }
}

#[tokio::test]
async fn reserved_source_sidecar_aliases_are_rejected_for_backup_and_restore() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("official.backup.sqlite3");
    let canonical_parent = std::fs::canonicalize(directory.path()).expect("canonical test root");
    std::fs::create_dir(canonical_parent.join("nested")).expect("create nested alias directory");

    let source = seed_v1(&source_path).await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create trusted backup before alias probes");
    source.close().await;

    for suffix in ["-wal", "-shm", "-journal"] {
        let source_name = format!("source.sqlite3{suffix}");
        let source_sidecar = canonical_parent.join(&source_name);
        let source_aliases = [
            canonical_parent.join(".").join(&source_name),
            canonical_parent
                .join("nested")
                .join("..")
                .join(&source_name),
            relative_path_from_current_dir(&source_sidecar),
        ];
        for alias in source_aliases {
            let error = create_verified_backup(&source_path, &alias)
                .await
                .expect_err("reserved source sidecar alias must not become a backup");
            let message = error.to_string();
            assert!(
                message.contains("reserved") || message.contains("sidecar"),
                "alias {alias:?} bypassed the reserved sidecar guard: {message}"
            );
        }

        let backup_name = format!("official.backup.sqlite3{suffix}");
        let backup_sidecar = canonical_parent.join(&backup_name);
        let backup_aliases = [
            canonical_parent.join(".").join(&backup_name),
            canonical_parent
                .join("nested")
                .join("..")
                .join(&backup_name),
            relative_path_from_current_dir(&backup_sidecar),
        ];
        for alias in backup_aliases {
            let error = restore_verified_backup(&backup_path, &trusted.sha256, &alias)
                .await
                .expect_err("reserved backup sidecar alias must not become a restore destination");
            let message = error.to_string();
            assert!(
                message.contains("reserved") || message.contains("sidecar"),
                "alias {alias:?} bypassed the reserved sidecar guard: {message}"
            );
        }
    }
}

async fn create_then_update_resource(pool: &sqlx::SqlitePool) {
    let owner = PrincipalId::parse("prn_owner").unwrap();
    let room = RoomId::parse("room_wire").unwrap();
    let resource = ResourceId::parse("res_brief").unwrap();
    let store = AtomicMutationStore::new(pool.clone());
    store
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
        .expect("create resource");
    store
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
        .expect("update resource");
}

#[tokio::test]
async fn backup_and_upgrade_accept_legitimate_create_then_update_history() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("create-update-v1.sqlite3");
    let v1_backup_path = directory.path().join("create-update-v1.backup.sqlite3");
    let v2_backup_path = directory.path().join("create-update-v2.backup.sqlite3");

    let pool = connect(&store_path, true).await;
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
    create_then_update_resource(&pool).await;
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
    pool.close().await;

    let v1_backup = create_verified_backup(&store_path, &v1_backup_path)
        .await
        .expect("backup must accept legitimate create+update history");
    assert_eq!(v1_backup.schema_version, 1);
    assert_eq!(v1_backup.outcome, BackupOutcome::VerifiedDurable);

    let initialization = initialize_application_store(&store_path)
        .await
        .expect("upgrade must accept legitimate create+update history");
    assert_eq!(initialization.migration.from_version, 1);
    assert_eq!(initialization.migration.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(
        initialization.migration.applied_versions,
        (2..=STORE_SCHEMA_VERSION).collect::<Vec<_>>()
    );
    let recovery = initialization
        .recovery_backup
        .expect("upgrade retains its pre-upgrade backup");
    assert_eq!(verify_backup(&recovery.path).await.unwrap(), recovery);

    let upgraded = connect_read_only(&store_path).await;
    assert_eq!(
        inspect(&upgraded).await.unwrap().version,
        STORE_SCHEMA_VERSION
    );
    let upgraded_history: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT revision FROM resource_states WHERE resource_id = 'res_brief'),
                (SELECT revision FROM room_mutation_heads WHERE room_id = 'room_wire'),
                (SELECT MAX(entity_revision) FROM durable_events WHERE room_id = 'room_wire'),
                (SELECT COUNT(*) FROM idempotency_records WHERE room_id = 'room_wire')",
    )
    .fetch_one(&upgraded)
    .await
    .expect("read upgraded create+update history");
    assert_eq!(upgraded_history, (2, 2, 2, 1));
    upgraded.close().await;

    let v2_backup = create_verified_backup(&store_path, &v2_backup_path)
        .await
        .expect("version-two backup must accept create+update history");
    assert_eq!(v2_backup.schema_version, STORE_SCHEMA_VERSION);
    assert_eq!(verify_backup(&v2_backup_path).await.unwrap(), v2_backup);
}

#[tokio::test]
async fn older_same_schema_version_two_backup_is_refused_without_discarding_newer_history() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("source-v2.sqlite3");
    let backup_path = directory.path().join("source-v2.backup.sqlite3");
    let destination_path = directory.path().join("destination-v2.sqlite3");

    let source = seed_v1(&source_path).await;
    migrate(&source).await.expect("upgrade backup source to v2");
    source.close().await;
    let trusted = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create older same-schema v2 backup");
    assert_eq!(trusted.schema_version, STORE_SCHEMA_VERSION);

    let destination = seed_v1(&destination_path).await;
    migrate(&destination)
        .await
        .expect("upgrade destination to v2");
    sqlx::raw_sql(
        "UPDATE resource_states
             SET state_json = '{\"status\":\"newer-after-backup\"}', revision = 4,
                 updated_at = '2026-01-01T00:00:04Z';
         UPDATE room_mutation_heads SET revision = 4, last_event_sequence = 2;
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_after', 'room_wire', 2, 'brief.updated', 'res_brief', 4,
             'mutation', 'prn_owner', '2026-01-01T00:00:04Z', '{\"status\":\"newer-after-backup\"}'
         );
         INSERT INTO idempotency_records (
             principal_id, room_id, operation, idempotency_key, request_fingerprint,
             resource_id, room_revision, entity_revision, first_event_sequence,
             last_event_sequence, created_at
         ) VALUES (
             'prn_owner', 'room_wire', 'brief.update', 'request-0002', zeroblob(32),
             'res_brief', 4, 4, 2, 2, '2026-01-01T00:00:04Z'
         );",
    )
    .execute(&destination)
    .await
    .expect("commit newer history after the backup");
    destination.close().await;

    let error = restore_verified_backup(&backup_path, &trusted.sha256, &destination_path)
        .await
        .expect_err("older same-schema backup must not discard newer destination history")
        .to_string();
    assert!(
        error.contains("older") && error.contains("history"),
        "unexpected same-schema restore error: {error}"
    );

    let unchanged = connect_read_only(&destination_path).await;
    assert_eq!(
        inspect(&unchanged).await.unwrap().version,
        STORE_SCHEMA_VERSION
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'"
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        "{\"status\":\"newer-after-backup\"}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM durable_events")
            .fetch_one(&unchanged)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM idempotency_records WHERE idempotency_key = 'request-0002'"
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        1
    );
    unchanged.close().await;
}

async fn create_older_revision_two_v2_backup(source_path: &Path, backup_path: &Path) -> String {
    let source = seed_v1(source_path).await;
    sqlx::raw_sql(
        "UPDATE room_mutation_heads
             SET revision = 2, last_event_sequence = 2
           WHERE room_id = 'room_wire';
         UPDATE resource_states
             SET state_json = '{\"status\":\"older-v2\"}', revision = 2,
                 updated_at = '2026-01-02T00:00:02Z'
           WHERE resource_id = 'res_brief';
         UPDATE durable_events
             SET entity_revision = 2,
                 payload_json = '{\"status\":\"older-v2\"}'
           WHERE event_id = 'evt_before';
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_older_two', 'room_wire', 2, 'brief.updated', 'res_brief', 2,
             'mutation', 'prn_owner', '2026-01-02T00:00:02Z', '{\"status\":\"older-v2\"}'
         );
         UPDATE idempotency_records
             SET room_revision = 2, entity_revision = 2,
                 first_event_sequence = 1, last_event_sequence = 2
           WHERE resource_id = 'res_brief';",
    )
    .execute(&source)
    .await
    .expect("seed older revision-two history");
    migrate(&source)
        .await
        .expect("upgrade older backup source to v2");
    source.close().await;
    let trusted = create_verified_backup(source_path, backup_path)
        .await
        .expect("create older schema-v2 backup");
    assert_eq!(trusted.schema_version, STORE_SCHEMA_VERSION);
    assert_eq!(trusted.outcome, BackupOutcome::VerifiedDurable);
    trusted.sha256
}

#[tokio::test]
async fn older_version_two_backup_is_refused_over_newer_version_one_history() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("older-source-v2.sqlite3");
    let backup_path = directory.path().join("older-v2.backup.sqlite3");
    let destination_path = directory.path().join("newer-destination-v1.sqlite3");
    let trusted_sha256 = create_older_revision_two_v2_backup(&source_path, &backup_path).await;

    let destination = seed_v1(&destination_path).await;
    sqlx::raw_sql(
        "UPDATE room_mutation_heads
             SET revision = 3, last_event_sequence = 3
           WHERE room_id = 'room_wire';
         UPDATE resource_states
             SET state_json = '{\"status\":\"newer-v1\"}', revision = 3,
                 updated_at = '2026-01-03T00:00:03Z'
           WHERE resource_id = 'res_brief';
         UPDATE durable_events
             SET entity_revision = 3,
                 payload_json = '{\"status\":\"newer-v1\"}'
           WHERE event_id = 'evt_before';
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_newer_two', 'room_wire', 2, 'brief.updated', 'res_brief', 3,
             'mutation', 'prn_owner', '2026-01-03T00:00:02Z', '{\"status\":\"newer-v1\"}'
         ), (
             'evt_newer_three', 'room_wire', 3, 'brief.updated', 'res_brief', 3,
             'mutation', 'prn_owner', '2026-01-03T00:00:03Z', '{\"status\":\"newer-v1\"}'
         );
         UPDATE idempotency_records
             SET room_revision = 3, entity_revision = 3,
                 first_event_sequence = 1, last_event_sequence = 3
           WHERE resource_id = 'res_brief';",
    )
    .execute(&destination)
    .await
    .expect("commit newer version-one history");
    destination.close().await;

    let error = restore_verified_backup(&backup_path, &trusted_sha256, &destination_path)
        .await
        .expect_err("older cross-schema backup must not discard newer destination history")
        .to_string();
    assert!(
        error.contains("older") && error.contains("history"),
        "unexpected cross-schema restore error: {error}"
    );

    let unchanged = connect_read_only(&destination_path).await;
    assert_eq!(inspect(&unchanged).await.unwrap().version, 1);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'"
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        "{\"status\":\"newer-v1\"}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM durable_events")
            .fetch_one(&unchanged)
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT last_event_sequence FROM idempotency_records
             WHERE resource_id = 'res_brief'"
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        3
    );
    unchanged.close().await;
}

#[tokio::test]
async fn pruned_newer_version_two_destination_refuses_older_backup_with_more_retained_events() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("older-unpruned-v2.sqlite3");
    let backup_path = directory.path().join("older-unpruned-v2.backup.sqlite3");
    let destination_path = directory.path().join("newer-pruned-v2.sqlite3");
    let trusted_sha256 = create_older_revision_two_v2_backup(&source_path, &backup_path).await;

    let destination = seed_v1(&destination_path).await;
    migrate(&destination)
        .await
        .expect("upgrade destination before pruning retained history");
    sqlx::raw_sql(
        "UPDATE resource_states
             SET state_json = '{\"status\":\"newer-pruned-v2\"}', revision = 3,
                 updated_at = '2026-01-04T00:00:04Z'
           WHERE resource_id = 'res_brief';
         UPDATE durable_events
             SET room_sequence = 4,
                 payload_json = '{\"status\":\"newer-pruned-v2\"}'
           WHERE event_id = 'evt_before';
         UPDATE room_mutation_heads
             SET last_event_sequence = 4
           WHERE room_id = 'room_wire';
         UPDATE idempotency_records
             SET first_event_sequence = 4, last_event_sequence = 4
           WHERE resource_id = 'res_brief';
         UPDATE durable_event_retention_floors
             SET first_retained_sequence = 4
           WHERE room_id = 'room_wire';",
    )
    .execute(&destination)
    .await
    .expect("commit newer pruned version-two history");
    destination.close().await;

    let error = restore_verified_backup(&backup_path, &trusted_sha256, &destination_path)
        .await
        .expect_err("older backup with more retained events must not discard pruned newer history")
        .to_string();
    assert!(
        error.contains("older") && error.contains("history"),
        "unexpected pruned-history restore error: {error}"
    );

    let unchanged = connect_read_only(&destination_path).await;
    assert_eq!(
        inspect(&unchanged).await.unwrap().version,
        STORE_SCHEMA_VERSION
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'"
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        "{\"status\":\"newer-pruned-v2\"}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT first_retained_sequence FROM durable_event_retention_floors
             WHERE room_id = 'room_wire'"
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        4
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM durable_events")
            .fetch_one(&unchanged)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT MIN(room_sequence) FROM durable_events")
            .fetch_one(&unchanged)
            .await
            .unwrap(),
        4
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT last_event_sequence FROM idempotency_records
             WHERE resource_id = 'res_brief'"
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        4
    );
    unchanged.close().await;
}

#[tokio::test]
async fn fully_pruned_newer_version_two_destination_refuses_older_backup() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("older-unpruned-v2.sqlite3");
    let backup_path = directory.path().join("older-unpruned-v2.backup.sqlite3");
    let destination_path = directory.path().join("newer-fully-pruned-v2.sqlite3");
    let trusted_sha256 = create_older_revision_two_v2_backup(&source_path, &backup_path).await;

    let destination = seed_v1(&destination_path).await;
    migrate(&destination)
        .await
        .expect("upgrade destination before fully pruning retained history");
    sqlx::raw_sql(
        "UPDATE resource_states
             SET state_json = '{\"status\":\"newer-fully-pruned-v2\"}', revision = 5,
                 updated_at = '2026-01-05T00:00:05Z'
           WHERE resource_id = 'res_brief';
         UPDATE room_mutation_heads
             SET revision = 5, last_event_sequence = 5
           WHERE room_id = 'room_wire';
         DELETE FROM durable_events;
         DELETE FROM idempotency_records;
         UPDATE durable_event_retention_floors
             SET first_retained_sequence = 6
           WHERE room_id = 'room_wire';",
    )
    .execute(&destination)
    .await
    .expect("commit newer fully-pruned version-two history");
    destination.close().await;

    let error = restore_verified_backup(&backup_path, &trusted_sha256, &destination_path)
        .await
        .expect_err("older backup must not replace a newer fully-pruned destination")
        .to_string();
    assert!(
        error.contains("older") && error.contains("history"),
        "unexpected fully-pruned restore error: {error}"
    );

    let unchanged = connect_read_only(&destination_path).await;
    assert_eq!(
        inspect(&unchanged).await.unwrap().version,
        STORE_SCHEMA_VERSION
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state_json FROM resource_states WHERE resource_id = 'res_brief'"
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        "{\"status\":\"newer-fully-pruned-v2\"}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT first_retained_sequence FROM durable_event_retention_floors
             WHERE room_id = 'room_wire'"
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        6
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM durable_events")
            .fetch_one(&unchanged)
            .await
            .unwrap(),
        0
    );
    unchanged.close().await;
}

async fn create_unpruned_revision_three_v2_backup(
    source_path: &Path,
    backup_path: &Path,
) -> String {
    let source = seed_v1(source_path).await;
    sqlx::raw_sql(
        "UPDATE room_mutation_heads
             SET last_event_sequence = 4
           WHERE room_id = 'room_wire';
         INSERT INTO durable_events (
             event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
             cause_kind, actor_principal_id, occurred_at, payload_json
         ) VALUES (
             'evt_retained_two', 'room_wire', 2, 'brief.updated', 'res_brief', 3,
             'mutation', 'prn_owner', '2026-01-06T00:00:02Z', '{\"status\":\"retained\"}'
         ), (
             'evt_retained_three', 'room_wire', 3, 'brief.updated', 'res_brief', 3,
             'mutation', 'prn_owner', '2026-01-06T00:00:03Z', '{\"status\":\"retained\"}'
         ), (
             'evt_retained_four', 'room_wire', 4, 'brief.updated', 'res_brief', 3,
             'mutation', 'prn_owner', '2026-01-06T00:00:04Z', '{\"status\":\"retained\"}'
         );
         UPDATE idempotency_records
             SET first_event_sequence = 1, last_event_sequence = 4
           WHERE resource_id = 'res_brief';",
    )
    .execute(&source)
    .await
    .expect("seed unpruned revision-three retained suffix");
    migrate(&source)
        .await
        .expect("upgrade unpruned backup source to v2");
    source.close().await;
    let trusted = create_verified_backup(source_path, backup_path)
        .await
        .expect("create older unpruned schema-v2 backup");
    assert_eq!(trusted.schema_version, STORE_SCHEMA_VERSION);
    assert_eq!(trusted.outcome, BackupOutcome::VerifiedDurable);
    trusted.sha256
}

#[tokio::test]
async fn pruned_legacy_version_one_destination_refuses_older_unpruned_backup() {
    let directory = TestDirectory::new();
    let source_path = directory.path().join("older-unpruned-v2.sqlite3");
    let backup_path = directory.path().join("older-unpruned-v2.backup.sqlite3");
    let destination_path = directory.path().join("newer-pruned-v1.sqlite3");
    let trusted_sha256 = create_unpruned_revision_three_v2_backup(&source_path, &backup_path).await;

    let destination = seed_v1(&destination_path).await;
    sqlx::raw_sql(
        "UPDATE durable_events
             SET room_sequence = 4,
                 payload_json = '{\"status\":\"pruned-legacy-v1\"}'
           WHERE event_id = 'evt_before';
         UPDATE room_mutation_heads
             SET last_event_sequence = 4
           WHERE room_id = 'room_wire';
         UPDATE idempotency_records
             SET first_event_sequence = 4, last_event_sequence = 4
           WHERE resource_id = 'res_brief';",
    )
    .execute(&destination)
    .await
    .expect("commit pruned legacy version-one retained suffix");
    destination.close().await;

    let error = restore_verified_backup(&backup_path, &trusted_sha256, &destination_path)
        .await
        .expect_err("older unpruned backup must not reset a pruned legacy floor")
        .to_string();
    assert!(
        error.contains("older") && error.contains("history"),
        "unexpected cross-schema pruned-floor restore error: {error}"
    );

    let unchanged = connect_read_only(&destination_path).await;
    assert_eq!(inspect(&unchanged).await.unwrap().version, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT room_sequence FROM durable_events")
            .fetch_one(&unchanged)
            .await
            .unwrap(),
        4
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT last_event_sequence FROM idempotency_records
             WHERE resource_id = 'res_brief'"
        )
        .fetch_one(&unchanged)
        .await
        .unwrap(),
        4
    );
    unchanged.close().await;
}

#[tokio::test]
async fn fully_pruned_stores_have_migration_and_backup_history_parity() {
    let directory = TestDirectory::new();
    let v2_path = directory.path().join("fully-pruned-v2.sqlite3");
    let v2_backup_path = directory.path().join("fully-pruned-v2.backup.sqlite3");
    let v1_path = directory.path().join("fully-pruned-v1.sqlite3");

    let v2 = seed_v1(&v2_path).await;
    migrate(&v2)
        .await
        .expect("upgrade fully-pruned fixture to v2");
    sqlx::raw_sql(
        "UPDATE resource_states
             SET state_json = '{\"status\":\"fully-pruned-v2\"}', revision = 5,
                 updated_at = '2026-01-07T00:00:05Z'
           WHERE resource_id = 'res_brief';
         UPDATE room_mutation_heads
             SET revision = 5, last_event_sequence = 5
           WHERE room_id = 'room_wire';
         DELETE FROM durable_events;
         DELETE FROM idempotency_records;
         UPDATE durable_event_retention_floors
             SET first_retained_sequence = 6
           WHERE room_id = 'room_wire';",
    )
    .execute(&v2)
    .await
    .expect("fully prune version-two fixture");
    v2.close().await;

    let v2_read_only = connect_read_only(&v2_path).await;
    assert_eq!(
        inspect(&v2_read_only).await.unwrap().version,
        STORE_SCHEMA_VERSION
    );
    v2_read_only.close().await;
    let v2_backup = create_verified_backup(&v2_path, &v2_backup_path)
        .await
        .expect("fully-pruned v2 must pass backup history validation");
    assert_eq!(v2_backup.schema_version, STORE_SCHEMA_VERSION);
    assert_eq!(verify_backup(&v2_backup_path).await.unwrap(), v2_backup);

    let v1 = seed_v1(&v1_path).await;
    sqlx::raw_sql(
        "UPDATE resource_states
             SET state_json = '{\"status\":\"fully-pruned-v1\"}', revision = 5,
                 updated_at = '2026-01-07T00:00:05Z'
           WHERE resource_id = 'res_brief';
         UPDATE room_mutation_heads
             SET revision = 5, last_event_sequence = 5
           WHERE room_id = 'room_wire';
         DELETE FROM durable_events;
         DELETE FROM idempotency_records;",
    )
    .execute(&v1)
    .await
    .expect("fully prune version-one fixture");
    v1.close().await;

    let v1_read_only = connect_read_only(&v1_path).await;
    assert_eq!(inspect(&v1_read_only).await.unwrap().version, 1);
    v1_read_only.close().await;
    let initialization = initialize_application_store(&v1_path)
        .await
        .expect("fully-pruned v1 must pass pre-upgrade backup validation");
    assert_eq!(initialization.migration.from_version, 1);
    assert_eq!(initialization.migration.to_version, STORE_SCHEMA_VERSION);
    let recovery = initialization
        .recovery_backup
        .expect("pre-upgrade backup retained");
    assert_eq!(recovery.schema_version, 1);
    assert_eq!(verify_backup(&recovery.path).await.unwrap(), recovery);

    let upgraded = connect_read_only(&v1_path).await;
    assert_eq!(
        inspect(&upgraded).await.unwrap().version,
        STORE_SCHEMA_VERSION
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT first_retained_sequence FROM durable_event_retention_floors
             WHERE room_id = 'room_wire'"
        )
        .fetch_one(&upgraded)
        .await
        .unwrap(),
        6
    );
    upgraded.close().await;
}

#[tokio::test]
async fn fully_pruned_v2_rejects_head_revision_exceeding_last_event_sequence() {
    let directory = TestDirectory::new();
    let artifact_path = directory.path().join("forged-fully-pruned-v2.sqlite3");

    let store = seed_v1(&artifact_path).await;
    migrate(&store).await.expect("upgrade fixture to v2");
    sqlx::raw_sql(
        "UPDATE resource_states
             SET revision = 9
           WHERE resource_id = 'res_brief';
         UPDATE room_mutation_heads
             SET revision = 9, last_event_sequence = 1
           WHERE room_id = 'room_wire';
         DELETE FROM durable_events;
         DELETE FROM idempotency_records;
         UPDATE durable_event_retention_floors
             SET first_retained_sequence = 2
           WHERE room_id = 'room_wire';",
    )
    .execute(&store)
    .await
    .expect("write forged fully-pruned v2 head revision");
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&store)
        .await
        .expect("materialize artifact");
    assert_eq!(journal, "delete");
    store.close().await;

    let error = verify_backup(&artifact_path)
        .await
        .expect_err("fully-pruned v2 with head_revision > last_event_sequence must be rejected")
        .to_string();
    assert!(
        error.contains("durable history"),
        "unexpected error for forged fully-pruned v2: {error}"
    );
}

#[tokio::test]
async fn partially_pruned_v2_with_only_unreceipted_updates_is_verified_and_bounded() {
    let directory = TestDirectory::new();
    let store_path = directory.path().join("partially-pruned-updates-v2.sqlite3");
    let backup_path = directory
        .path()
        .join("partially-pruned-updates-v2.backup.sqlite3");

    let pool = connect(&store_path, true).await;
    migrate(&pool).await.expect("initialize v2 store");
    sqlx::raw_sql(
        "INSERT INTO principals (id, kind, display_name, created_at)
             VALUES ('prn_owner', 'human', 'Desk Owner', '2026-01-01T00:00:00Z');
         INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_wire', 'prn_owner', 'Night Wire', '2026-01-01T00:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed owner and room");
    create_then_update_resource(&pool).await;
    // Prune the initial create_resource event (seq 1) and its receipt, leaving
    // only the retained unreceipted update_resource event (seq 2, entity_rev 2).
    sqlx::raw_sql(
        "DELETE FROM durable_events WHERE room_sequence < 2;
         DELETE FROM idempotency_records WHERE last_event_sequence < 2;
         UPDATE durable_event_retention_floors
            SET first_retained_sequence = 2
          WHERE room_id = 'room_wire';",
    )
    .execute(&pool)
    .await
    .expect("prune create event and receipt while retaining update suffix");
    pool.close().await;

    let backup = create_verified_backup(&store_path, &backup_path)
        .await
        .expect("partially pruned v2 room with retained unreceipted update must pass backup");
    assert_eq!(backup.schema_version, STORE_SCHEMA_VERSION);
    assert_eq!(verify_backup(&backup_path).await.unwrap(), backup);

    // Tampering head_revision above the pruned-plus-retained bound must fail.
    let tampered = connect(&backup_path, false).await;
    sqlx::raw_sql(
        "UPDATE room_mutation_heads SET revision = 5 WHERE room_id = 'room_wire';
         PRAGMA journal_mode = DELETE;",
    )
    .execute(&tampered)
    .await
    .expect("tamper head revision");
    tampered.close().await;
    assert!(
        verify_backup(&backup_path).await.is_err(),
        "forged head revision on partially pruned unreceipted room must be rejected"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn initialize_and_restore_reject_symlink_before_creating_maintenance_lock() {
    use std::os::unix::fs::symlink;

    let directory = TestDirectory::new();
    let real_target = directory.path().join("real-target.sqlite3");
    let symlink_store = directory.path().join("symlink-store.sqlite3");
    let source_path = directory.path().join("source.sqlite3");
    let backup_path = directory.path().join("source.backup.sqlite3");
    let source = seed_v1(&source_path).await;
    let backup = create_verified_backup(&source_path, &backup_path)
        .await
        .expect("create valid backup");
    source.close().await;

    let target_pool = connect(&real_target, true).await;
    migrate(&target_pool).await.expect("seed target");
    target_pool.close().await;
    symlink(&real_target, &symlink_store).expect("create symlink store path");

    let lock_path = directory
        .path()
        .join(".symlink-store.sqlite3.terminalq-maintenance.lock");

    assert!(initialize_application_store(&symlink_store).await.is_err());
    assert!(
        !lock_path.exists(),
        "initialize_application_store must reject symlink before creating maintenance lock"
    );

    assert!(
        initialize_application_store_for_runtime(&symlink_store)
            .await
            .is_err()
    );
    assert!(
        !lock_path.exists(),
        "initialize_application_store_for_runtime must reject symlink before creating maintenance lock"
    );

    assert!(
        restore_verified_backup(&backup_path, &backup.sha256, &symlink_store)
            .await
            .is_err()
    );
    assert!(
        !lock_path.exists(),
        "restore_verified_backup must reject symlink before creating maintenance lock"
    );
}
