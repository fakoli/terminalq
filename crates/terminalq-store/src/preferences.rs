//! Durable per-principal navigation state and authorized room reopen reads.

use crate::migrations::{self, MigrationError};
use chrono::DateTime;
use serde_json::Value;
use sqlx::migrate::MigrateError;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{SqliteConnection, SqlitePool, Transaction};
use std::fmt;
use std::path::Path;
use std::time::Duration;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;

const NEVER_UPDATED: &str = "1970-01-01T00:00:00Z";
const UNAVAILABLE_NOTICE: &str = "The previously selected room is unavailable.";

/// Current authorization status of a principal's saved room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastSelectedStatus {
    Available,
    Unavailable,
    None,
}

impl LastSelectedStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unavailable => "unavailable",
            Self::None => "none",
        }
    }
}

/// Persisted navigation state with availability recomputed at read time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preference {
    principal_id: PrincipalId,
    last_selected_room_id: Option<RoomId>,
    last_selected_status: LastSelectedStatus,
    unavailable_notice: Option<&'static str>,
    revision: i64,
    updated_at: String,
}

impl Preference {
    pub fn principal_id(&self) -> &PrincipalId {
        &self.principal_id
    }

    pub fn last_selected_room_id(&self) -> Option<&RoomId> {
        self.last_selected_room_id.as_ref()
    }

    pub const fn last_selected_status(&self) -> LastSelectedStatus {
        self.last_selected_status
    }

    pub const fn unavailable_notice(&self) -> Option<&'static str> {
        self.unavailable_notice
    }

    pub const fn revision(&self) -> i64 {
        self.revision
    }

    pub fn updated_at(&self) -> &str {
        &self.updated_at
    }
}

/// Controlled preference failures. Denials never carry room metadata.
#[derive(Debug)]
pub enum PreferenceError {
    Storage(sqlx::Error),
    Migration(MigrateError),
    SchemaValidation(String),
    PrivateState(std::io::Error),
    InvalidTimestamp,
    InvalidRoomIdentifier,
    PrincipalNotFound,
    RoomNotFound,
    RoomForbidden,
    StaleRevision { expected: i64, actual: i64 },
    RevisionExhausted,
    CorruptData(&'static str),
}

impl fmt::Display for PreferenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(_) => formatter.write_str("preference storage is unavailable"),
            Self::Migration(_) => formatter.write_str("preference schema migration failed"),
            Self::SchemaValidation(_) => formatter.write_str("preference schema validation failed"),
            Self::PrivateState(_) => formatter.write_str("private store path is unavailable"),
            Self::InvalidTimestamp => {
                formatter.write_str("preference timestamp must be canonical UTC")
            }
            Self::InvalidRoomIdentifier => {
                formatter.write_str("room identifier does not match the preference contract")
            }
            Self::PrincipalNotFound => {
                formatter.write_str("authenticated principal is unavailable")
            }
            Self::RoomNotFound => formatter.write_str("selected room is unavailable"),
            Self::RoomForbidden => formatter.write_str("selected room is not authorized"),
            Self::StaleRevision { expected, actual } => write!(
                formatter,
                "stale preference revision: expected {expected}, current revision is {actual}"
            ),
            Self::RevisionExhausted => formatter.write_str("preference revision is exhausted"),
            Self::CorruptData(message) => write!(formatter, "corrupt preference data: {message}"),
        }
    }
}

