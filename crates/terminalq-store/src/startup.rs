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
        options.mode(0o600);
    }
    options.open(path).map_err(sqlx::Error::Io)?;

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
