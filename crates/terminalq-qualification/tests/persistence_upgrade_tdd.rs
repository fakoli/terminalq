//! Qualification suite for fresh migration, supported v1 -> v2 -> v3 upgrades,
//! incompatible-schema and downgrade rejection, failed-migration rollback,
//! interrupted-write recovery, restart durability, and verified backup/restore
//! (R011, R012).

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use terminalq_api::auth::AuthState;
use terminalq_api::config::{Mode, env_home};
use terminalq_api::health::{HealthStatus, LiveDependencies};
use terminalq_api::server::{
    ServerServices, initialize_services_with_ownership_and_preferences,
    router_with_auth_and_services,
};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_qualification::fixtures::{
    COLLABORATOR_PRINCIPAL, NIGHT_WIRE_ROOM_ID, OUTSIDER_PRINCIPAL, OWNER_PRINCIPAL,
    QualificationFixture, SECONDARY_ROOM_ID, SYNTHETIC_BOOTSTRAP_VALUE, SYNTHETIC_HOST,
    SYNTHETIC_ORIGIN, SyntheticPrincipal,
};
use terminalq_qualification::harness::{
    HarnessConfig, IsolatedDemoHome, SyntheticQualificationHarness,
};
use terminalq_runtime::submission::{NIGHT_WIRE_STARTER_PROMPT, ProgressSchedule};
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::events::{
    EventStore, EventStoreError, ReplayCursor, ReplayDecision, ReplayLimits, ReplayPageDecision,
};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::migrations::{self, MigrationError};
use terminalq_store::preferences::PreferenceStore;
use terminalq_store::startup::{acquire_local_ownership, open_local};
use terminalq_store::tx::{
    AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent, UpdateResourceMutation,
};
use tower::ServiceExt;

const INITIAL_MIGRATION_SQL: &str =
    include_str!("../../terminalq-store/migrations/0001_initial.sql");
const PREFERENCES_MIGRATION_SQL: &str =
    include_str!("../../terminalq-store/migrations/0002_preferences.sql");
const VERSIONED_MIGRATION_SQL: &str =
    include_str!("../../terminalq-store/schema/0002_versioned_migrations.sql");
const DISPATCH_MIGRATION_SQL: &str =
    include_str!("../../terminalq-store/migrations/0003_event_dispatch_cursors.sql");

const SQLITE_SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];
const MAX_JSON_BODY_BYTES: usize = 2 * 1024 * 1024;

static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let sequence = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tq-qual-persistence-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create isolated qualification temp directory");
        assert_ne!(
            path,
            env_home(),
            "qualification directory must not be env_home"
        );
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn connect_sqlite(path: &Path, create: bool, read_only: bool, wal: bool) -> sqlx::SqlitePool {
    let mut options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(create)
        .read_only(read_only)
        .foreign_keys(true);
    if wal && !read_only {
        options = options.journal_mode(SqliteJournalMode::Wal);
    }
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("connect sqlite test database")
}

type DurableEventRow = (
    String,
    i64,
    String,
    String,
    i64,
    String,
    Option<String>,
    String,
);

type IdempotencyRow = (String, String, String, Vec<u8>, String, i64, i64, i64, i64);

#[derive(Debug, Clone, PartialEq, Eq)]
struct CommittedHistorySnapshot {
    owner_principal_id: String,
    members: Vec<(String, String)>,
    room_revision: i64,
    last_event_sequence: i64,
    resources: Vec<(String, i64, String)>,
    events: Vec<DurableEventRow>,
    idempotency: Vec<IdempotencyRow>,
}

async fn capture_committed_history(
    pool: &sqlx::SqlitePool,
    room_id: &str,
) -> CommittedHistorySnapshot {
    let owner_principal_id: String =
        sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
            .bind(room_id)
            .fetch_one(pool)
            .await
            .expect("read room owner");

    let members: Vec<(String, String)> = sqlx::query_as(
        "SELECT principal_id, role FROM room_members WHERE room_id = ? ORDER BY principal_id",
    )
    .bind(room_id)
    .fetch_all(pool)
    .await
    .expect("read room members");

    let (room_revision, last_event_sequence): (i64, i64) = sqlx::query_as(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?",
    )
    .bind(room_id)
    .fetch_one(pool)
    .await
    .expect("read room mutation head");

    let resources: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT resource_id, revision, state_json
         FROM resource_states
         WHERE room_id = ?
         ORDER BY resource_id",
    )
    .bind(room_id)
    .fetch_all(pool)
    .await
    .expect("read resource states");

    let events: Vec<DurableEventRow> = sqlx::query_as(
        "SELECT event_id, room_sequence, event_type, entity_id, entity_revision,
                    cause_kind, actor_principal_id, payload_json
             FROM durable_events
             WHERE room_id = ?
             ORDER BY room_sequence",
    )
    .bind(room_id)
    .fetch_all(pool)
    .await
    .expect("read durable events");

    let idempotency: Vec<IdempotencyRow> = sqlx::query_as(
        "SELECT principal_id, operation, idempotency_key, request_fingerprint,
                    resource_id, room_revision, entity_revision,
                    first_event_sequence, last_event_sequence
             FROM idempotency_records
             WHERE room_id = ?
             ORDER BY principal_id, operation, idempotency_key",
    )
    .bind(room_id)
    .fetch_all(pool)
    .await
    .expect("read idempotency records");

    CommittedHistorySnapshot {
        owner_principal_id,
        members,
        room_revision,
        last_event_sequence,
        resources,
        events,
        idempotency,
    }
}

async fn seed_v1_principals_and_room(pool: &sqlx::SqlitePool) {
    sqlx::raw_sql(
        "INSERT INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner', 'human', 'Desk Owner', '2026-01-10T09:00:00Z'),
             ('prn_collab', 'human', 'Desk Collaborator', '2026-01-10T09:00:00Z'),
             ('prn_outsider', 'human', 'External Observer', '2026-01-10T09:00:00Z'),
             ('bot_editor', 'bot', 'Night Wire Editor', '2026-01-10T09:00:00Z');
         INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_wire', 'prn_owner', 'Night Wire', '2026-01-10T09:00:00Z');
         INSERT INTO room_members (room_id, principal_id, role) VALUES
             ('room_wire', 'prn_collab', 'member'),
             ('room_wire', 'bot_editor', 'member');",
    )
    .execute(pool)
    .await
    .expect("seed v1 principals, room, and memberships");
}

async fn commit_create_and_update_history(
    pool: &sqlx::SqlitePool,
    idempotency_key: &str,
    fingerprint_seed: &[u8],
) -> (Revision, Revision) {
    let owner = PrincipalId::parse("prn_owner").expect("owner id");
    let collab = PrincipalId::parse("prn_collab").expect("collab id");
    let room = RoomId::parse("room_wire").expect("room id");
    let resource = ResourceId::parse("res_brief_001").expect("resource id");
    let store = AtomicMutationStore::new(pool.clone());

    let created = store
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner,
            operation: "brief.submit".to_owned(),
            idempotency_key: IdempotencyKey::parse(idempotency_key).expect("idempotency key"),
            request_fingerprint: RequestFingerprint::from_bytes(fingerprint_seed),
            room_id: room.clone(),
            resource_id: resource.clone(),
            expected_room_revision: Some(Revision::zero()),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"filed","summary":"initial brief"}"#.to_owned(),
            occurred_at: "2026-01-10T09:01:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_brief.0001").expect("event id"),
                    "submission.filing",
                    json!({
                        "submission_id": "res_brief_001",
                        "step_id": "step_filing",
                        "label": "File brief",
                        "status": "active"
                    })
                    .to_string(),
                    "2026-01-10T09:01:00Z",
                )
                .expect("new create event"),
            ],
        })
        .await
        .expect("commit initial resource creation");
    assert!(!created.replayed());

    let updated = store
        .update_resource(UpdateResourceMutation {
            actor_principal_id: collab,
            room_id: room,
            resource_id: resource,
            expected_room_revision: Some(created.receipt().room_revision()),
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"approved","summary":"reviewed brief"}"#.to_owned(),
            occurred_at: "2026-01-10T09:02:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_brief.0002").expect("event id"),
                    "submission.filing",
                    json!({
                        "submission_id": "res_brief_001",
                        "step_id": "step_filing",
                        "label": "Approve brief",
                        "status": "complete"
                    })
                    .to_string(),
                    "2026-01-10T09:02:00Z",
                )
                .expect("new update event"),
            ],
        })
        .await
        .expect("commit resource update");

    (updated.room_revision(), updated.entity_revision())
}

