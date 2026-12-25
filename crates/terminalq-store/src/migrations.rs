//! Versioned, transactional SQLite schema upgrades.

use crate::STORE_SCHEMA_VERSION;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::fmt;
use std::future::Future;
use std::str::FromStr;

const INITIAL_MIGRATION: &str = include_str!("../migrations/0001_initial.sql");
const PREFERENCES_MIGRATION: &str = include_str!("../migrations/0002_preferences.sql");
const VERSIONED_MIGRATION: &str = include_str!("../schema/0002_versioned_migrations.sql");
static SQLX_MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

#[derive(Clone, Copy)]
struct Migration {
    version: u32,
    name: &'static str,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "initial",
        sql: INITIAL_MIGRATION,
    },
    Migration {
        version: 2,
        name: "versioned_migrations",
        sql: VERSIONED_MIGRATION,
    },
];

/// Result of bringing a store to the schema expected by this build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    pub from_version: u32,
    pub to_version: u32,
    pub applied_versions: Vec<u32>,
}

/// Validated schema information without changing the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaInspection {
    pub version: u32,
}

/// A migration or compatibility failure. Incompatible databases are never initialized over.
#[derive(Debug)]
pub enum MigrationError {
    Storage(sqlx::Error),
    IncompatibleSchema {
        found_version: i64,
        detail: String,
    },
    BackupRequired {
        found_version: u32,
        target_version: u32,
    },
    MigrationFailed {
        version: u32,
        source: sqlx::Error,
    },
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(error) => write!(f, "store schema operation failed: {error}"),
            Self::IncompatibleSchema {
                found_version,
                detail,
            } => write!(
                f,
                "incompatible store schema (declared version {found_version}): {detail}"
            ),
            Self::BackupRequired {
                found_version,
                target_version,
            } => write!(
                f,
                "store schema upgrade from version {found_version} to {target_version} requires a verified recovery backup"
            ),
            Self::MigrationFailed { version, source } => {
                write!(f, "store migration {version} failed: {source}")
            }
        }
    }
}

impl std::error::Error for MigrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            Self::MigrationFailed { source, .. } => Some(source),
            Self::IncompatibleSchema { .. } | Self::BackupRequired { .. } => None,
        }
    }
}

impl From<sqlx::Error> for MigrationError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SchemaObject {
    kind: String,
    name: String,
    table_name: String,
    sql: String,
}

struct ExpectedSchemas {
    version_one: Vec<SchemaObject>,
    version_one_with_preferences: Vec<SchemaObject>,
    version_two: Vec<SchemaObject>,
}

/// Validates a supported schema without migrating or writing to it.
pub fn inspect(
    pool: &SqlitePool,
) -> std::pin::Pin<Box<dyn Future<Output = Result<SchemaInspection, MigrationError>> + Send + '_>> {
    Box::pin(async move {
        let expected = expected_schemas().await?;
        let mut transaction = pool.begin().await?;
        let inspection = match detect_version(&mut transaction, &expected).await {
            Ok(version) => validate_integrity(&mut transaction, version)
                .await
                .map(|()| SchemaInspection { version }),
            Err(error) => Err(error),
        };
        match inspection {
            Err(error) => {
                let _ = transaction.rollback().await;
                Err(error)
            }
            Ok(inspection) => {
                transaction.rollback().await?;
                Ok(inspection)
            }
        }
    })
}

#[cfg(test)]
async fn inspect_with_interleaving<F, Fut>(
    pool: &SqlitePool,
    interleave: F,
) -> Result<SchemaInspection, MigrationError>
where
    F: FnOnce() -> Fut + Send,
    Fut: Future<Output = ()> + Send,
{
    let expected = expected_schemas().await?;
    let mut transaction = pool.begin().await?;
    let inspection = async {
        let version = detect_version(&mut transaction, &expected).await?;
        interleave().await;
        validate_integrity(&mut transaction, version).await?;
        Ok::<_, MigrationError>(SchemaInspection { version })
    }
    .await;
    match inspection {
        Err(error) => {
            let _ = transaction.rollback().await;
            Err(error)
        }
        Ok(inspection) => {
            transaction.rollback().await?;
            Ok(inspection)
        }
    }
}

