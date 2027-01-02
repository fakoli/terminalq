//! Versioned, transactional SQLite schema upgrades.

use crate::STORE_SCHEMA_VERSION;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Executor, Row, SqliteConnection, SqlitePool};
use std::fmt;
use std::str::FromStr;
use std::sync::LazyLock;
use tokio::sync::OnceCell;

const INITIAL_MIGRATION: &str = include_str!("../migrations/0001_initial.sql");
const PREFERENCES_MIGRATION: &str = include_str!("../migrations/0002_preferences.sql");
pub(crate) const VERSIONED_MIGRATION: &str =
    include_str!("../schema/0002_versioned_migrations.sql");
const DISPATCH_MIGRATION: &str = include_str!("../migrations/0003_event_dispatch_cursors.sql");
const ROOMS_MULTI_BOT_MIGRATION: &str = include_str!("../migrations/0004_rooms_multi_bot.sql");
const RUNTIME_SCHEMA_MIGRATION: &str = include_str!("../migrations/0005_runtime_schema.sql");
const PRIVACY_SERVICES_MEMORY_MIGRATION: &str =
    include_str!("../migrations/0040_privacy_services_memory.sql");
const PORTFOLIO_AND_CHART_SNAPSHOTS_MIGRATION: &str =
    include_str!("../migrations/0041_portfolio_and_chart_snapshots.sql");
const DOCUMENT_VAULT_MIGRATION: &str = include_str!("../migrations/0042_document_vault.sql");
const DOCUMENT_FTS5_MIGRATION: &str = include_str!("../migrations/0043_document_fts5.sql");
const THESIS_JOURNAL_MIGRATION: &str = include_str!("../migrations/0044_thesis_journal.sql");
const COMPILED_BRIEFS_MIGRATION: &str = include_str!("../migrations/0045_compiled_briefs.sql");
const CATALYST_HEARTBEATS_MIGRATION: &str =
    include_str!("../migrations/0046_catalyst_heartbeats.sql");

#[derive(Clone, Copy)]
pub(crate) struct Migration {
    pub(crate) version: u32,
    pub(crate) name: &'static str,
    pub(crate) sql: &'static str,
}