async fn assert_idempotency_prevents_unsafe_retry(
    pool: &sqlx::SqlitePool,
    idempotency_key: &str,
    original_fingerprint_seed: &[u8],
    conflicting_fingerprint_seed: &[u8],
    expected_room_revision_before: i64,
    expected_event_count_before: i64,
) {
    let owner = PrincipalId::parse("prn_owner").expect("owner id");
    let room = RoomId::parse("room_wire").expect("room id");
    let resource = ResourceId::parse("res_brief_001").expect("resource id");
    let store = AtomicMutationStore::new(pool.clone());

    let replayed = store
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner.clone(),
            operation: "brief.submit".to_owned(),
            idempotency_key: IdempotencyKey::parse(idempotency_key).expect("idempotency key"),
            request_fingerprint: RequestFingerprint::from_bytes(original_fingerprint_seed),
            room_id: room.clone(),
            resource_id: resource.clone(),
            expected_room_revision: Some(Revision::zero()),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"filed","summary":"initial brief"}"#.to_owned(),
            occurred_at: "2026-01-10T09:01:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_brief.retry").expect("retry event id"),
                    "submission.filing",
                    json!({
                        "submission_id": "res_brief_001",
                        "step_id": "step_filing",
                        "label": "File brief",
                        "status": "active"
                    })
                    .to_string(),
                    "2026-01-10T09:01:00Z",
                )
                .expect("retry event"),
            ],
        })
        .await
        .expect("replaying committed idempotency key must return prior receipt");
    assert!(
        replayed.replayed(),
        "idempotent retry must be marked as replayed"
    );
    assert_eq!(replayed.receipt().resource_id(), &resource);
    assert_eq!(
        replayed.receipt().room_revision(),
        Revision::new(1).unwrap()
    );
    assert_eq!(
        replayed.receipt().entity_revision(),
        Revision::new(1).unwrap()
    );

    let conflict = store
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner,
            operation: "brief.submit".to_owned(),
            idempotency_key: IdempotencyKey::parse(idempotency_key).expect("idempotency key"),
            request_fingerprint: RequestFingerprint::from_bytes(conflicting_fingerprint_seed),
            room_id: room,
            resource_id: ResourceId::parse("res_brief_conflict").expect("conflict resource id"),
            expected_room_revision: Some(Revision::zero()),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"mutated"}"#.to_owned(),
            occurred_at: "2026-01-10T09:05:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_brief.conflict").expect("conflict event id"),
                    "submission.filing",
                    json!({
                        "submission_id": "res_brief_conflict",
                        "step_id": "step_filing",
                        "label": "Conflict",
                        "status": "active"
                    })
                    .to_string(),
                    "2026-01-10T09:05:00Z",
                )
                .expect("conflict event"),
            ],
        })
        .await;
    assert!(
        matches!(conflict, Err(MutationError::IdempotencyConflict)),
        "reusing an idempotency key with a different payload must fail closed with IdempotencyConflict, got: {conflict:?}"
    );

    let room_revision_after: i64 =
        sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = 'room_wire'")
            .fetch_one(pool)
            .await
            .expect("read room revision after retries");
    let event_count_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE room_id = 'room_wire'")
            .fetch_one(pool)
            .await
            .expect("read event count after retries");
    assert_eq!(room_revision_after, expected_room_revision_before);
    assert_eq!(event_count_after, expected_event_count_before);
}

async fn assert_ownership_and_authorization_preserved(pool: &sqlx::SqlitePool) {
    let owner = PrincipalId::parse("prn_owner").expect("owner id");
    let collab = PrincipalId::parse("prn_collab").expect("collab id");
    let outsider = PrincipalId::parse("prn_outsider").expect("outsider id");
    let room = RoomId::parse("room_wire").expect("room id");

    let mutations = AtomicMutationStore::new(pool.clone());
    let owner_snapshot = mutations
        .authorized_room_snapshot(&room, &owner)
        .await
        .expect("owner must access authorized room snapshot");
    assert_eq!(owner_snapshot.metadata().owner_principal_id(), &owner);

    let collab_snapshot = mutations
        .authorized_room_snapshot(&room, &collab)
        .await
        .expect("collaborator must access authorized room snapshot");
    assert_eq!(
        collab_snapshot.metadata().owner_principal_id(),
        owner_snapshot.metadata().owner_principal_id()
    );
    assert_eq!(
        collab_snapshot.resources().len(),
        owner_snapshot.resources().len()
    );

    let outsider_snapshot = mutations.authorized_room_snapshot(&room, &outsider).await;
    assert!(
        matches!(outsider_snapshot, Err(MutationError::ActorNotRoomMember)),
        "outsider must be denied room snapshot, got: {outsider_snapshot:?}"
    );

    let event_store = EventStore::new(pool.clone());
    event_store
        .authorize_room(&owner, &room)
        .await
        .expect("owner authorized for event replay");
    event_store
        .authorize_room(&collab, &room)
        .await
        .expect("collaborator authorized for event replay");
    let outsider_events = event_store.authorize_room(&outsider, &room).await;
    assert!(
        matches!(outsider_events, Err(EventStoreError::Unauthorized)),
        "outsider must be denied event replay, got: {outsider_events:?}"
    );

    // Ownership immutability trigger must remain enforced after upgrade/restore.
    let owner_change =
        sqlx::query("UPDATE rooms SET owner_principal_id = 'prn_collab' WHERE id = 'room_wire'")
            .execute(pool)
            .await;
    assert!(
        owner_change.is_err(),
        "room owner immutability trigger must remain active"
    );
}

// ---------------------------------------------------------------------------
// Production-equivalent verified backup & atomic restore helper
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct VerifiedBackupReceipt {
    path: PathBuf,
    sha256: String,
    bytes: u64,
    schema_version: u32,
}

#[derive(Debug)]
enum BackupQualError {
    Io(std::io::Error),
    Sqlite(sqlx::Error),
    Schema(MigrationError),
    Verification(String),
}

impl fmt::Display for BackupQualError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "backup I/O error: {err}"),
            Self::Sqlite(err) => write!(f, "backup sqlite error: {err}"),
            Self::Schema(err) => write!(f, "backup schema error: {err}"),
            Self::Verification(msg) => write!(f, "backup verification error: {msg}"),
        }
    }
}

impl From<std::io::Error> for BackupQualError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<sqlx::Error> for BackupQualError {
    fn from(err: sqlx::Error) -> Self {
        Self::Sqlite(err)
    }
}

impl From<MigrationError> for BackupQualError {
    fn from(err: MigrationError) -> Self {
        Self::Schema(err)
    }
}

fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn reject_sqlite_sidecars(path: &Path, label: &str) -> Result<(), BackupQualError> {
    for suffix in SQLITE_SIDECARS {
        let sidecar = sidecar_path(path, suffix);
        if fs::symlink_metadata(&sidecar).is_ok() {
            return Err(BackupQualError::Verification(format!(
                "{label} has unexpected SQLite sidecar {}",
                sidecar.display()
            )));
        }
    }
    Ok(())
}

fn hash_file_sha256(path: &Path) -> Result<(String, u64), BackupQualError> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok((hex, total))
}

async fn verify_backup_artifact(path: &Path) -> Result<VerifiedBackupReceipt, BackupQualError> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(BackupQualError::Verification(
            "backup artifact must be a regular file".to_owned(),
        ));
    }
    if metadata.len() == 0 {
        return Err(BackupQualError::Verification(
            "backup artifact is empty".to_owned(),
        ));
    }
    reject_sqlite_sidecars(path, "backup artifact")?;

    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .read_only(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let inspection = migrations::inspect(&pool).await;
    let schema = match inspection {
        Ok(schema) => schema,
        Err(error) => {
            pool.close().await;
            return Err(BackupQualError::Schema(error));
        }
    };
    if schema.version == 0 {
        pool.close().await;
        return Err(BackupQualError::Verification(
            "backup artifact is an uninitialized SQLite database".to_owned(),
        ));
    }
    // Validate durable event/head consistency inside the backup snapshot.
    let inconsistent_heads: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM room_mutation_heads AS heads
         LEFT JOIN (
             SELECT room_id, MAX(room_sequence) AS max_seq
             FROM durable_events
             GROUP BY room_id
         ) AS events ON events.room_id = heads.room_id
         WHERE COALESCE(events.max_seq, 0) > heads.last_event_sequence",
    )
    .fetch_one(&pool)
    .await?;
    pool.close().await;
    if inconsistent_heads != 0 {
        return Err(BackupQualError::Verification(format!(
            "backup durable event history exceeds room_mutation_heads ({inconsistent_heads} rooms)"
        )));
    }
    reject_sqlite_sidecars(path, "backup artifact")?;

    let (sha256, bytes) = hash_file_sha256(path)?;
    Ok(VerifiedBackupReceipt {
        path: path.to_path_buf(),
        sha256,
        bytes,
        schema_version: schema.version,
    })
}