/// Initializes an empty pool atomically with the application schema, migration
/// ledger, and declared version. A concurrent initializer that commits first is
/// accepted as the same completed initialization.
pub(crate) fn initialize_fresh(
    pool: &SqlitePool,
) -> std::pin::Pin<Box<dyn Future<Output = Result<MigrationReport, MigrationError>> + Send + '_>> {
    Box::pin(async move {
        let before = inspect(pool).await?;
        if before.version == STORE_SCHEMA_VERSION {
            return Ok(MigrationReport {
                from_version: before.version,
                to_version: before.version,
                applied_versions: Vec::new(),
            });
        }
        if before.version != 0 {
            return Err(incompatible(
                i64::from(before.version),
                "fresh initialization requires an empty store",
            ));
        }

        let migration = sqlx::migrate::Migration::new(
            1,
            std::borrow::Cow::Borrowed("atomic_terminalq_schema"),
            sqlx::migrate::MigrationType::Simple,
            std::borrow::Cow::Owned(fresh_initialization_sql()),
            false,
        );
        let migrator = sqlx::migrate::Migrator {
            migrations: std::borrow::Cow::Owned(vec![migration]),
            ignore_missing: false,
            locking: true,
            no_tx: false,
        };
        if let Err(error) = migrator.run(pool).await {
            let after_error = inspect(pool).await?;
            if after_error.version == STORE_SCHEMA_VERSION {
                return Ok(MigrationReport {
                    from_version: after_error.version,
                    to_version: after_error.version,
                    applied_versions: Vec::new(),
                });
            }
            return Err(MigrationError::Storage(sqlx::Error::Protocol(
                error.to_string(),
            )));
        }

        let final_version = inspect(pool).await?.version;
        Ok(MigrationReport {
            from_version: 0,
            to_version: final_version,
            applied_versions: MIGRATIONS
                .iter()
                .map(|migration| migration.version)
                .collect(),
        })
    })
}

fn fresh_initialization_sql() -> String {
    let initial_checksum = format!("{:x}", Sha256::digest(INITIAL_MIGRATION.as_bytes()));
    let versioned_checksum = format!("{:x}", Sha256::digest(VERSIONED_MIGRATION.as_bytes()));
    format!(
        "{INITIAL_MIGRATION}\n\
         {PREFERENCES_MIGRATION}\n\
         {VERSIONED_MIGRATION}\n\
         INSERT INTO terminalq_schema_migrations (version, name, checksum)\n\
         VALUES (1, 'initial', X'{initial_checksum}');\n\
         INSERT INTO terminalq_schema_migrations (version, name, checksum)\n\
         VALUES (2, 'versioned_migrations', X'{versioned_checksum}');\n\
         PRAGMA user_version = {STORE_SCHEMA_VERSION};"
    )
}

/// Applies every pending migration in one `BEGIN IMMEDIATE` transaction.
///
/// A failed step rolls the entire upgrade back, including the schema version and
/// migration ledger. Existing data is never dropped or recreated.
pub async fn migrate(pool: &SqlitePool) -> Result<MigrationReport, MigrationError> {
    let expected = expected_schemas().await?;
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    let from_version = detect_version(&mut transaction, &expected).await?;
    validate_integrity(&mut transaction, from_version).await?;

    let mut applied_versions = Vec::new();
    for migration in MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| migration.version > from_version)
    {
        if migration.version == 2 && !table_exists(&mut transaction, "user_preferences").await? {
            sqlx::raw_sql(PREFERENCES_MIGRATION)
                .execute(&mut *transaction)
                .await
                .map_err(|source| MigrationError::MigrationFailed {
                    version: migration.version,
                    source,
                })?;
        }
        sqlx::raw_sql(migration.sql)
            .execute(&mut *transaction)
            .await
            .map_err(|source| MigrationError::MigrationFailed {
                version: migration.version,
                source,
            })?;
        applied_versions.push(migration.version);
    }

    if from_version < STORE_SCHEMA_VERSION {
        record_pending_migration_history(&mut transaction).await?;
        let user_version = format!("PRAGMA user_version = {STORE_SCHEMA_VERSION}");
        sqlx::query(&user_version)
            .execute(&mut *transaction)
            .await
            .map_err(|source| MigrationError::MigrationFailed {
                version: STORE_SCHEMA_VERSION,
                source,
            })?;
    }

    let final_version = detect_version(&mut transaction, &expected).await?;
    validate_integrity(&mut transaction, final_version).await?;
    transaction.commit().await?;

    Ok(MigrationReport {
        from_version,
        to_version: final_version,
        applied_versions,
    })
}

