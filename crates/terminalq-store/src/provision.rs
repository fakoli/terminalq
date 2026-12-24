//! Safe bootstrap of the deterministic synthetic Night Wire store.

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::Path;

const INITIAL_MIGRATION: &str = include_str!("../migrations/0001_initial.sql");
const CREATED_AT: &str = "2026-01-10T09:00:00Z";

/// Creates or opens the configured synthetic store, applies the versioned
/// schema, and idempotently provisions the deterministic owner and room.
pub async fn provision_night_wire_store(path: &Path) -> Result<(), sqlx::Error> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await?;
    let has_schema: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'principals')",
    )
    .fetch_one(&pool)
    .await?;
    if !has_schema {
        sqlx::raw_sql(INITIAL_MIGRATION).execute(&pool).await?;
    }
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_owner_human', 'human', 'Demo Owner', ?)",
    )
    .bind(CREATED_AT)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
         VALUES ('room_night_wire', 'prn_owner_human', 'Night Wire', ?)",
    )
    .bind(CREATED_AT)
    .execute(&pool)
    .await?;
    pool.close().await;

    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let metadata = std::fs::symlink_metadata(path).map_err(sqlx::Error::Io)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.nlink() != 1 {
            return Err(sqlx::Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "synthetic store must be a real single-link file",
            )));
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(sqlx::Error::Io)?;
    }
    Ok(())
}