async fn create_verified_backup(
    source: &Path,
    destination: &Path,
) -> Result<VerifiedBackupReceipt, BackupQualError> {
    if fs::symlink_metadata(destination).is_ok() {
        return Err(BackupQualError::Verification(
            "backup destination already exists".to_owned(),
        ));
    }
    reject_sqlite_sidecars(destination, "backup destination")?;

    let staging = destination.with_extension("staging.sqlite3");
    let _ = fs::remove_file(&staging);
    let staging_str = staging
        .to_str()
        .ok_or_else(|| BackupQualError::Verification("non-UTF-8 backup staging path".to_owned()))?;

    let options = SqliteConnectOptions::new()
        .filename(source)
        .create_if_missing(false)
        .read_only(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let source_schema = match migrations::inspect(&pool).await {
        Ok(schema) => schema,
        Err(error) => {
            pool.close().await;
            return Err(BackupQualError::Schema(error));
        }
    };
    if source_schema.version == 0 {
        pool.close().await;
        return Err(BackupQualError::Verification(
            "source store is uninitialized".to_owned(),
        ));
    }
    let vacuum_result = sqlx::query("VACUUM INTO ?")
        .bind(staging_str)
        .execute(&pool)
        .await;
    pool.close().await;
    vacuum_result?;

    let staged_receipt = verify_backup_artifact(&staging).await?;
    if staged_receipt.schema_version != source_schema.version {
        let _ = fs::remove_file(&staging);
        return Err(BackupQualError::Verification(
            "backup schema version differs from source".to_owned(),
        ));
    }
    fs::rename(&staging, destination)?;
    let published_receipt = verify_backup_artifact(destination).await?;
    if published_receipt.sha256 != staged_receipt.sha256 {
        return Err(BackupQualError::Verification(
            "published backup digest differs from verified staging snapshot".to_owned(),
        ));
    }
    Ok(published_receipt)
}

async fn restore_verified_backup(
    backup: &Path,
    expected_sha256: &str,
    destination: &Path,
    recovery_copy: &Path,
) -> Result<VerifiedBackupReceipt, BackupQualError> {
    let verified = verify_backup_artifact(backup).await?;
    if verified.sha256 != expected_sha256 {
        return Err(BackupQualError::Verification(
            "backup digest does not match trusted creation receipt".to_owned(),
        ));
    }

    // Fail closed on unsupported downgrade when destination is inspectable.
    if fs::symlink_metadata(destination).is_ok() {
        let dest_options = SqliteConnectOptions::new()
            .filename(destination)
            .create_if_missing(false)
            .read_only(true)
            .foreign_keys(true);
        if let Ok(dest_pool) = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(dest_options)
            .await
        {
            let inspected = migrations::inspect(&dest_pool).await;
            dest_pool.close().await;
            if let Ok(current) = inspected {
                if verified.schema_version < current.version {
                    return Err(BackupQualError::Verification(format!(
                        "older schema version {} cannot replace existing schema version {}",
                        verified.schema_version, current.version
                    )));
                }
            }
        }
        // Retain a pre-restore recovery snapshot of the prior store.
        let _ = fs::remove_file(recovery_copy);
        if let Ok(existing_pool) = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(destination)
                    .create_if_missing(false)
                    .read_only(true)
                    .foreign_keys(true),
            )
            .await
        {
            if let Some(recovery_str) = recovery_copy.to_str() {
                let _ = sqlx::query("VACUUM INTO ?")
                    .bind(recovery_str)
                    .execute(&existing_pool)
                    .await;
            }
            existing_pool.close().await;
        }
        if !recovery_copy.exists() {
            fs::copy(destination, recovery_copy)?;
        }
    }

    let staged_replacement = destination.with_extension("restore-staging.sqlite3");
    let _ = fs::remove_file(&staged_replacement);
    fs::copy(backup, &staged_replacement)?;
    let staged_verified = verify_backup_artifact(&staged_replacement).await?;
    if staged_verified.sha256 != expected_sha256 {
        let _ = fs::remove_file(&staged_replacement);
        return Err(BackupQualError::Verification(
            "staged restore copy digest mismatch".to_owned(),
        ));
    }

    // Remove destination SQLite sidecars before atomic replacement so stale WAL frames
    // cannot replay onto the restored database.
    for suffix in SQLITE_SIDECARS {
        let sidecar = sidecar_path(destination, suffix);
        if fs::symlink_metadata(&sidecar).is_ok() {
            fs::remove_file(&sidecar)?;
        }
    }
    fs::rename(&staged_replacement, destination)?;

    let restored = verify_backup_artifact(destination).await?;
    if restored.sha256 != expected_sha256 {
        return Err(BackupQualError::Verification(
            "restored store digest does not match verified backup".to_owned(),
        ));
    }
    Ok(restored)
}

// ---------------------------------------------------------------------------
// Restartable production HTTP + SQLite synthetic server over IsolatedDemoHome
// ---------------------------------------------------------------------------

struct RunningServer {
    services: ServerServices,
    preferences: PreferenceStore,
    event_store: EventStore,
    pool: sqlx::SqlitePool,
}

struct RestartableSyntheticServer {
    home: IsolatedDemoHome,
    running: Option<RunningServer>,
}

struct LocalHttpClient {
    router: Router,
    cookie: Option<String>,
}

struct LocalHttpResponse {
    status: StatusCode,
    body: Value,
}

impl LocalHttpClient {
    async fn bootstrap(&mut self, secret: &str) -> LocalHttpResponse {
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/session/bootstrap")
            .header(HOST, SYNTHETIC_HOST)
            .header(ORIGIN, SYNTHETIC_ORIGIN)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&json!({ "secret": secret })).expect("serialize bootstrap"),
            ))
            .expect("build bootstrap request");
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("dispatch bootstrap");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), MAX_JSON_BODY_BYTES)
            .await
            .expect("read bootstrap body");
        let body: Value = serde_json::from_slice(&bytes).expect("parse bootstrap json");
        if status == StatusCode::OK {
            assert_eq!(
                headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
                Some("no-store")
            );
            let set_cookie = headers
                .get(SET_COOKIE)
                .and_then(|v| v.to_str().ok())
                .expect("Set-Cookie header on bootstrap");
            let pair = set_cookie
                .split(';')
                .next()
                .expect("cookie pair")
                .trim()
                .to_owned();
            assert!(pair.starts_with("tq_session="));
            self.cookie = Some(pair);
        }
        LocalHttpResponse { status, body }
    }

    async fn request_json(
        &self,
        method: Method,
        path: &str,
        payload: Option<Value>,
        with_cookie: bool,
    ) -> LocalHttpResponse {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(HOST, SYNTHETIC_HOST);
        if method != Method::GET {
            builder = builder.header(ORIGIN, SYNTHETIC_ORIGIN);
        }
        if with_cookie {
            if let Some(cookie) = self.cookie.as_deref() {
                builder = builder.header(COOKIE, cookie);
            }
        }
        let request = match payload {
            Some(value) => builder
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).expect("encode json")))
                .expect("build json request"),
            None => builder.body(Body::empty()).expect("build empty request"),
        };
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("dispatch request");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), MAX_JSON_BODY_BYTES)
            .await
            .expect("read response body");
        let body: Value = serde_json::from_slice(&bytes).expect("parse response json");
        LocalHttpResponse { status, body }
    }

    async fn get_health(&self) -> LocalHttpResponse {
        self.request_json(Method::GET, "/api/v1/health", None, false)
            .await
    }

    async fn get_preferences(&self) -> LocalHttpResponse {
        self.request_json(Method::GET, "/api/v1/preferences", None, true)
            .await
    }

    async fn put_preferences(
        &self,
        last_selected_room_id: Option<&str>,
        expected_revision: Option<i64>,
    ) -> LocalHttpResponse {
        let mut obj = serde_json::Map::new();
        obj.insert(
            "last_selected_room_id".to_owned(),
            match last_selected_room_id {
                Some(id) => Value::String(id.to_owned()),
                None => Value::Null,
            },
        );
        if let Some(rev) = expected_revision {
            obj.insert("expected_revision".to_owned(), json!(rev));
        }
        self.request_json(
            Method::PUT,
            "/api/v1/preferences",
            Some(Value::Object(obj)),
            true,
        )
        .await
    }

    async fn get_room_snapshot(&self, room_id: &str) -> LocalHttpResponse {
        self.request_json(
            Method::GET,
            &format!("/api/v1/rooms/{room_id}/snapshot"),
            None,
            true,
        )
        .await
    }

    async fn submit_night_wire(
        &self,
        room_id: &str,
        prompt: &str,
        idempotency_key: &str,
        expected_revision: Option<u64>,
    ) -> LocalHttpResponse {
        let mut obj = serde_json::Map::new();
        obj.insert("prompt".to_owned(), json!(prompt));
        obj.insert("idempotency_key".to_owned(), json!(idempotency_key));
        if let Some(rev) = expected_revision {
            obj.insert("expected_revision".to_owned(), json!(rev));
        }
        self.request_json(
            Method::POST,
            &format!("/api/v1/rooms/{room_id}/submissions"),
            Some(Value::Object(obj)),
            true,
        )
        .await
    }
}