async fn record_pending_migration_history(
    connection: &mut SqliteConnection,
) -> Result<(), MigrationError> {
    let recorded: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM terminalq_schema_migrations ORDER BY version")
            .fetch_all(&mut *connection)
            .await
            .map_err(|source| MigrationError::MigrationFailed {
                version: STORE_SCHEMA_VERSION,
                source,
            })?;
    for migration in MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| !recorded.contains(&i64::from(migration.version)))
    {
        let checksum = Sha256::digest(migration.sql.as_bytes());
        sqlx::query(
            "INSERT INTO terminalq_schema_migrations (version, name, checksum)
             VALUES (?, ?, ?)",
        )
        .bind(i64::from(migration.version))
        .bind(migration.name)
        .bind(checksum.as_slice())
        .execute(&mut *connection)
        .await
        .map_err(|source| MigrationError::MigrationFailed {
            version: STORE_SCHEMA_VERSION,
            source,
        })?;
    }
    Ok(())
}

async fn table_exists(
    connection: &mut SqliteConnection,
    table: &str,
) -> Result<bool, MigrationError> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = ?",
    )
    .bind(table)
    .fetch_one(&mut *connection)
    .await?
        == 1)
}

async fn detect_version(
    connection: &mut SqliteConnection,
    expected: &ExpectedSchemas,
) -> Result<u32, MigrationError> {
    let declared: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut *connection)
        .await?;
    if declared < 0 || declared > i64::from(STORE_SCHEMA_VERSION) {
        return Err(incompatible(
            declared,
            format!("this build supports versions 1 through {STORE_SCHEMA_VERSION}"),
        ));
    }

    let actual = schema_objects(connection).await?;
    if actual.is_empty() {
        return if declared == 0 {
            Ok(0)
        } else {
            Err(incompatible(
                declared,
                "declared schema has no application tables",
            ))
        };
    }

    if actual == expected.version_one || actual == expected.version_one_with_preferences {
        return if declared == 0 || declared == 1 {
            Ok(1)
        } else {
            Err(incompatible(
                declared,
                "schema objects match a compatible version 1 layout but the declared version does not",
            ))
        };
    }

    if actual == expected.version_two {
        if declared != i64::from(STORE_SCHEMA_VERSION) {
            return Err(incompatible(
                declared,
                "version 2 schema must declare user_version 2",
            ));
        }
        validate_migration_history(connection).await?;
        return Ok(STORE_SCHEMA_VERSION);
    }

    Err(incompatible(
        declared,
        "schema objects do not match any supported TerminalQ version",
    ))
}

async fn validate_integrity(
    connection: &mut SqliteConnection,
    version: u32,
) -> Result<(), MigrationError> {
    if version == 0 {
        return Ok(());
    }
    let quick_check: String = sqlx::query_scalar("PRAGMA quick_check")
        .fetch_one(&mut *connection)
        .await?;
    if quick_check != "ok" {
        return Err(incompatible(
            i64::from(version),
            format!("SQLite quick_check failed: {quick_check}"),
        ));
    }
    if sqlx::query("PRAGMA foreign_key_check")
        .fetch_optional(&mut *connection)
        .await?
        .is_some()
    {
        return Err(incompatible(
            i64::from(version),
            "SQLite foreign_key_check found invalid references",
        ));
    }
    if version == STORE_SCHEMA_VERSION {
        let floor_violations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*)
             FROM room_mutation_heads AS heads
             LEFT JOIN durable_event_retention_floors AS floors
               ON floors.room_id = heads.room_id
             LEFT JOIN (
                 SELECT room_id, MIN(room_sequence) AS min_sequence
                 FROM durable_events
                 GROUP BY room_id
             ) AS events ON events.room_id = heads.room_id
             WHERE floors.room_id IS NULL
                OR floors.first_retained_sequence > heads.last_event_sequence + 1
                OR floors.first_retained_sequence
                   <> COALESCE(events.min_sequence, heads.last_event_sequence + 1)",
        )
        .fetch_one(&mut *connection)
        .await?;
        if floor_violations != 0 {
            return Err(incompatible(
                i64::from(version),
                format!(
                    "durable-event retention floor registry is inconsistent ({floor_violations} violations)"
                ),
            ));
        }
    }
    Ok(())
}

