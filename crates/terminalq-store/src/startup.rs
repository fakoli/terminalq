//! Production SQLite opening, initial migration and local owner seed.

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::fs::OpenOptions;
use std::path::Path;

const INITIAL_MIGRATION: &str = include_str!("../migrations/0001_initial.sql");

/// Opens the private local database and installs the current foundation schema.
/// Synthetic startup also seeds the deterministic owner and Night Wire room used
/// by the local browser contract.
pub async fn open_local(path: &Path, seed_night_wire: bool) -> Result<SqlitePool, sqlx::Error> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(path).map_err(sqlx::Error::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(sqlx::Error::Io)?;
    }
    drop(file);

    let connect = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal);
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(connect)
        .await?;

    let initialized: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'principals')",
    )
    .fetch_one(&pool)
    .await?;
    if !initialized {
        sqlx::raw_sql(INITIAL_MIGRATION).execute(&pool).await?;
    }
    validate_schema(&pool).await?;

    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_owner_human', 'human', 'Local Owner', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await?;
    if seed_night_wire {
        sqlx::query(
            "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
             VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await?;
    }
    Ok(pool)
}

async fn validate_schema(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(pool)
        .await?;
    if version != i64::from(crate::STORE_SCHEMA_VERSION) {
        return Err(sqlx::Error::Protocol(format!(
            "incompatible store schema version {version}; expected {}",
            crate::STORE_SCHEMA_VERSION
        )));
    }
    let integrity: String = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_one(pool)
        .await?;
    if integrity != "ok" {
        return Err(sqlx::Error::Protocol(
            "local store integrity check failed".to_owned(),
        ));
    }
    let table_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema \
         WHERE type = 'table' AND name IN ( \
             'principals', 'rooms', 'room_members', 'resources', \
             'room_mutation_heads', 'event_dispatch_cursors', 'resource_states', \
             'durable_events', 'idempotency_records' \
         )",
    )
    .fetch_one(pool)
    .await?;
    if table_count != 9 {
        return Err(sqlx::Error::Protocol(
            "local store schema is partial or incompatible".to_owned(),
        ));
    }

    // Resolve every column used by startup, authorization, replay and dispatch
    // before the listener or browser is made visible.
    for probe in [
        "SELECT id, kind, display_name, created_at FROM principals LIMIT 0",
        "SELECT id, owner_principal_id, title, created_at FROM rooms LIMIT 0",
        "SELECT room_id, principal_id, role FROM room_members LIMIT 0",
        "SELECT id, owner_principal_id, room_id, created_at FROM resources LIMIT 0",
        "SELECT room_id, revision, last_event_sequence FROM room_mutation_heads LIMIT 0",
        "SELECT room_id, last_dispatched_sequence FROM event_dispatch_cursors LIMIT 0",
        "SELECT resource_id, room_id, revision, state_json, updated_at FROM resource_states LIMIT 0",
        "SELECT event_id, room_id, room_sequence, event_type, entity_id, entity_revision, cause_kind, actor_principal_id, occurred_at, payload_json FROM durable_events LIMIT 0",
        "SELECT principal_id, room_id, operation, idempotency_key, request_fingerprint, resource_id, room_revision, entity_revision, first_event_sequence, last_event_sequence, created_at FROM idempotency_records LIMIT 0",
    ] {
        sqlx::query(probe).fetch_optional(pool).await?;
    }
    Ok(())
}