impl RestartableSyntheticServer {
    async fn boot_fresh(fixture: &QualificationFixture) -> Self {
        let home = IsolatedDemoHome::create().expect("create isolated demo home");
        let store_path = home.store_path();
        let ownership = acquire_local_ownership(&store_path).expect("acquire store ownership");
        let pool = open_local(&store_path, true)
            .await
            .expect("open and migrate fresh isolated store");
        let preferences = PreferenceStore::new(pool.clone());
        let prepared = initialize_services_with_ownership_and_preferences(
            home.config(),
            Arc::new(ownership),
            preferences.clone(),
        )
        .await
        .expect("initialize services");

        // Seed fixture principals and rooms onto the migrated store.
        for principal in &fixture.principals {
            sqlx::query(
                "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(principal.principal_id)
            .bind(principal.kind)
            .bind(principal.display_name)
            .bind("2026-01-10T09:00:00Z")
            .execute(&pool)
            .await
            .expect("seed principal");
        }
        for room_seed in &fixture.rooms {
            sqlx::query(
                "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&room_seed.room_id)
            .bind(&room_seed.owner_principal_id)
            .bind(&room_seed.title)
            .bind(&room_seed.created_at)
            .execute(&pool)
            .await
            .expect("seed room");
            for member_id in &room_seed.member_principal_ids {
                if member_id == &room_seed.owner_principal_id {
                    continue;
                }
                sqlx::query(
                    "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
                     VALUES (?, ?, 'member')",
                )
                .bind(&room_seed.room_id)
                .bind(member_id)
                .execute(&pool)
                .await
                .expect("seed room member");
            }
        }

        let services = prepared
            .start_dispatcher()
            .with_progress_schedule(ProgressSchedule::ObservationWindow(Duration::ZERO));
        let event_store = EventStore::new(pool.clone());

        Self {
            home,
            running: Some(RunningServer {
                services,
                preferences,
                event_store,
                pool,
            }),
        }
    }

    fn store_path(&self) -> PathBuf {
        self.home.store_path()
    }

    fn pool(&self) -> &sqlx::SqlitePool {
        &self.running.as_ref().expect("server running").pool
    }

    fn event_store(&self) -> &EventStore {
        &self.running.as_ref().expect("server running").event_store
    }

    async fn shutdown(&mut self) {
        if let Some(running) = self.running.take() {
            drop(running.services);
            drop(running.preferences);
            drop(running.event_store);
            running.pool.close().await;
        }
    }

    async fn reboot(&mut self) {
        assert!(self.running.is_none(), "shutdown before reboot");
        let store_path = self.home.store_path();
        let ownership = acquire_local_ownership(&store_path).expect("re-acquire store ownership");
        let pool = open_local(&store_path, false)
            .await
            .expect("reopen existing migrated store");
        let inspected = migrations::inspect(&pool)
            .await
            .expect("inspect reopened store");
        assert_eq!(inspected.version, STORE_SCHEMA_VERSION);
        let preferences = PreferenceStore::new(pool.clone());
        let prepared = initialize_services_with_ownership_and_preferences(
            self.home.config(),
            Arc::new(ownership),
            preferences.clone(),
        )
        .await
        .expect("re-initialize services");
        let services = prepared
            .start_dispatcher()
            .with_progress_schedule(ProgressSchedule::ObservationWindow(Duration::ZERO));
        let event_store = EventStore::new(pool.clone());
        self.running = Some(RunningServer {
            services,
            preferences,
            event_store,
            pool,
        });
    }

    async fn authenticated_client(&self, principal: SyntheticPrincipal) -> LocalHttpClient {
        let running = self.running.as_ref().expect("server running");
        let auth = AuthState::from_bootstrap_secret_for_principal(
            SYNTHETIC_BOOTSTRAP_VALUE,
            Mode::Synthetic,
            principal.session_principal(),
        );
        let router = router_with_auth_and_services(
            self.home.config().clone(),
            LiveDependencies::default(),
            auth,
            running.services.clone(),
        );
        let mut client = LocalHttpClient {
            router,
            cookie: None,
        };
        let resp = client.bootstrap(SYNTHETIC_BOOTSTRAP_VALUE).await;
        assert_eq!(resp.status, StatusCode::OK, "bootstrap must succeed");
        client
    }
}

async fn replay_all_events(
    event_store: &EventStore,
    principal_id: &PrincipalId,
    room_id: &RoomId,
    after_sequence: Option<i64>,
) -> Vec<Value> {
    let limits = ReplayLimits {
        event_cap: 64,
        byte_cap: 512 * 1024,
    };
    let cursor = after_sequence.map(ReplayCursor::Sequence);
    let decision = event_store
        .replay(principal_id, room_id, cursor, limits)
        .await
        .expect("open replay window");
    let window = match decision {
        ReplayDecision::Events(window) => window,
        ReplayDecision::Reset {
            reason,
            latest_sequence,
        } => panic!("unexpected replay reset {reason:?} at {latest_sequence}"),
    };
    let mut envelopes = Vec::new();
    let mut page_after = after_sequence.unwrap_or(0);
    while page_after < window.latest_sequence() {
        let page = event_store
            .replay_page(
                principal_id,
                room_id,
                page_after,
                window.latest_sequence(),
                limits,
            )
            .await
            .expect("fetch replay page");
        match page {
            ReplayPageDecision::Events(events) => {
                let batch = events.into_events();
                if batch.is_empty() {
                    break;
                }
                for event in batch {
                    page_after = event.room_sequence();
                    envelopes.push(event.envelope().expect("serialize event envelope"));
                }
            }
            ReplayPageDecision::Reset { reason } => {
                panic!("unexpected replay page reset: {reason:?}");
            }
        }
    }
    envelopes
}

// ===========================================================================
// 1. Fresh migration qualification
// ===========================================================================

#[tokio::test]
async fn fresh_migration_reaches_store_schema_version_and_is_idempotent() {
    let dir = TestDir::new("fresh");
    let store_path = dir.path().join("fresh.sqlite3");
    let pool = connect_sqlite(&store_path, true, false, true).await;

    assert_eq!(
        migrations::inspect(&pool)
            .await
            .expect("inspect empty database")
            .version,
        0
    );

    let first = migrations::migrate(&pool)
        .await
        .expect("migrate fresh store");
    assert_eq!(first.from_version, 0);
    assert_eq!(first.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(first.applied_versions, vec![1, 2, 3]);

    let user_version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&pool)
        .await
        .expect("read user_version");
    assert_eq!(user_version, i64::from(STORE_SCHEMA_VERSION));

    let ledger_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM terminalq_schema_migrations")
        .fetch_one(&pool)
        .await
        .expect("count migration ledger rows");
    assert_eq!(ledger_count, i64::from(STORE_SCHEMA_VERSION));

    // Repeated migration must be a no-op.
    let second = migrations::migrate(&pool)
        .await
        .expect("repeat migration on migrated store");
    assert_eq!(second.from_version, STORE_SCHEMA_VERSION);
    assert_eq!(second.to_version, STORE_SCHEMA_VERSION);
    assert!(second.applied_versions.is_empty());

    assert_eq!(
        migrations::inspect(&pool)
            .await
            .expect("inspect migrated store")
            .version,
        STORE_SCHEMA_VERSION
    );
    pool.close().await;

    // Also verify the isolated synthetic qualification harness boots cleanly to STORE_SCHEMA_VERSION.
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(&fixture, HarnessConfig::default())
        .await
        .expect("boot synthetic qualification harness");
    assert_eq!(harness.schema_version(), STORE_SCHEMA_VERSION);
    assert!(harness.store_path().is_file());
    assert!(!harness.live_store_path().exists());
    assert_eq!(
        migrations::inspect(harness.pool())
            .await
            .expect("inspect harness store")
            .version,
        STORE_SCHEMA_VERSION
    );
    harness.shutdown().await.expect("shutdown harness");
}

// ===========================================================================
// 2. Supported upgrades (v1 -> v3 and v2 -> v3)
// ===========================================================================

#[tokio::test]
async fn supported_v1_and_v2_upgrades_preserve_state_ownership_authorization_and_idempotency() {
    let dir = TestDir::new("upgrades");

    // --- Path A: v1 -> v3 ---
    let v1_path = dir.path().join("upgrade-v1.sqlite3");
    let v1_pool = connect_sqlite(&v1_path, true, false, true).await;
    sqlx::raw_sql(INITIAL_MIGRATION_SQL)
        .execute(&v1_pool)
        .await
        .expect("apply v1 schema");
    seed_v1_principals_and_room(&v1_pool).await;
    let (rev_before, entity_rev_before) =
        commit_create_and_update_history(&v1_pool, "upgrade-v1-key-0001", b"v1-create-fingerprint")
            .await;
    assert_eq!(rev_before, Revision::new(2).unwrap());
    assert_eq!(entity_rev_before, Revision::new(2).unwrap());

    let before_v1 = capture_committed_history(&v1_pool, "room_wire").await;
    assert_eq!(
        migrations::inspect(&v1_pool)
            .await
            .expect("inspect v1 store")
            .version,
        1
    );

    // Unbacked automatic initialization must refuse to upgrade v1 without an explicit backup.
    let unbacked = AtomicMutationStore::new(v1_pool.clone()).initialize().await;
    assert!(
        matches!(
            unbacked,
            Err(MutationError::Migration(MigrationError::BackupRequired {
                found_version: 1,
                target_version,
            })) if target_version == STORE_SCHEMA_VERSION
        ),
        "expected BackupRequired on unbacked v1 initialize, got: {unbacked:?}"
    );
    assert_eq!(
        capture_committed_history(&v1_pool, "room_wire").await,
        before_v1
    );

    // Explicit upgrade v1 -> v3.
    let report_v1 = migrations::migrate(&v1_pool)
        .await
        .expect("upgrade v1 store to v3");
    assert_eq!(report_v1.from_version, 1);
    assert_eq!(report_v1.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(report_v1.applied_versions, vec![2, 3]);
    assert_eq!(
        migrations::inspect(&v1_pool)
            .await
            .expect("inspect upgraded v1 store")
            .version,
        STORE_SCHEMA_VERSION
    );
    assert_eq!(
        capture_committed_history(&v1_pool, "room_wire").await,
        before_v1
    );

    let retention_floor: i64 = sqlx::query_scalar(
        "SELECT first_retained_sequence FROM durable_event_retention_floors WHERE room_id = 'room_wire'",
    )
    .fetch_one(&v1_pool)
    .await
    .expect("read retention floor after v1->v3 upgrade");
    assert_eq!(retention_floor, 1);

    assert_ownership_and_authorization_preserved(&v1_pool).await;
    assert_idempotency_prevents_unsafe_retry(
        &v1_pool,
        "upgrade-v1-key-0001",
        b"v1-create-fingerprint",
        b"v1-conflicting-fingerprint",
        2,
        2,
    )
    .await;
    v1_pool.close().await;

    // --- Path B: v2 -> v3 ---
    let v2_path = dir.path().join("upgrade-v2.sqlite3");
    let v2_pool = connect_sqlite(&v2_path, true, false, true).await;
    sqlx::raw_sql(INITIAL_MIGRATION_SQL)
        .execute(&v2_pool)
        .await
        .expect("apply v1 schema for v2 baseline");
    sqlx::raw_sql(PREFERENCES_MIGRATION_SQL)
        .execute(&v2_pool)
        .await
        .expect("apply preferences schema for v2 baseline");
    seed_v1_principals_and_room(&v2_pool).await;
    commit_create_and_update_history(&v2_pool, "upgrade-v2-key-0001", b"v2-create-fingerprint")
        .await;
    sqlx::raw_sql(VERSIONED_MIGRATION_SQL)
        .execute(&v2_pool)
        .await
        .expect("apply v2 versioned migrations schema");

    // Record v1 and v2 checksums in terminalq_schema_migrations and set PRAGMA user_version = 2.
    let v1_checksum = Sha256::digest(INITIAL_MIGRATION_SQL.as_bytes());
    let v2_checksum = Sha256::digest(VERSIONED_MIGRATION_SQL.as_bytes());
    sqlx::query(
        "INSERT INTO terminalq_schema_migrations (version, name, checksum) VALUES
         (1, 'initial', ?),
         (2, 'versioned_migrations', ?)",
    )
    .bind(v1_checksum.as_slice())
    .bind(v2_checksum.as_slice())
    .execute(&v2_pool)
    .await
    .expect("seed v1/v2 migration ledger");
    sqlx::query(
        "INSERT INTO user_preferences (principal_id, last_selected_room_id, revision, updated_at)
         VALUES ('prn_owner', 'room_wire', 3, '2026-01-10T09:03:00Z')",
    )
    .execute(&v2_pool)
    .await
    .expect("seed v2 user preferences");
    sqlx::query("PRAGMA user_version = 2")
        .execute(&v2_pool)
        .await
        .expect("set user_version = 2");

    assert_eq!(
        migrations::inspect(&v2_pool)
            .await
            .expect("inspect v2 store")
            .version,
        2
    );
    let before_v2 = capture_committed_history(&v2_pool, "room_wire").await;

    let report_v2 = migrations::migrate(&v2_pool)
        .await
        .expect("upgrade v2 store to v3");
    assert_eq!(report_v2.from_version, 2);
    assert_eq!(report_v2.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(report_v2.applied_versions, vec![3]);
    assert_eq!(
        migrations::inspect(&v2_pool)
            .await
            .expect("inspect upgraded v2 store")
            .version,
        STORE_SCHEMA_VERSION
    );
    assert_eq!(
        capture_committed_history(&v2_pool, "room_wire").await,
        before_v2
    );

    // Verify v2 user_preferences survived and v3 event_dispatch_cursors table was created.
    let pref_row: (Option<String>, i64) = sqlx::query_as(
        "SELECT last_selected_room_id, revision FROM user_preferences WHERE principal_id = 'prn_owner'",
    )
    .fetch_one(&v2_pool)
    .await
    .expect("read preserved v2 preference");
    assert_eq!(pref_row, (Some("room_wire".to_owned()), 3));

    let has_dispatch_table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'event_dispatch_cursors'",
    )
    .fetch_one(&v2_pool)
    .await
    .expect("check event_dispatch_cursors table");
    assert_eq!(has_dispatch_table, 1);

    assert_ownership_and_authorization_preserved(&v2_pool).await;
    assert_idempotency_prevents_unsafe_retry(
        &v2_pool,
        "upgrade-v2-key-0001",
        b"v2-create-fingerprint",
        b"v2-conflicting-fingerprint",
        2,
        2,
    )
    .await;
    v2_pool.close().await;
}

// ===========================================================================
// 3. Incompatible-schema, future-downgrade & tampered-ledger rejection
// ===========================================================================

#[tokio::test]
async fn incompatible_schema_future_downgrade_and_tampered_ledger_fail_closed_without_overwrite() {
    let dir = TestDir::new("incompatible");

    // 3a. Foreign / unknown SQLite schema must not be overwritten.
    let foreign_path = dir.path().join("foreign.sqlite3");
    let foreign_pool = connect_sqlite(&foreign_path, true, false, false).await;
    sqlx::raw_sql(
        "CREATE TABLE external_ledger (id INTEGER PRIMARY KEY, note TEXT NOT NULL);
         INSERT INTO external_ledger VALUES (1, 'do-not-overwrite');",
    )
    .execute(&foreign_pool)
    .await
    .expect("seed foreign database");
    assert!(matches!(
        migrations::inspect(&foreign_pool).await,
        Err(MigrationError::IncompatibleSchema { .. })
    ));
    assert!(matches!(
        migrations::migrate(&foreign_pool).await,
        Err(MigrationError::IncompatibleSchema { .. })
    ));
    let note: String = sqlx::query_scalar("SELECT note FROM external_ledger WHERE id = 1")
        .fetch_one(&foreign_pool)
        .await
        .expect("foreign data must remain intact");
    assert_eq!(note, "do-not-overwrite");
    foreign_pool.close().await;

    // 3b. Unsupported downgrade (future schema version = STORE_SCHEMA_VERSION + 1) fails closed
    //     without discarding post-upgrade committed work.
    let future_path = dir.path().join("future-version.sqlite3");
    let future_pool = connect_sqlite(&future_path, true, false, true).await;
    migrations::migrate(&future_pool)
        .await
        .expect("initialize v3 store");
    seed_v1_principals_and_room(&future_pool).await;
    commit_create_and_update_history(&future_pool, "post-upgrade-key-01", b"post-upgrade-fp").await;
    let before_future = capture_committed_history(&future_pool, "room_wire").await;

    let future_version = i64::from(STORE_SCHEMA_VERSION) + 1;
    sqlx::query(&format!("PRAGMA user_version = {future_version}"))
        .execute(&future_pool)
        .await
        .expect("simulate newer schema version");

    assert!(matches!(
        migrations::inspect(&future_pool).await,
        Err(MigrationError::IncompatibleSchema { found_version, .. }) if found_version == future_version
    ));
    assert!(matches!(
        migrations::migrate(&future_pool).await,
        Err(MigrationError::IncompatibleSchema { found_version, .. }) if found_version == future_version
    ));
    assert_eq!(
        capture_committed_history(&future_pool, "room_wire").await,
        before_future
    );
    let version_after: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&future_pool)
        .await
        .expect("read user_version after rejected downgrade");
    assert_eq!(version_after, future_version);
    future_pool.close().await;

    // 3c. Tampered migration ledger checksum fails closed without overwriting committed state.
    let tampered_path = dir.path().join("tampered-ledger.sqlite3");
    let tampered_pool = connect_sqlite(&tampered_path, true, false, true).await;
    migrations::migrate(&tampered_pool)
        .await
        .expect("initialize v3 store for ledger tamper check");
    seed_v1_principals_and_room(&tampered_pool).await;
    commit_create_and_update_history(&tampered_pool, "tamper-key-0001", b"tamper-fp").await;
    let before_tamper = capture_committed_history(&tampered_pool, "room_wire").await;

    let bad_checksum = vec![0xABu8; 32];
    sqlx::query("UPDATE terminalq_schema_migrations SET checksum = ? WHERE version = 3")
        .bind(bad_checksum.as_slice())
        .execute(&tampered_pool)
        .await
        .expect("tamper checksum");

    assert!(matches!(
        migrations::inspect(&tampered_pool).await,
        Err(MigrationError::IncompatibleSchema { .. })
    ));
    assert!(matches!(
        migrations::migrate(&tampered_pool).await,
        Err(MigrationError::IncompatibleSchema { .. })
    ));
    assert_eq!(
        capture_committed_history(&tampered_pool, "room_wire").await,
        before_tamper
    );
    tampered_pool.close().await;
}

// ===========================================================================
// 4. Failed migration rollback & interrupted write recovery
// ===========================================================================

#[tokio::test]
async fn failed_migration_rollback_and_interrupted_write_recovery_preserve_committed_state() {
    let dir = TestDir::new("interrupted");

    // 4a. Failed v1 -> v3 migration rolls back atomically; retry succeeds cleanly.
    let fail_path = dir.path().join("failed-upgrade.sqlite3");
    let fail_pool = connect_sqlite(&fail_path, true, false, false).await;
    sqlx::raw_sql(INITIAL_MIGRATION_SQL)
        .execute(&fail_pool)
        .await
        .expect("apply v1 schema");
    seed_v1_principals_and_room(&fail_pool).await;
    commit_create_and_update_history(&fail_pool, "rollback-key-0001", b"rollback-fp").await;
    let before_fail = capture_committed_history(&fail_pool, "room_wire").await;

    sqlx::query("VACUUM")
        .execute(&fail_pool)
        .await
        .expect("compact before page limit injection");
    let current_pages: i64 = sqlx::query_scalar("PRAGMA page_count")
        .fetch_one(&fail_pool)
        .await
        .expect("read page_count");
    let limited: i64 = sqlx::query_scalar(&format!("PRAGMA max_page_count = {current_pages}"))
        .fetch_one(&fail_pool)
        .await
        .expect("inject max_page_count");
    assert_eq!(limited, current_pages);

    let err = migrations::migrate(&fail_pool)
        .await
        .expect_err("injected page limit must fail migration");
    assert!(
        matches!(err, MigrationError::MigrationFailed { version: 2, .. }),
        "expected MigrationFailed at version 2, got: {err}"
    );
    fail_pool.close().await;

    let reopened = connect_sqlite(&fail_path, false, false, false).await;
    assert_eq!(
        migrations::inspect(&reopened)
            .await
            .expect("inspect after failed migration rollback")
            .version,
        1
    );
    assert_eq!(
        capture_committed_history(&reopened, "room_wire").await,
        before_fail
    );
    let ledger_exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'terminalq_schema_migrations'",
    )
    .fetch_one(&reopened)
    .await
    .expect("check ledger rollback");
    assert_eq!(ledger_exists, 0);

    // Retry upgrade without the artificial page cap -> succeeds cleanly.
    let retried = migrations::migrate(&reopened)
        .await
        .expect("retry migration after rollback");
    assert_eq!(retried.from_version, 1);
    assert_eq!(retried.to_version, STORE_SCHEMA_VERSION);
    assert_eq!(
        capture_committed_history(&reopened, "room_wire").await,
        before_fail
    );
    assert_idempotency_prevents_unsafe_retry(
        &reopened,
        "rollback-key-0001",
        b"rollback-fp",
        b"rollback-conflict-fp",
        2,
        2,
    )
    .await;
    reopened.close().await;

    // 4b. Interrupted uncommitted WAL write rolls back cleanly without corrupting committed state.
    let wal_path = dir.path().join("interrupted-wal.sqlite3");
    let wal_pool = connect_sqlite(&wal_path, true, false, true).await;
    migrations::migrate(&wal_pool)
        .await
        .expect("migrate WAL store");
    seed_v1_principals_and_room(&wal_pool).await;
    commit_create_and_update_history(&wal_pool, "wal-committed-0001", b"wal-committed-fp").await;
    let committed_before_crash = capture_committed_history(&wal_pool, "room_wire").await;

    {
        let mut tx = wal_pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin uncommitted write transaction");
        sqlx::query(
            "UPDATE resource_states
             SET state_json = '{\"status\":\"uncommitted_crash\"}', revision = 99
             WHERE resource_id = 'res_brief_001'",
        )
        .execute(&mut *tx)
        .await
        .expect("stage uncommitted resource update");
        sqlx::query(
            "INSERT INTO durable_events (
                 event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
                 cause_kind, actor_principal_id, occurred_at, payload_json
             ) VALUES (
                 'evt_uncommitted.99', 'room_wire', 99, 'submission.filing', 'res_brief_001', 99,
                 'mutation', 'prn_owner', '2026-01-10T09:99:00Z', '{\"status\":\"crash\"}'
             )",
        )
        .execute(&mut *tx)
        .await
        .expect("stage uncommitted durable event");
        // Drop `tx` without committing to simulate an interrupted write.
    }
    wal_pool.close().await;