impl std::error::Error for PreferenceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            Self::Migration(error) => Some(error),
            Self::PrivateState(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for PreferenceError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<MigrateError> for PreferenceError {
    fn from(error: MigrateError) -> Self {
        Self::Migration(error)
    }
}

impl From<MigrationError> for PreferenceError {
    fn from(error: MigrationError) -> Self {
        Self::SchemaValidation(error.to_string())
    }
}

impl From<std::io::Error> for PreferenceError {
    fn from(error: std::io::Error) -> Self {
        Self::PrivateState(error)
    }
}

/// Cloneable handle over the versioned SQLite store.
#[derive(Debug, Clone)]
pub struct PreferenceStore {
    pool: SqlitePool,
}

impl PreferenceStore {
    /// Opens a private SQLite store in WAL mode and applies pending migrations.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, PreferenceError> {
        let path = path.as_ref();
        prepare_private_store_file(path)?;
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await?;
        let store = Self { pool };
        store.initialize().await?;
        Ok(store)
    }

    /// Wraps an existing pool. Call [`Self::initialize`] before use.
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Initializes a fresh store or validates the complete application-managed
    /// schema, migration ledger, and SQLite integrity state before use.
    pub async fn initialize(&self) -> Result<(), PreferenceError> {
        let inspection = migrations::inspect(&self.pool).await?;
        if inspection.version > 0 && inspection.version < crate::STORE_SCHEMA_VERSION {
            return Err(MigrationError::BackupRequired {
                found_version: inspection.version,
                target_version: crate::STORE_SCHEMA_VERSION,
            }
            .into());
        }
        if inspection.version == 0 {
            migrations::initialize_fresh(&self.pool).await?;
        }
        Ok(())
    }

    /// Shares the migrated pool with other store components.
    pub const fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Waits for all pooled connections to close.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Transactionally provisions the authenticated human owner or reconciles
    /// its mutable display name without replacing its durable identity.
    pub async fn provision_owner_principal(
        &self,
        principal: &PrincipalId,
        display_name: &str,
        created_at: &str,
    ) -> Result<(), PreferenceError> {
        validate_utc_timestamp(created_at)?;
        if display_name
            .chars()
            .all(|character| character.is_ascii_whitespace() || character == '\u{000B}')
        {
            return Err(PreferenceError::CorruptData(
                "owner principal display name is blank",
            ));
        }

        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing_kind: Option<String> =
            sqlx::query_scalar("SELECT kind FROM principals WHERE id = ?")
                .bind(principal.as_str())
                .fetch_optional(&mut *transaction)
                .await?;
        match existing_kind.as_deref() {
            None => {
                sqlx::query(
                    "INSERT INTO principals (id, kind, display_name, created_at) \
                     VALUES (?, 'human', ?, ?)",
                )
                .bind(principal.as_str())
                .bind(display_name)
                .bind(created_at)
                .execute(&mut *transaction)
                .await?;
            }
            Some("human") => {
                sqlx::query(
                    "UPDATE principals SET display_name = ? WHERE id = ? AND kind = 'human'",
                )
                .bind(display_name)
                .bind(principal.as_str())
                .execute(&mut *transaction)
                .await?;
            }
            Some(_) => {
                return Err(PreferenceError::CorruptData(
                    "authenticated owner principal kind is not human",
                ));
            }
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Reads one principal's preference and recomputes room authorization.
    pub async fn read(&self, principal: &PrincipalId) -> Result<Preference, PreferenceError> {
        let mut connection = self.pool.acquire().await?;
        read_preference(&mut connection, principal).await
    }

    /// Stores or clears a last-selected room after checking current membership.
    pub async fn update(
        &self,
        principal: &PrincipalId,
        room_id: Option<&RoomId>,
        expected_revision: Option<i64>,
        updated_at: &str,
    ) -> Result<Preference, PreferenceError> {
        if room_id.is_some_and(|room_id| !is_contract_room_identifier(room_id.as_str())) {
            return Err(PreferenceError::InvalidRoomIdentifier);
        }
        validate_utc_timestamp(updated_at)?;
        if expected_revision.is_some_and(|revision| revision < 0) {
            return Err(PreferenceError::CorruptData("negative expected revision"));
        }
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        ensure_principal(&mut *transaction, principal).await?;
        if let Some(room_id) = room_id {
            authorize_selection(&mut transaction, principal, room_id).await?;
        }
        let current: Option<i64> =
            sqlx::query_scalar("SELECT revision FROM user_preferences WHERE principal_id = ?")
                .bind(principal.as_str())
                .fetch_optional(&mut *transaction)
                .await?;
        let actual = current.unwrap_or(0);
        if let Some(expected) = expected_revision {
            if expected != actual {
                return Err(PreferenceError::StaleRevision { expected, actual });
            }
        }
        let next = actual
            .checked_add(1)
            .filter(|revision| *revision > 0)
            .ok_or(PreferenceError::RevisionExhausted)?;
        sqlx::query(
            "INSERT INTO user_preferences (principal_id, last_selected_room_id, revision, updated_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(principal_id) DO UPDATE SET \
                 last_selected_room_id = excluded.last_selected_room_id, \
                 revision = excluded.revision, \
                 updated_at = excluded.updated_at",
        )
        .bind(principal.as_str())
        .bind(room_id.map(RoomId::as_str))
        .bind(next)
        .bind(updated_at)
        .execute(&mut *transaction)
        .await?;
        let preference = read_preference(&mut transaction, principal).await?;
        transaction.commit().await?;
        Ok(preference)
    }

    /// Returns a persisted room snapshot only when current membership authorizes it.
    /// Missing, unauthorized and unmaterialized rooms all return `None` so no
    /// protected existence or content leaks through the reopen boundary.
    pub async fn authorized_room_snapshot(
        &self,
        principal: &PrincipalId,
        room_id: &RoomId,
    ) -> Result<Option<Value>, PreferenceError> {
        let snapshot: Option<String> = sqlx::query_scalar(
            "SELECT s.snapshot_json FROM room_snapshots s \
             JOIN room_members m ON m.room_id = s.room_id \
             WHERE s.room_id = ? AND m.principal_id = ?",
        )
        .bind(room_id.as_str())
        .bind(principal.as_str())
        .fetch_optional(&self.pool)
        .await?;
        snapshot
            .map(|snapshot| match serde_json::from_str::<Value>(&snapshot) {
                Ok(Value::Object(object)) => {
                    let snapshot = Value::Object(object);
                    if snapshot_is_bound_to_room(&snapshot, room_id) {
                        Ok(snapshot)
                    } else {
                        Err(PreferenceError::CorruptData(
                            "room snapshot scope does not match its authoritative room",
                        ))
                    }
                }
                Ok(_) | Err(_) => Err(PreferenceError::CorruptData(
                    "room snapshot is not a valid JSON object",
                )),
            })
            .transpose()
    }
}

async fn read_preference(
    connection: &mut SqliteConnection,
    principal: &PrincipalId,
) -> Result<Preference, PreferenceError> {
    ensure_principal(&mut *connection, principal).await?;
    let row: Option<(Option<String>, i64, String, i64)> = sqlx::query_as(
        "SELECT p.last_selected_room_id, p.revision, p.updated_at, \
                CASE WHEN p.last_selected_room_id IS NOT NULL AND EXISTS ( \
                    SELECT 1 FROM rooms r \
                    JOIN room_members m ON m.room_id = r.id \
                    WHERE r.id = p.last_selected_room_id AND m.principal_id = p.principal_id \
                ) THEN 1 ELSE 0 END \
         FROM user_preferences p WHERE p.principal_id = ?",
    )
    .bind(principal.as_str())
    .fetch_optional(&mut *connection)
    .await?;

    let Some((room_id, revision, updated_at, authorized)) = row else {
        return Ok(Preference {
            principal_id: principal.clone(),
            last_selected_room_id: None,
            last_selected_status: LastSelectedStatus::None,
            unavailable_notice: None,
            revision: 0,
            updated_at: NEVER_UPDATED.to_owned(),
        });
    };
    if revision < 1 {
        return Err(PreferenceError::CorruptData("invalid preference revision"));
    }
    validate_utc_timestamp(&updated_at)
        .map_err(|_| PreferenceError::CorruptData("preference updated_at is not canonical UTC"))?;
    let room_id = room_id
        .map(|value| {
            if !is_contract_room_identifier(&value) {
                return Err(PreferenceError::CorruptData(
                    "saved room identifier violates the preference contract",
                ));
            }
            RoomId::parse(value)
                .map_err(|_| PreferenceError::CorruptData("invalid saved room identifier"))
        })
        .transpose()?;
    let (status, notice) = match (&room_id, authorized) {
        (None, _) => (LastSelectedStatus::None, None),
        (Some(_), 1) => (LastSelectedStatus::Available, None),
        (Some(_), _) => (LastSelectedStatus::Unavailable, Some(UNAVAILABLE_NOTICE)),
    };
    Ok(Preference {
        principal_id: principal.clone(),
        last_selected_room_id: room_id,
        last_selected_status: status,
        unavailable_notice: notice,
        revision,
        updated_at,
    })
}

fn is_contract_room_identifier(value: &str) -> bool {
    let Some((prefix, suffix)) = value.split_once('_') else {
        return false;
    };
    let valid_prefix = prefix
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && prefix
            .chars()
            .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit());
    let valid_suffix = suffix
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && suffix.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '.' | '_' | '-')
        });
    valid_prefix && valid_suffix
}

