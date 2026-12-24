//! Versioned, transactional SQLite schema upgrades.

use crate::STORE_SCHEMA_VERSION;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::fmt;
use std::str::FromStr;

const INITIAL_MIGRATION: &str = include_str!("../migrations/0001_initial.sql");
const VERSIONED_MIGRATION: &str = include_str!("../migrations/0002_versioned_migrations.sql");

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
    version_two: Vec<SchemaObject>,
}

/// Validates a supported schema without migrating or writing to it.
pub async fn inspect(pool: &SqlitePool) -> Result<SchemaInspection, MigrationError> {
    let expected = expected_schemas().await?;
    let mut connection = pool.acquire().await?;
    let version = detect_version(&mut connection, &expected).await?;
    validate_integrity(&mut connection, version).await?;
    Ok(SchemaInspection { version })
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
        .filter(|migration| migration.version > from_version)
    {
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
        record_migration_history(&mut transaction).await?;
        sqlx::query("PRAGMA user_version = 2")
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

async fn record_migration_history(connection: &mut SqliteConnection) -> Result<(), MigrationError> {
    for migration in MIGRATIONS {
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

    if actual == expected.version_one {
        return if declared == 0 || declared == 1 {
            Ok(1)
        } else {
            Err(incompatible(
                declared,
                "schema objects match version 1 but the declared version does not",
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
    sqlx::raw_sql(INITIAL_MIGRATION).execute(&pool).await?;
    let mut connection = pool.acquire().await?;
    let version_one = schema_objects(&mut connection).await?;
    sqlx::raw_sql(VERSIONED_MIGRATION)
        .execute(&mut *connection)
        .await?;
    let version_two = schema_objects(&mut connection).await?;
    Ok(ExpectedSchemas {
        version_one,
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
           AND name NOT LIKE 'sqlite_%'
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