    let recovered_pool = connect_sqlite(&wal_path, false, false, true).await;
    assert_eq!(
        migrations::inspect(&recovered_pool)
            .await
            .expect("inspect recovered WAL store")
            .version,
        STORE_SCHEMA_VERSION
    );
    assert_eq!(
        capture_committed_history(&recovered_pool, "room_wire").await,
        committed_before_crash
    );
    assert_ownership_and_authorization_preserved(&recovered_pool).await;
    assert_idempotency_prevents_unsafe_retry(
        &recovered_pool,
        "wal-committed-0001",
        b"wal-committed-fp",
        b"wal-conflict-fp",
        2,
        2,
    )
    .await;
    recovered_pool.close().await;

    // 4c. Interrupted gated Night Wire submission leaves committed staged progress intact and
    //     consistent between authorized snapshot and durable event replay (R011).
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let harness = SyntheticQualificationHarness::boot(
        &fixture,
        HarnessConfig::default().with_gated_submissions(),
    )
    .await
    .expect("boot gated synthetic harness");
    let owner = harness
        .authenticated_client(OWNER_PRINCIPAL)
        .await
        .expect("authenticate owner");
    let inflight = owner.spawn_night_wire_submission(
        NIGHT_WIRE_ROOM_ID,
        NIGHT_WIRE_STARTER_PROMPT,
        "interrupted-gated-0001",
        Some(0),
    );

