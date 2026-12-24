//! Production SQLite opening, initial migration and local owner seed.

use fs2::FileExt;
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

static MIGRATOR: Migrator = sqlx::migrate!();

const CORE_TABLES: &[&str] = &[
    "principals",
    "rooms",
    "room_members",
    "resources",
    "room_mutation_heads",
    "event_dispatch_cursors",
    "resource_states",
    "durable_events",
    "idempotency_records",
];
const CURRENT_TABLES: &[&str] = &["user_preferences", "room_snapshots"];
const REQUIRED_INDEXES: &[(&str, &str)] = &[
    ("rooms_owner_principal_idx", "rooms"),
    ("room_members_principal_idx", "room_members"),
    ("resources_owner_principal_idx", "resources"),
    ("resources_room_idx", "resources"),
    ("resources_id_room_scope_idx", "resources"),
    ("resource_states_room_idx", "resource_states"),
];
const CURRENT_INDEXES: &[(&str, &str)] = &[("user_preferences_last_room_idx", "user_preferences")];
const REQUIRED_TRIGGERS: &[(&str, &str)] = &[
    ("rooms_owner_is_human", "rooms"),
    ("rooms_owner_immutable", "rooms"),
    ("rooms_owner_membership", "rooms"),
    (
        "room_members_role_owner_only_for_room_owner",
        "room_members",
    ),
    ("room_members_protect_owner_delete", "room_members"),
    ("room_members_protect_owner_update", "room_members"),
    (
        "room_members_role_owner_only_for_room_owner_update",
        "room_members",
    ),
    ("room_members_owner_role_on_update", "room_members"),
    ("principals_kind_immutable", "principals"),
    ("principals_id_immutable_update", "principals"),
    ("principals_no_replace_kind_mutation", "principals"),
    (
        "principals_room_owner_must_be_human_on_insert",
        "principals",
    ),
    ("room_members_owner_role_on_insert", "room_members"),
    ("rooms_no_replace_owner_change", "rooms"),
    ("resources_no_replace_scope_change", "resources"),
    ("resources_scope_immutable_update", "resources"),
    ("resources_id_immutable_update", "resources"),
];

/// Exclusive process lifetime ownership of one local store.
///
/// The advisory sidecar lock is released automatically when the owning server
/// drops this value, including process termination. SQLite connections remain
/// separate from this descriptor.
#[derive(Debug)]
pub struct LocalStoreOwnership {
    _file: File,
}

/// Failure to acquire exclusive ownership of a local store.
#[derive(Debug)]
pub enum StoreOwnershipError {
    AlreadyOwned,
    Io(io::Error),
}

impl fmt::Display for StoreOwnershipError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyOwned => {
                formatter.write_str("local store is already in use by another TerminalQ server")
            }
            Self::Io(error) => write!(formatter, "cannot lock local store: {error}"),
        }
    }
}

impl std::error::Error for StoreOwnershipError {}

/// Opens a private sidecar without following symlinks and acquires a
/// non-blocking exclusive ownership lock before any dispatcher or listener can
/// start. Keeping ownership separate avoids interfering with SQLite's own
/// locking protocol.
pub fn acquire_local_ownership(path: &Path) -> Result<LocalStoreOwnership, StoreOwnershipError> {
    let mut lock_name = path.as_os_str().to_os_string();
    lock_name.push(".owner.lock");
    let file = open_private_store_file(Path::new(&lock_name)).map_err(StoreOwnershipError::Io)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(LocalStoreOwnership { _file: file }),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            Err(StoreOwnershipError::AlreadyOwned)
        }
        Err(error) => Err(StoreOwnershipError::Io(error)),
    }
}

fn open_private_store_file(path: &Path) -> Result<File, io::Error> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if file.metadata()?.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "local store must have exactly one hard link",
            ));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// Opens the private local database and installs the current foundation schema.