fn snapshot_is_bound_to_room(snapshot: &Value, room_id: &RoomId) -> bool {
    if snapshot.pointer("/room/room_id").and_then(Value::as_str) != Some(room_id.as_str()) {
        return false;
    }

    fn all_embedded_room_ids_match(value: &Value, expected: &str) -> bool {
        match value {
            Value::Object(object) => object.iter().all(|(key, value)| {
                if key == "room_id" {
                    value.as_str() == Some(expected)
                } else {
                    all_embedded_room_ids_match(value, expected)
                }
            }),
            Value::Array(values) => values
                .iter()
                .all(|value| all_embedded_room_ids_match(value, expected)),
            _ => true,
        }
    }

    all_embedded_room_ids_match(snapshot, room_id.as_str())
}

#[cfg(unix)]
fn prepare_private_store_file(path: &Path) -> Result<(), PreferenceError> {
    use std::fs::{OpenOptions, Permissions};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(PreferenceError::PrivateState(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "store must be a real single-link file",
        )));
    }
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn prepare_private_store_file(path: &Path) -> Result<(), PreferenceError> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(path)?;
    Ok(())
}

async fn ensure_principal<'a, E>(
    executor: E,
    principal: &PrincipalId,
) -> Result<(), PreferenceError>
where
    E: sqlx::Executor<'a, Database = sqlx::Sqlite>,
{
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM principals WHERE id = ?)")
        .bind(principal.as_str())
        .fetch_one(executor)
        .await?;
    if exists {
        Ok(())
    } else {
        Err(PreferenceError::PrincipalNotFound)
    }
}