    // Wait until staged progress is durably committed to SQLite before interrupting.
    let mut staged_events = Vec::new();
    for _ in 0..80 {
        staged_events = harness
            .durable_event_envelopes(NIGHT_WIRE_ROOM_ID)
            .await
            .expect("read staged durable events");
        if !staged_events.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        !staged_events.is_empty(),
        "gated submission must durably persist staged progress before interruption"
    );

    // Abort the in-flight HTTP task before releasing the progress gate.
    inflight.abort();
    let _ = inflight.await;

    assert_eq!(
        migrations::inspect(harness.pool())
            .await
            .expect("inspect store after interrupted submission")
            .version,
        STORE_SCHEMA_VERSION
    );
    let snapshot_after_interrupt = owner
        .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
        .await
        .expect("read authorized snapshot after interruption");
    assert_eq!(snapshot_after_interrupt.status, StatusCode::OK);
    let replayed = replay_all_events(
        harness.event_store(),
        &PrincipalId::parse(OWNER_PRINCIPAL.principal_id).unwrap(),
        &RoomId::parse(NIGHT_WIRE_ROOM_ID).unwrap(),
        None,
    )
    .await;
    assert_eq!(replayed.len(), staged_events.len());
    assert_eq!(replayed, staged_events);
    harness.shutdown().await.expect("shutdown gated harness");
}

// ===========================================================================
// 5. Restart durability (production HTTP/REST + SQLite WAL restart)
// ===========================================================================