async fn validate_migration_history(
    connection: &mut SqliteConnection,
) -> Result<(), MigrationError> {
    let rows = sqlx::query(
        "SELECT version, name, checksum
         FROM terminalq_schema_migrations
         ORDER BY version",
    )
    .fetch_all(&mut *connection)
    .await?;
    if rows.len() != MIGRATIONS.len() {
        return Err(incompatible(
            i64::from(STORE_SCHEMA_VERSION),
            "migration ledger is incomplete",
        ));
    }
    for (row, migration) in rows.iter().zip(MIGRATIONS) {
        let version: i64 = row.try_get("version")?;
        let name: String = row.try_get("name")?;
        let checksum: Vec<u8> = row.try_get("checksum")?;
        let expected_checksum = Sha256::digest(migration.sql.as_bytes());
        if version != i64::from(migration.version)
            || name != migration.name
            || checksum.as_slice() != expected_checksum.as_slice()
        {
            return Err(incompatible(
                i64::from(STORE_SCHEMA_VERSION),
                format!(
                    "migration ledger entry {} does not match this build",
                    migration.version
                ),
            ));
        }
    }
    Ok(())
}

async fn expected_schemas() -> Result<ExpectedSchemas, MigrationError> {
    let options = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    SQLX_MIGRATOR
        .run(&pool)
        .await
        .map_err(|error| MigrationError::Storage(sqlx::Error::Protocol(error.to_string())))?;
    let mut connection = pool.acquire().await?;
    let version_one_with_preferences = schema_objects(&mut connection).await?;
    let version_one = version_one_with_preferences
        .iter()
        .filter(|object| {
            !matches!(
                object.table_name.as_str(),
                "user_preferences" | "room_snapshots"
            )
        })
        .cloned()
        .collect();
    sqlx::query(VERSIONED_MIGRATION)
        .execute(&mut *connection)
        .await?;
    let version_two = schema_objects(&mut connection).await?;
    Ok(ExpectedSchemas {
        version_one,
        version_one_with_preferences,
        version_two,
    })
}

async fn schema_objects(
    connection: &mut SqliteConnection,
) -> Result<Vec<SchemaObject>, sqlx::Error> {
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT type, name, tbl_name, sql
         FROM sqlite_schema
         WHERE sql IS NOT NULL
           AND name NOT GLOB 'sqlite_*'
           AND name <> '_sqlx_migrations'
         ORDER BY type, name",
    )
    .fetch_all(&mut *connection)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(kind, name, table_name, sql)| SchemaObject {
            kind,
            name,
            table_name,
            sql,
        })
        .collect())
}

fn incompatible(found_version: i64, detail: impl Into<String>) -> MigrationError {
    MigrationError::IncompatibleSchema {
        found_version,
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DATABASE: AtomicU64 = AtomicU64::new(1);

    #[tokio::test]
    async fn inspection_uses_one_read_snapshot_across_detection_and_integrity_checks() {
        let sequence = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
        let path: PathBuf = std::env::temp_dir().join(format!(
            "terminalq-inspect-snapshot-{}-{sequence}.sqlite3",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::raw_sql(INITIAL_MIGRATION)
            .execute(&pool)
            .await
            .unwrap();
        let writer = pool.clone();

        let inspection = inspect_with_interleaving(&pool, || async move {
            sqlx::query("PRAGMA user_version = 99")
                .execute(&writer)
                .await
                .unwrap();
        })
        .await
        .expect("inspection must remain on the pre-change snapshot");

        assert_eq!(inspection.version, 1);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("PRAGMA user_version")
                .fetch_one(&pool)
                .await
                .unwrap(),
            99,
            "writer must commit during the inspection probe"
        );
        pool.close().await;
        let _ = std::fs::remove_file(path);
    }
}