async fn authorize_selection(
    transaction: &mut Transaction<'_, sqlx::Sqlite>,
    principal: &PrincipalId,
    room_id: &RoomId,
) -> Result<(), PreferenceError> {
    let row: (i64, i64) = sqlx::query_as(
        "SELECT \
             EXISTS(SELECT 1 FROM rooms WHERE id = ?), \
             EXISTS(SELECT 1 FROM room_members WHERE room_id = ? AND principal_id = ?)",
    )
    .bind(room_id.as_str())
    .bind(room_id.as_str())
    .bind(principal.as_str())
    .fetch_one(&mut **transaction)
    .await?;
    match row {
        (0, _) => Err(PreferenceError::RoomNotFound),
        (_, 0) => Err(PreferenceError::RoomForbidden),
        _ => Ok(()),
    }
}

fn validate_utc_timestamp(value: &str) -> Result<(), PreferenceError> {
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || bytes.get(10) != Some(&b'T')
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
        || bytes.last() != Some(&b'Z')
    {
        return Err(PreferenceError::InvalidTimestamp);
    }
    let parsed =
        DateTime::parse_from_rfc3339(value).map_err(|_| PreferenceError::InvalidTimestamp)?;
    if parsed.offset().local_minus_utc() == 0 {
        Ok(())
    } else {
        Err(PreferenceError::InvalidTimestamp)
    }
}