#[tokio::test]
async fn restart_durability_converges_snapshots_replay_preferences_and_idempotency() {
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let mut server = RestartableSyntheticServer::boot_fresh(&fixture).await;

    let owner = server.authenticated_client(OWNER_PRINCIPAL).await;
    let collab = server.authenticated_client(COLLABORATOR_PRINCIPAL).await;
    let outsider = server.authenticated_client(OUTSIDER_PRINCIPAL).await;

    // Update owner preferences and commit two Night Wire submissions.
    let init_prefs = owner.get_preferences().await;
    assert_eq!(init_prefs.status, StatusCode::OK);
    let init_rev = init_prefs.body["revision"]
        .as_i64()
        .expect("initial pref revision");
    let updated_prefs = owner
        .put_preferences(Some(SECONDARY_ROOM_ID), Some(init_rev))
        .await;
    assert_eq!(updated_prefs.status, StatusCode::OK);
    let pref_rev_before = updated_prefs.body["revision"]
        .as_i64()
        .expect("updated pref revision");

    let first_submit = owner
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "restart-owner-key-0001",
            Some(0),
        )
        .await;
    assert_eq!(first_submit.status, StatusCode::OK);

    let first_rev = first_submit.body["revision"]
        .as_u64()
        .expect("room revision after first submit");
    let second_submit = collab
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            "Verify overnight liquidity conditions for the desk.",
            "restart-collab-key-0002",
            Some(first_rev),
        )
        .await;
    assert_eq!(second_submit.status, StatusCode::OK);

    let outsider_before = outsider.get_room_snapshot(NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(outsider_before.status, StatusCode::NOT_FOUND);
    let outsider_submit_before = outsider
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "outsider-restart-denied-01",
            Some(0),
        )
        .await;
    assert_eq!(outsider_submit_before.status, StatusCode::FORBIDDEN);

    let owner_snapshot_before = owner.get_room_snapshot(NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(owner_snapshot_before.status, StatusCode::OK);
    let collab_snapshot_before = collab.get_room_snapshot(NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(collab_snapshot_before.status, StatusCode::OK);

    let owner_id = PrincipalId::parse(OWNER_PRINCIPAL.principal_id).unwrap();
    let collab_id = PrincipalId::parse(COLLABORATOR_PRINCIPAL.principal_id).unwrap();
    let outsider_id = PrincipalId::parse(OUTSIDER_PRINCIPAL.principal_id).unwrap();
    let room_id = RoomId::parse(NIGHT_WIRE_ROOM_ID).unwrap();

    let events_before = replay_all_events(server.event_store(), &owner_id, &room_id, None).await;
    assert!(
        events_before.len() >= 2,
        "expected durable events from committed submissions"
    );
    let history_before = capture_committed_history(server.pool(), NIGHT_WIRE_ROOM_ID).await;

    // Drop all pre-restart HTTP clients so every Router/ServerServices clone releases
    // `LocalStoreOwnership`, then shut down and reboot against the exact same SQLite file.
    drop(owner);
    drop(collab);
    drop(outsider);
    server.shutdown().await;
    server.reboot().await;

    let owner_after = server.authenticated_client(OWNER_PRINCIPAL).await;
    let collab_after = server.authenticated_client(COLLABORATOR_PRINCIPAL).await;
    let outsider_after = server.authenticated_client(OUTSIDER_PRINCIPAL).await;

    let health = owner_after.get_health().await;
    assert_eq!(health.status, StatusCode::OK);
    assert_eq!(health.body["status"], HealthStatus::Ready.as_str());
    assert_eq!(health.body["schema_version"], STORE_SCHEMA_VERSION);
    assert_eq!(health.body["synthetic_isolated"], true);

    let prefs_after = owner_after.get_preferences().await;
    assert_eq!(prefs_after.status, StatusCode::OK);
    assert_eq!(prefs_after.body["last_selected_room_id"], SECONDARY_ROOM_ID);
    assert_eq!(prefs_after.body["revision"], pref_rev_before);

    let owner_snapshot_after = owner_after.get_room_snapshot(NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(owner_snapshot_after.status, StatusCode::OK);
    assert_eq!(owner_snapshot_after.body, owner_snapshot_before.body);

    let collab_snapshot_after = collab_after.get_room_snapshot(NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(collab_snapshot_after.status, StatusCode::OK);
    assert_eq!(collab_snapshot_after.body, collab_snapshot_before.body);

    let outsider_snapshot_after = outsider_after.get_room_snapshot(NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(outsider_snapshot_after.status, StatusCode::NOT_FOUND);
    let outsider_submit_after = outsider_after
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "outsider-restart-denied-02",
            Some(0),
        )
        .await;
    assert_eq!(outsider_submit_after.status, StatusCode::FORBIDDEN);
    assert!(matches!(
        server
            .event_store()
            .authorize_room(&outsider_id, &room_id)
            .await,
        Err(EventStoreError::Unauthorized)
    ));

    // Replay from cursor 0 and from cursor 1 must converge with pre-restart durable events.
    let events_after = replay_all_events(server.event_store(), &collab_id, &room_id, None).await;
    assert_eq!(events_after, events_before);
    let partial_replay =
        replay_all_events(server.event_store(), &owner_id, &room_id, Some(1)).await;
    assert_eq!(partial_replay, events_before[1..].to_vec());

    // Re-submitting committed idempotency key after restart replays without duplicating work;
    // conflicting payload with the same key fails closed with 409 Conflict.
    let replayed_submit = owner_after
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "restart-owner-key-0001",
            Some(0),
        )
        .await;
    assert_eq!(replayed_submit.status, StatusCode::OK);
    assert_eq!(
        replayed_submit.body, first_submit.body,
        "idempotent replay after restart must return the exact prior SubmissionResult"
    );

    let conflicting_submit = owner_after
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            "Different payload reusing committed key after restart.",
            "restart-owner-key-0001",
            Some(0),
        )
        .await;
    assert_eq!(conflicting_submit.status, StatusCode::CONFLICT);
    assert_eq!(
        conflicting_submit.body["code"],
        "conflicting_idempotency_key"
    );

    assert_eq!(
        capture_committed_history(server.pool(), NIGHT_WIRE_ROOM_ID).await,
        history_before
    );
    server.shutdown().await;
}

// ===========================================================================
// 6. Verified backup creation, tamper rejection & atomic restore
// ===========================================================================

#[tokio::test]
async fn verified_backup_and_restore_preserve_state_ownership_authorization_and_idempotency() {
    let fixture = QualificationFixture::night_wire_default().expect("default fixture");
    let mut server = RestartableSyntheticServer::boot_fresh(&fixture).await;
    let backup_dir = TestDir::new("backup-restore");

    let owner = server.authenticated_client(OWNER_PRINCIPAL).await;
    let collab = server.authenticated_client(COLLABORATOR_PRINCIPAL).await;
    let outsider = server.authenticated_client(OUTSIDER_PRINCIPAL).await;

    // Establish committed state, preferences, authorization, and idempotency history.
    let init_prefs = owner.get_preferences().await;
    let init_rev = init_prefs.body["revision"].as_i64().unwrap();
    let pref_resp = owner
        .put_preferences(Some(SECONDARY_ROOM_ID), Some(init_rev))
        .await;
    assert_eq!(pref_resp.status, StatusCode::OK);
    let backup_pref_rev = pref_resp.body["revision"].as_i64().unwrap();

    let backed_up_submit = owner
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "backup-anchor-key-0001",
            Some(0),
        )
        .await;
    assert_eq!(backed_up_submit.status, StatusCode::OK);
    let rev_at_backup = backed_up_submit.body["revision"]
        .as_u64()
        .expect("room revision at backup");

    let snapshot_at_backup = owner.get_room_snapshot(NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(snapshot_at_backup.status, StatusCode::OK);
    assert_eq!(
        outsider.get_room_snapshot(NIGHT_WIRE_ROOM_ID).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        outsider
            .submit_night_wire(
                NIGHT_WIRE_ROOM_ID,
                NIGHT_WIRE_STARTER_PROMPT,
                "outsider-backup-denied-01",
                Some(0),
            )
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let owner_id = PrincipalId::parse(OWNER_PRINCIPAL.principal_id).unwrap();
    let room_id = RoomId::parse(NIGHT_WIRE_ROOM_ID).unwrap();
    let events_at_backup = replay_all_events(server.event_store(), &owner_id, &room_id, None).await;
    let history_at_backup = capture_committed_history(server.pool(), NIGHT_WIRE_ROOM_ID).await;

    // Create and verify backup while WAL store is active.
    let backup_path = backup_dir.path().join("verified-backup.sqlite3");
    let receipt = create_verified_backup(&server.store_path(), &backup_path)
        .await
        .expect("create verified backup");
    assert_eq!(receipt.schema_version, STORE_SCHEMA_VERSION);
    assert!(receipt.bytes > 0);
    assert_eq!(receipt.sha256.len(), 64);

    let re_verified = verify_backup_artifact(&backup_path)
        .await
        .expect("re-verify published backup");
    assert_eq!(re_verified, receipt);

    // Negative verification checks:
    // 6a. Tampered backup fails verification and is rejected by restore.
    let tampered_backup = backup_dir.path().join("tampered-backup.sqlite3");
    fs::copy(&backup_path, &tampered_backup).expect("copy backup for tampering");
    {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&tampered_backup)
            .expect("open tampered copy");
        file.seek(SeekFrom::Start(0)).expect("seek header");
        file.write_all(b"CORRUPTED_HEADER").expect("corrupt header");
    }
    assert!(
        verify_backup_artifact(&tampered_backup).await.is_err(),
        "corrupted backup must fail verification"
    );

    // 6b. Stale -wal sidecar next to backup fails verification.
    let sidecar_backup = backup_dir.path().join("sidecar-backup.sqlite3");
    fs::copy(&backup_path, &sidecar_backup).expect("copy backup for sidecar check");
    fs::write(sidecar_path(&sidecar_backup, "-wal"), b"stale-wal").expect("create stale -wal");
    assert!(
        verify_backup_artifact(&sidecar_backup).await.is_err(),
        "backup with SQLite -wal sidecar must fail verification"
    );

    // 6c. Uninitialized v0 SQLite database fails backup verification.
    let empty_db = backup_dir.path().join("empty-v0.sqlite3");
    let empty_pool = connect_sqlite(&empty_db, true, false, false).await;
    sqlx::query("PRAGMA user_version = 0")
        .execute(&empty_pool)
        .await
        .expect("touch empty db");
    empty_pool.close().await;
    assert!(
        verify_backup_artifact(&empty_db).await.is_err(),
        "uninitialized v0 database must fail backup verification"
    );

    // Diverge the live store after backup (new submission + preference change).
    let post_backup_submit = collab
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            "Post-backup work that should be rolled back on restore.",
            "post-backup-diverge-0002",
            Some(rev_at_backup),
        )
        .await;
    assert_eq!(post_backup_submit.status, StatusCode::OK);
    let diverged_prefs = owner
        .put_preferences(Some(NIGHT_WIRE_ROOM_ID), Some(backup_pref_rev))
        .await;
    assert_eq!(diverged_prefs.status, StatusCode::OK);
    let diverged_history = capture_committed_history(server.pool(), NIGHT_WIRE_ROOM_ID).await;
    assert_ne!(diverged_history, history_at_backup);

    // Drop all pre-restore HTTP clients so every Router/ServerServices clone releases
    // `LocalStoreOwnership`, then shut down active server before restore.
    drop(owner);
    drop(collab);
    drop(outsider);
    server.shutdown().await;

    // 6d. Digest mismatch must fail closed without touching the active store.
    let wrong_digest = "0".repeat(64);
    let unused_recovery = backup_dir.path().join("unused-recovery.sqlite3");
    let wrong_restore = restore_verified_backup(
        &backup_path,
        &wrong_digest,
        &server.store_path(),
        &unused_recovery,
    )
    .await;
    assert!(
        wrong_restore.is_err(),
        "mismatched expected SHA-256 digest must fail restore"
    );
    assert!(!unused_recovery.exists());

    // 6e. Verified restore replaces diverged store atomically and retains pre-restore recovery copy.
    let recovery_copy = backup_dir.path().join("pre-restore-recovery.sqlite3");
    let restored_receipt = restore_verified_backup(
        &backup_path,
        &receipt.sha256,
        &server.store_path(),
        &recovery_copy,
    )
    .await
    .expect("restore verified backup");
    assert_eq!(restored_receipt.sha256, receipt.sha256);
    assert_eq!(restored_receipt.schema_version, STORE_SCHEMA_VERSION);
    assert!(
        recovery_copy.is_file(),
        "pre-restore recovery copy must be retained"
    );

    // Verify recovery copy retained the diverged post-backup history.
    let recovery_pool = connect_sqlite(&recovery_copy, false, true, false).await;
    assert_eq!(
        capture_committed_history(&recovery_pool, NIGHT_WIRE_ROOM_ID).await,
        diverged_history
    );
    recovery_pool.close().await;

    // Reboot production server on the restored store and verify exact pre-backup convergence.
    server.reboot().await;
    let owner_restored = server.authenticated_client(OWNER_PRINCIPAL).await;
    let collab_restored = server.authenticated_client(COLLABORATOR_PRINCIPAL).await;
    let outsider_restored = server.authenticated_client(OUTSIDER_PRINCIPAL).await;

    let restored_prefs = owner_restored.get_preferences().await;
    assert_eq!(restored_prefs.status, StatusCode::OK);
    assert_eq!(
        restored_prefs.body["last_selected_room_id"],
        SECONDARY_ROOM_ID
    );
    assert_eq!(restored_prefs.body["revision"], backup_pref_rev);

    let restored_snapshot = owner_restored.get_room_snapshot(NIGHT_WIRE_ROOM_ID).await;
    assert_eq!(restored_snapshot.status, StatusCode::OK);
    assert_eq!(restored_snapshot.body, snapshot_at_backup.body);
    assert_eq!(
        collab_restored
            .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        outsider_restored
            .get_room_snapshot(NIGHT_WIRE_ROOM_ID)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        outsider_restored
            .submit_night_wire(
                NIGHT_WIRE_ROOM_ID,
                NIGHT_WIRE_STARTER_PROMPT,
                "outsider-restore-denied-02",
                Some(0),
            )
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    let restored_events = replay_all_events(server.event_store(), &owner_id, &room_id, None).await;
    assert_eq!(restored_events, events_at_backup);
    assert_eq!(
        capture_committed_history(server.pool(), NIGHT_WIRE_ROOM_ID).await,
        history_at_backup
    );

    // Execution & idempotency history preserved across restore prevents unsafe retries.
    let replayed = owner_restored
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            NIGHT_WIRE_STARTER_PROMPT,
            "backup-anchor-key-0001",
            Some(0),
        )
        .await;
    assert_eq!(replayed.status, StatusCode::OK);
    assert_eq!(
        replayed.body, backed_up_submit.body,
        "idempotent replay after restore must return the exact prior SubmissionResult"
    );

    let conflict = owner_restored
        .submit_night_wire(
            NIGHT_WIRE_ROOM_ID,
            "Conflicting payload after backup restore.",
            "backup-anchor-key-0001",
            Some(0),
        )
        .await;
    assert_eq!(conflict.status, StatusCode::CONFLICT);
    assert_eq!(conflict.body["code"], "conflicting_idempotency_key");
    assert_eq!(
        capture_committed_history(server.pool(), NIGHT_WIRE_ROOM_ID).await,
        history_at_backup
    );

    server.shutdown().await;
}