pub(crate) const MIGRATIONS: &[Migration] = &[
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
    Migration {
        version: 3,
        name: "event_dispatch_cursors",
        sql: DISPATCH_MIGRATION,
    },
    Migration {
        version: 4,
        name: "rooms_multi_bot",
        sql: ROOMS_MULTI_BOT_MIGRATION,
    },
    Migration {
        version: 5,
        name: "runtime_schema",
        sql: RUNTIME_SCHEMA_MIGRATION,
    },
    Migration {
        version: 6,
        name: "privacy_services_memory",
        sql: PRIVACY_SERVICES_MEMORY_MIGRATION,
    },
    Migration {
        version: 7,
        name: "portfolio_and_chart_snapshots",
        sql: PORTFOLIO_AND_CHART_SNAPSHOTS_MIGRATION,
    },
    Migration {
        version: 8,
        name: "document_vault",
        sql: DOCUMENT_VAULT_MIGRATION,
    },
    Migration {
        version: 9,
        name: "document_fts5",
        sql: DOCUMENT_FTS5_MIGRATION,
    },
    Migration {
        version: 10,
        name: "thesis_journal",
        sql: THESIS_JOURNAL_MIGRATION,
    },
    Migration {
        version: 11,
        name: "compiled_briefs",
        sql: COMPILED_BRIEFS_MIGRATION,
    },
    Migration {
        version: 12,
        name: "catalyst_heartbeats",
        sql: CATALYST_HEARTBEATS_MIGRATION,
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
    version_one_with_dispatch: Vec<SchemaObject>,
    version_two: Vec<SchemaObject>,
    version_three: Vec<SchemaObject>,
    version_four: Vec<SchemaObject>,
    version_five: Vec<SchemaObject>,
    version_six: Vec<SchemaObject>,
    version_seven: Vec<SchemaObject>,
    version_eight: Vec<SchemaObject>,
    version_nine: Vec<SchemaObject>,
    version_ten: Vec<SchemaObject>,
    version_eleven: Vec<SchemaObject>,
    version_twelve: Vec<SchemaObject>,
}

/// Validates a supported schema without migrating or writing to it.
pub fn inspect(
    pool: &SqlitePool,
) -> std::pin::Pin<Box<dyn Future<Output = Result<SchemaInspection, MigrationError>> + Send + '_>> {
    Box::pin(async move {
        let expected = expected_schemas().await?;
        let mut transaction = pool.begin().await?;
        let inspection = match detect_version(&mut transaction, expected).await {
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
        let version = detect_version(&mut transaction, expected).await?;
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

static FRESH_SCHEMA_SQL: LazyLock<String> = LazyLock::new(|| {
    let mut script = String::with_capacity(
        INITIAL_MIGRATION.len()
            + PREFERENCES_MIGRATION.len()
            + VERSIONED_MIGRATION.len()
            + DISPATCH_MIGRATION.len()
            + ROOMS_MULTI_BOT_MIGRATION.len()
            + RUNTIME_SCHEMA_MIGRATION.len()
            + PRIVACY_SERVICES_MEMORY_MIGRATION.len()
            + PORTFOLIO_AND_CHART_SNAPSHOTS_MIGRATION.len()
            + DOCUMENT_VAULT_MIGRATION.len()
            + DOCUMENT_FTS5_MIGRATION.len()
            + THESIS_JOURNAL_MIGRATION.len()
            + COMPILED_BRIEFS_MIGRATION.len()
            + CATALYST_HEARTBEATS_MIGRATION.len()
            + 16,
    );
    for sql in [
        INITIAL_MIGRATION,
        PREFERENCES_MIGRATION,
        VERSIONED_MIGRATION,
        DISPATCH_MIGRATION,
        ROOMS_MULTI_BOT_MIGRATION,
        RUNTIME_SCHEMA_MIGRATION,
        PRIVACY_SERVICES_MEMORY_MIGRATION,
        PORTFOLIO_AND_CHART_SNAPSHOTS_MIGRATION,
        DOCUMENT_VAULT_MIGRATION,
        DOCUMENT_FTS5_MIGRATION,
        THESIS_JOURNAL_MIGRATION,
        COMPILED_BRIEFS_MIGRATION,
        CATALYST_HEARTBEATS_MIGRATION,
    ] {
        script.push_str(sql);
        script.push('\n');
    }
    script
});

/// Applies every pending migration in one `BEGIN IMMEDIATE` transaction.
///
/// A failed step rolls the entire upgrade back, including the schema version and
/// migration ledger. Existing data is never dropped or recreated.
pub fn migrate(
    pool: &SqlitePool,
) -> std::pin::Pin<Box<dyn Future<Output = Result<MigrationReport, MigrationError>> + Send + '_>> {
    Box::pin(async move {
        let expected = expected_schemas().await?;
        let mut connection = pool.acquire().await?;
        let mut transaction = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;
        let outcome = async {
            let from_version = detect_version(&mut transaction, expected).await?;
            validate_integrity(&mut transaction, from_version).await?;

            let mut applied_versions = Vec::new();
            if from_version == 0 {
                (&mut *transaction)
                    .execute(FRESH_SCHEMA_SQL.as_str())
                    .await
                    .map_err(|source| MigrationError::MigrationFailed {
                        version: STORE_SCHEMA_VERSION,
                        source,
                    })?;
                applied_versions.extend(MIGRATIONS.iter().map(|migration| migration.version));
            } else {
                for migration in MIGRATIONS
                    .iter()
                    .copied()
                    .filter(|migration| migration.version > from_version)
                {
                    if migration.version == 2
                        && !table_exists(&mut transaction, "user_preferences").await?
                    {
                        (&mut *transaction)
                            .execute(PREFERENCES_MIGRATION)
                            .await
                            .map_err(|source| MigrationError::MigrationFailed {
                                version: migration.version,
                                source,
                            })?;
                    }
                    let skip_sql = migration.version == 3
                        && table_exists(&mut transaction, "event_dispatch_cursors").await?;
                    if !skip_sql {
                        (&mut *transaction)
                            .execute(migration.sql)
                            .await
                            .map_err(|source| MigrationError::MigrationFailed {
                                version: migration.version,
                                source,
                            })?;
                    }
                    applied_versions.push(migration.version);
                }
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

            let final_version = detect_version(&mut transaction, expected).await?;
            validate_integrity(&mut transaction, final_version).await?;
            Ok::<_, MigrationError>(MigrationReport {
                from_version,
                to_version: final_version,
                applied_versions,
            })
        }
        .await;

        match outcome {
            Ok(report) => match transaction.commit().await {
                Ok(()) => Ok(report),
                Err(source) => {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *connection).await;
                    let _ = connection.close().await;
                    Err(MigrationError::MigrationFailed {
                        version: STORE_SCHEMA_VERSION,
                        source,
                    })
                }
            },
            Err(error) => {
                if transaction.rollback().await.is_err() {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *connection).await;
                    let _ = connection.close().await;
                }
                Err(error)
            }
        }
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

    if actual == expected.version_one
        || actual == expected.version_one_with_preferences
        || actual == expected.version_one_with_dispatch
    {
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
        if declared != 2 {
            return Err(incompatible(
                declared,
                "version 2 schema must declare user_version 2",
            ));
        }
        validate_migration_history_up_to(connection, 2).await?;
        return Ok(2);
    }

    if actual == expected.version_three {
        if declared != 3 {
            return Err(incompatible(
                declared,
                "version 3 schema must declare user_version 3",
            ));
        }
        validate_migration_history_up_to(connection, 3).await?;
        return Ok(3);
    }

    if actual == expected.version_four {
        if declared != 4 {
            return Err(incompatible(
                declared,
                "version 4 schema must declare user_version 4",
            ));
        }
        validate_migration_history_up_to(connection, 4).await?;
        return Ok(4);
    }

    if actual == expected.version_five {
        if declared != 5 {
            return Err(incompatible(
                declared,
                "version 5 schema must declare user_version 5",
            ));
        }
        validate_migration_history_up_to(connection, 5).await?;
        return Ok(5);
    }

    if actual == expected.version_six {
        if declared != 6 {
            return Err(incompatible(
                declared,
                "version 6 schema must declare user_version 6",
            ));
        }
        validate_migration_history_up_to(connection, 6).await?;
        return Ok(6);
    }

    if actual == expected.version_seven {
        if declared != 7 {
            return Err(incompatible(
                declared,
                "version 7 schema must declare user_version 7",
            ));
        }
        validate_migration_history_up_to(connection, 7).await?;
        return Ok(7);
    }

    if actual == expected.version_eight {
        if declared != 8 {
            return Err(incompatible(
                declared,
                "version 8 schema must declare user_version 8",
            ));
        }
        validate_migration_history_up_to(connection, 8).await?;
        return Ok(8);
    }

    if actual == expected.version_nine {
        if declared != 9 {
            return Err(incompatible(
                declared,
                "version 9 schema must declare user_version 9",
            ));
        }
        validate_migration_history_up_to(connection, 9).await?;
        return Ok(9);
    }

    if actual == expected.version_ten {
        if declared != 10 {
            return Err(incompatible(
                declared,
                "version 10 schema must declare user_version 10",
            ));
        }
        validate_migration_history_up_to(connection, 10).await?;
        return Ok(10);
    }

    if actual == expected.version_eleven {
        if declared != 11 {
            return Err(incompatible(
                declared,
                "version 11 schema must declare user_version 11",
            ));
        }
        validate_migration_history_up_to(connection, 11).await?;
        return Ok(11);
    }

    if actual == expected.version_twelve {
        if declared != i64::from(STORE_SCHEMA_VERSION) {
            return Err(incompatible(
                declared,
                format!(
                    "version {STORE_SCHEMA_VERSION} schema must declare user_version {STORE_SCHEMA_VERSION}"
                ),
            ));
        }
        validate_migration_history_up_to(connection, STORE_SCHEMA_VERSION).await?;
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
    if version >= 2 {
        validate_retention_floors(connection, version).await?;
    }
    Ok(())
}

pub(crate) async fn validate_retention_floors_on_pool(
    pool: &SqlitePool,
    version: u32,
) -> Result<(), MigrationError> {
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
    .fetch_one(pool)
    .await?;
    if floor_violations != 0 {
        return Err(incompatible(
            i64::from(version),
            format!(
                "durable-event retention floor registry is inconsistent ({floor_violations} violations)"
            ),
        ));
    }
    Ok(())
}

async fn validate_retention_floors(
    connection: &mut SqliteConnection,
    version: u32,
) -> Result<(), MigrationError> {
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
    Ok(())
}

pub(crate) async fn validate_migration_history_on_pool(
    pool: &SqlitePool,
    target_version: u32,
) -> Result<(), MigrationError> {
    let expected: Vec<Migration> = MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| migration.version <= target_version)
        .collect();
    let rows = sqlx::query(
        "SELECT version, name, checksum
         FROM terminalq_schema_migrations
         ORDER BY version",
    )
    .fetch_all(pool)
    .await?;
    if rows.len() != expected.len() {
        return Err(incompatible(
            i64::from(target_version),
            "migration ledger is incomplete",
        ));
    }
    for (row, migration) in rows.iter().zip(expected) {
        let version: i64 = row.try_get("version")?;
        let name: String = row.try_get("name")?;
        let checksum: Vec<u8> = row.try_get("checksum")?;
        let expected_checksum = Sha256::digest(migration.sql.as_bytes());
        if version != i64::from(migration.version)
            || name != migration.name
            || checksum.as_slice() != expected_checksum.as_slice()
        {
            return Err(incompatible(
                i64::from(target_version),
                format!(
                    "migration ledger entry {} does not match this build",
                    migration.version
                ),
            ));
        }
    }
    Ok(())
}

async fn validate_migration_history_up_to(
    connection: &mut SqliteConnection,
    target_version: u32,
) -> Result<(), MigrationError> {
    let expected: Vec<Migration> = MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| migration.version <= target_version)
        .collect();
    let rows = sqlx::query(
        "SELECT version, name, checksum
         FROM terminalq_schema_migrations
         ORDER BY version",
    )
    .fetch_all(&mut *connection)
    .await?;
    if rows.len() != expected.len() {
        return Err(incompatible(
            i64::from(target_version),
            "migration ledger is incomplete",
        ));
    }
    for (row, migration) in rows.iter().zip(expected) {
        let version: i64 = row.try_get("version")?;
        let name: String = row.try_get("name")?;
        let checksum: Vec<u8> = row.try_get("checksum")?;
        let expected_checksum = Sha256::digest(migration.sql.as_bytes());
        if version != i64::from(migration.version)
            || name != migration.name
            || checksum.as_slice() != expected_checksum.as_slice()
        {
            return Err(incompatible(
                i64::from(target_version),
                format!(
                    "migration ledger entry {} does not match this build",
                    migration.version
                ),
            ));
        }
    }
    Ok(())
}

static EXPECTED_SCHEMAS_CACHE: OnceCell<ExpectedSchemas> = OnceCell::const_new();

async fn expected_schemas() -> Result<&'static ExpectedSchemas, MigrationError> {
    EXPECTED_SCHEMAS_CACHE
        .get_or_try_init(build_expected_schemas)
        .await
}

async fn build_expected_schemas() -> Result<ExpectedSchemas, MigrationError> {
    let options = SqliteConnectOptions::from_str("sqlite::memory:")?
        .foreign_keys(true)
        .busy_timeout(crate::SQLITE_BUSY_TIMEOUT);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await?;
    sqlx::raw_sql(INITIAL_MIGRATION).execute(&pool).await?;
    let version_one = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(PREFERENCES_MIGRATION).execute(&pool).await?;
    let version_one_with_preferences = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(VERSIONED_MIGRATION).execute(&pool).await?;
    let version_two = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(DISPATCH_MIGRATION).execute(&pool).await?;
    let version_three = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(ROOMS_MULTI_BOT_MIGRATION)
        .execute(&pool)
        .await?;
    let version_four = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(RUNTIME_SCHEMA_MIGRATION)
        .execute(&pool)
        .await?;
    let version_five = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(PRIVACY_SERVICES_MEMORY_MIGRATION)
        .execute(&pool)
        .await?;
    let version_six = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(PORTFOLIO_AND_CHART_SNAPSHOTS_MIGRATION)
        .execute(&pool)
        .await?;
    let version_seven = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(DOCUMENT_VAULT_MIGRATION)
        .execute(&pool)
        .await?;
    let version_eight = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(DOCUMENT_FTS5_MIGRATION)
        .execute(&pool)
        .await?;
    let version_nine = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(THESIS_JOURNAL_MIGRATION)
        .execute(&pool)
        .await?;
    let version_ten = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(COMPILED_BRIEFS_MIGRATION)
        .execute(&pool)
        .await?;
    let version_eleven = schema_objects_from_pool(&pool).await?;
    sqlx::raw_sql(CATALYST_HEARTBEATS_MIGRATION)
        .execute(&pool)
        .await?;
    let version_twelve = schema_objects_from_pool(&pool).await?;
    pool.close().await;

    let dispatch_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    sqlx::raw_sql(INITIAL_MIGRATION)
        .execute(&dispatch_pool)
        .await?;
    sqlx::raw_sql(DISPATCH_MIGRATION)
        .execute(&dispatch_pool)
        .await?;
    let version_one_with_dispatch = schema_objects_from_pool(&dispatch_pool).await?;
    dispatch_pool.close().await;

    Ok(ExpectedSchemas {
        version_one,
        version_one_with_preferences,
        version_one_with_dispatch,
        version_two,
        version_three,
        version_four,
        version_five,
        version_six,
        version_seven,
        version_eight,
        version_nine,
        version_ten,
        version_eleven,
        version_twelve,
    })
}

async fn schema_objects_from_pool(pool: &SqlitePool) -> Result<Vec<SchemaObject>, sqlx::Error> {
    let mut connection = pool.acquire().await?;
    schema_objects(&mut connection).await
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
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .busy_timeout(crate::SQLITE_BUSY_TIMEOUT);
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

    #[tokio::test]
    async fn v11_to_v12_upgrade_defaults_existing_rooms_disabled_and_new_owner_private_enabled() {
        let sequence = NEXT_DATABASE.fetch_add(1, Ordering::Relaxed);
        let path: PathBuf = std::env::temp_dir().join(format!(
            "terminalq-v11-to-v12-{}-{sequence}.sqlite3",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .busy_timeout(crate::SQLITE_BUSY_TIMEOUT);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();

        // Build a complete V11 database with one pre-existing owner-private room.
        for sql in [
            INITIAL_MIGRATION,
            PREFERENCES_MIGRATION,
            VERSIONED_MIGRATION,
            DISPATCH_MIGRATION,
            ROOMS_MULTI_BOT_MIGRATION,
            RUNTIME_SCHEMA_MIGRATION,
            PRIVACY_SERVICES_MEMORY_MIGRATION,
            PORTFOLIO_AND_CHART_SNAPSHOTS_MIGRATION,
            DOCUMENT_VAULT_MIGRATION,
            DOCUMENT_FTS5_MIGRATION,
            THESIS_JOURNAL_MIGRATION,
            COMPILED_BRIEFS_MIGRATION,
        ] {
            sqlx::raw_sql(sql).execute(&pool).await.unwrap();
        }
        for migration in MIGRATIONS.iter().filter(|m| m.version <= 11) {
            let checksum = Sha256::digest(migration.sql.as_bytes());
            sqlx::query(
                "INSERT INTO terminalq_schema_migrations (version, name, checksum) VALUES (?, ?, ?)",
            )
            .bind(i64::from(migration.version))
            .bind(migration.name)
            .bind(checksum.as_slice())
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("PRAGMA user_version = 11")
            .execute(&pool)
            .await
            .unwrap();

        // Insert owner + guest + pre-existing room BEFORE migrating to V12.
        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_v11', 'human', 'Owner', '2026-01-10T09:00:00Z'),
             ('prn_guest_v11', 'human', 'Guest', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_preexisting', 'prn_owner_v11', 'Existing Room', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Upgrade V11 -> V12.
        let report = migrate(&pool).await.expect("V11 -> V12 migration succeeds");
        assert_eq!(report.from_version, 11);
        assert_eq!(report.to_version, STORE_SCHEMA_VERSION);
        assert_eq!(report.applied_versions, vec![12]);

        // Pre-existing room MUST default to disabled (`opt_in_migrated`).
        let (pre_enabled, pre_policy, pre_tz, pre_start, pre_end): (
            i64,
            String,
            String,
            String,
            String,
        ) = sqlx::query_as(
            "SELECT enabled, default_policy, timezone, quiet_hours_start, quiet_hours_end
                 FROM room_catalyst_heartbeats WHERE room_id = 'room_preexisting'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pre_enabled, 0);
        assert_eq!(pre_policy, "opt_in_migrated");
        assert_eq!(pre_tz, "UTC");
        assert_eq!(pre_start, "22:00");
        assert_eq!(pre_end, "07:00");

        // Newly created owner-private room MUST auto-enable (`auto_enabled_owner_private`)
        // with include_portfolio_tickers = 0.
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_new_priv', 'prn_owner_v11', 'New Private', '2026-01-11T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let (priv_enabled, priv_policy, priv_port): (i64, String, i64) = sqlx::query_as(
            "SELECT enabled, default_policy, include_portfolio_tickers
             FROM room_catalyst_heartbeats WHERE room_id = 'room_new_priv'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(priv_enabled, 1);
        assert_eq!(priv_policy, "auto_enabled_owner_private");
        assert_eq!(priv_port, 0);

        // Newly created shared room (second human added before explicit config) MUST switch to opt-in disabled.
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_new_shared', 'prn_owner_v11', 'New Shared', '2026-01-11T09:05:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO room_members (room_id, principal_id, role)
             VALUES ('room_new_shared', 'prn_guest_v11', 'member')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let (shared_enabled, shared_policy): (i64, String) = sqlx::query_as(
            "SELECT enabled, default_policy
             FROM room_catalyst_heartbeats WHERE room_id = 'room_new_shared'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(shared_enabled, 0);
        assert_eq!(shared_policy, "opt_in_shared");

        // Completed run cannot be downgraded back to deferred.
        sqlx::query(
            "INSERT INTO catalyst_heartbeat_runs (
                 room_id, bot_id, catalyst_id, dedupe_key, status,
                 published_contribution_id, attempt_count, first_seen_at,
                 last_evaluated_at, completed_at
             ) VALUES (
                 'room_new_priv', 'bot_mara', 'cat_fomc_20260318', 'fomc:2026-03-18', 'completed',
                 'msg_001', 1, '2026-03-17T13:00:00Z', '2026-03-17T13:00:00Z', '2026-03-17T13:00:00Z'
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        let downgrade = sqlx::query(
            "UPDATE catalyst_heartbeat_runs
             SET status = 'deferred_quiet_hours'
             WHERE room_id = 'room_new_priv' AND bot_id = 'bot_mara' AND catalyst_id = 'cat_fomc_20260318'",
        )
        .execute(&pool)
        .await;
        assert!(downgrade.is_err(), "completed run must be immutable");

        pool.close().await;
        let _ = std::fs::remove_file(path);
    }
}