/// Synthetic startup also seeds the deterministic owner and Night Wire room used
/// by the local browser contract.
pub async fn open_local(path: &Path, seed_night_wire: bool) -> Result<SqlitePool, sqlx::Error> {
    drop(open_private_store_file(path).map_err(sqlx::Error::Io)?);

    // Inspect with a read-only connection before enabling WAL or running a
    // migration. Unknown, future, partial, or tampered stores must fail without
    // mutating their database image or journal mode.
    let inspect = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .read_only(true)
                .foreign_keys(true),
        )
        .await?;
    let inspection = inspect_schema_before_open(&inspect).await;
    inspect.close().await;
    inspection?;

    let connect = SqliteConnectOptions::new()
        .filename(path)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal);
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(connect)
        .await?;

    let expected_version = i64::from(crate::STORE_SCHEMA_VERSION);
    MIGRATOR
        .run(&pool)
        .await
        .map_err(|error| sqlx::Error::Protocol(format!("store migration failed: {error}")))?;
    sqlx::query(&format!("PRAGMA user_version = {expected_version}"))
        .execute(&pool)
        .await?;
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

async fn inspect_schema_before_open(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(pool)
        .await?;
    let expected_version = i64::from(crate::STORE_SCHEMA_VERSION);
    if version == 0 {
        let application_tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema \
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )
        .fetch_one(pool)
        .await?;
        if application_tables == 0 {
            return Ok(());
        }
        return Err(incompatible_schema());
    }
    if version < 0 || version > expected_version {
        return Err(sqlx::Error::Protocol(format!(
            "incompatible store schema version {version}; expected at most {expected_version}"
        )));
    }

    validate_required_schema(pool, version >= 2).await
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
    validate_required_schema(pool, true).await
}

async fn validate_required_schema(
    pool: &SqlitePool,
    include_current: bool,
) -> Result<(), sqlx::Error> {
    let integrity: String = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_one(pool)
        .await?;
    if integrity != "ok" {
        return Err(sqlx::Error::Protocol(
            "local store integrity check failed".to_owned(),
        ));
    }

    for name in CORE_TABLES.iter().copied() {
        require_schema_object(pool, "table", name, name).await?;
    }
    if include_current {
        for name in CURRENT_TABLES.iter().copied() {
            require_schema_object(pool, "table", name, name).await?;
        }
    }
    for (name, table) in REQUIRED_INDEXES.iter().copied() {
        require_schema_object(pool, "index", name, table).await?;
    }
    if include_current {
        for (name, table) in CURRENT_INDEXES.iter().copied() {
            require_schema_object(pool, "index", name, table).await?;
        }
    }
    for (name, table) in REQUIRED_TRIGGERS.iter().copied() {
        require_schema_object(pool, "trigger", name, table).await?;
    }
    validate_room_scope_unique_index(pool).await?;

    // Resolve every column used by startup, authorization, replay, dispatch,
    // preferences and snapshots before the listener or browser is visible.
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
    if include_current {
        for probe in [
            "SELECT principal_id, last_selected_room_id, revision, updated_at FROM user_preferences LIMIT 0",
            "SELECT room_id, revision, snapshot_json, updated_at FROM room_snapshots LIMIT 0",
        ] {
            sqlx::query(probe).fetch_optional(pool).await?;
        }
    }
    Ok(())
}

async fn require_schema_object(
    pool: &SqlitePool,
    object_type: &str,
    name: &str,
    table: &str,
) -> Result<(), sqlx::Error> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = ? AND name = ? AND tbl_name = ?",
    )
    .bind(object_type)
    .bind(name)
    .bind(table)
    .fetch_one(pool)
    .await?;
    if count == 1 {
        Ok(())
    } else {
        Err(incompatible_schema())
    }
}

async fn validate_room_scope_unique_index(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let indexes: Vec<(i64, String, i64, String, i64)> =
        sqlx::query_as("PRAGMA index_list('resources')")
            .fetch_all(pool)
            .await?;
    let unique = indexes
        .iter()
        .any(|(_, name, unique, _, _)| name == "resources_id_room_scope_idx" && *unique == 1);
    let columns: Vec<(i64, i64, String)> =
        sqlx::query_as("PRAGMA index_info('resources_id_room_scope_idx')")
            .fetch_all(pool)
            .await?;
    let expected_columns = columns.len() == 2 && columns[0].2 == "id" && columns[1].2 == "room_id";
    if unique && expected_columns {
        Ok(())
    } else {
        Err(incompatible_schema())
    }
}

fn incompatible_schema() -> sqlx::Error {
    sqlx::Error::Protocol("local store schema is partial or incompatible".to_owned())
}