// ===========================================================================
// 7. Unsupported downgrade via restore fails closed without discarding post-upgrade work
// ===========================================================================

#[tokio::test]
async fn restore_rejects_unsupported_downgrade_without_discarding_post_upgrade_work() {
    let dir = TestDir::new("downgrade-restore");
    let store_path = dir.path().join("store.sqlite3");
    let v1_backup_path = dir.path().join("verified-v1-backup.sqlite3");
    let recovery_path = dir.path().join("should-not-overwrite.sqlite3");

    // Create a v1 store, seed committed state, and take a verified v1 backup.
    let pool = connect_sqlite(&store_path, true, false, false).await;
    sqlx::raw_sql(INITIAL_MIGRATION_SQL)
        .execute(&pool)
        .await
        .expect("apply v1 schema");
    seed_v1_principals_and_room(&pool).await;
    commit_create_and_update_history(&pool, "pre-upgrade-key-0001", b"pre-upgrade-fp").await;
    pool.close().await;

    let v1_receipt = create_verified_backup(&store_path, &v1_backup_path)
        .await
        .expect("create verified v1 backup");
    assert_eq!(v1_receipt.schema_version, 1);

    // Upgrade the active store to v3 and commit post-upgrade work.
    let upgraded_pool = connect_sqlite(&store_path, false, false, true).await;
    let report = migrations::migrate(&upgraded_pool)
        .await
        .expect("upgrade store to v3");
    assert_eq!(report.to_version, STORE_SCHEMA_VERSION);

    let owner = PrincipalId::parse("prn_owner").unwrap();
    let room = RoomId::parse("room_wire").unwrap();
    let post_upgrade_resource = ResourceId::parse("res_post_upgrade_002").unwrap();
    let mutations = AtomicMutationStore::new(upgraded_pool.clone());
    let post_upgrade = mutations
        .create_resource(CreateResourceMutation {
            actor_principal_id: owner,
            operation: "brief.submit".to_owned(),
            idempotency_key: IdempotencyKey::parse("post-upgrade-key-0002").unwrap(),
            request_fingerprint: RequestFingerprint::from_bytes(b"post-upgrade-fp"),
            room_id: room,
            resource_id: post_upgrade_resource,
            expected_room_revision: Some(Revision::new(2).unwrap()),
            unmatchable_expected_room_revision: None,
            final_room_revision_json_pointer: None,
            state_json: r#"{"status":"post_upgrade_committed"}"#.to_owned(),
            occurred_at: "2026-01-10T10:00:00Z".to_owned(),
            events: vec![
                NewEvent::new(
                    EventId::parse("evt_post_upgrade.0003").unwrap(),
                    "submission.filing",
                    json!({
                        "submission_id": "res_post_upgrade_002",
                        "step_id": "step_filing",
                        "label": "Post-upgrade brief",
                        "status": "complete"
                    })
                    .to_string(),
                    "2026-01-10T10:00:00Z",
                )
                .unwrap(),
            ],
        })
        .await
        .expect("commit post-upgrade work");
    assert_eq!(
        post_upgrade.receipt().room_revision(),
        Revision::new(3).unwrap()
    );
    let post_upgrade_history = capture_committed_history(&upgraded_pool, "room_wire").await;
    upgraded_pool.close().await;

    // Attempting to restore the older v1 backup over the v3 store must fail closed.
    let downgrade_result = restore_verified_backup(
        &v1_backup_path,
        &v1_receipt.sha256,
        &store_path,
        &recovery_path,
    )
    .await;
    match downgrade_result {
        Err(BackupQualError::Verification(message)) => {
            assert!(
                message.contains("older schema version 1 cannot replace existing schema version 3"),
                "unexpected downgrade rejection message: {message}"
            );
        }
        other => panic!("expected downgrade verification failure, got: {other:?}"),
    }
    assert!(
        !recovery_path.exists(),
        "rejected downgrade must not replace or mutate destination"
    );

    // Reopen active store and verify v3 schema and all post-upgrade work remain intact.
    let reopened = connect_sqlite(&store_path, false, false, true).await;
    assert_eq!(
        migrations::inspect(&reopened)
            .await
            .expect("inspect v3 store after rejected downgrade")
            .version,
        STORE_SCHEMA_VERSION
    );
    assert_eq!(
        capture_committed_history(&reopened, "room_wire").await,
        post_upgrade_history
    );
    assert_ownership_and_authorization_preserved(&reopened).await;
    reopened.close().await;
}

// Compile-time guard that all 4 store SQL files remain embedded and referenced.
#[test]
fn store_migration_sql_sources_are_non_empty() {
    let sources: BTreeMap<&str, &str> = BTreeMap::from([
        ("0001_initial", INITIAL_MIGRATION_SQL),
        ("0002_preferences", PREFERENCES_MIGRATION_SQL),
        ("0002_versioned_migrations", VERSIONED_MIGRATION_SQL),
        ("0003_event_dispatch_cursors", DISPATCH_MIGRATION_SQL),
    ]);
    for (name, sql) in sources {
        assert!(!sql.trim().is_empty(), "{name} SQL must not be empty");
    }
}
