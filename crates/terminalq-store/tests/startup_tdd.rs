use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn scratch(label: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "terminalq-store-startup-{label}-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path).expect("scratch directory");
    path
}

#[cfg(unix)]
#[tokio::test]
async fn local_store_open_rejects_symlinks_and_tightens_existing_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let root = scratch("nofollow");
    let target = root.join("target.sqlite3");
    std::fs::write(&target, []).expect("target file");
    let link = root.join("store-link.sqlite3");
    symlink(&target, &link).expect("store symlink");
    assert!(
        terminalq_store::startup::open_local(&link, true)
            .await
            .is_err(),
        "startup must not follow a store symlink"
    );

    let store = root.join("store.sqlite3");
    std::fs::write(&store, []).expect("existing store file");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o644))
        .expect("widen existing store");
    let pool = terminalq_store::startup::open_local(&store, true)
        .await
        .expect("open valid local store");
    pool.close().await;
    assert_eq!(
        std::fs::symlink_metadata(&store)
            .expect("store metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn unknown_or_partial_schema_is_rejected_without_mutating_the_database() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    for (label, version) in [("future", 99_i64), ("partial", 0_i64)] {
        let root = scratch(label);
        let store = root.join("store.sqlite3");
        let options = SqliteConnectOptions::new()
            .filename(&store)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .expect("create incompatible database");
        sqlx::query("CREATE TABLE future_only (value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .expect("create sentinel table");
        sqlx::query(&format!("PRAGMA user_version = {version}"))
            .execute(&pool)
            .await
            .expect("set incompatible version");
        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .expect("read initial journal mode");
        assert_eq!(journal_mode, "delete");
        pool.close().await;
        let original_bytes = std::fs::read(&store).expect("read incompatible database image");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o644))
                .expect("widen incompatible store mode");
        }

        let error = terminalq_store::startup::open_local(&store, true)
            .await
            .expect_err("incompatible database must fail closed");
        let message = error.to_string();
        assert!(
            message.contains("incompatible") || message.contains("partial"),
            "unexpected startup error: {message}"
        );

        let verify = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("reopen preserved incompatible database");
        let actual_version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&verify)
            .await
            .expect("read preserved version");
        assert_eq!(actual_version, version);
        let future_table: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'future_only'",
        )
        .fetch_one(&verify)
        .await
        .expect("read sentinel table");
        let principals: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'principals'",
        )
        .fetch_one(&verify)
        .await
        .expect("check migration table");
        assert_eq!(future_table, 1, "sentinel schema must be preserved");
        assert_eq!(principals, 0, "startup must not overlay the migration");
        let preserved_journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&verify)
            .await
            .expect("read preserved journal mode");
        assert_eq!(preserved_journal_mode, "delete");
        verify.close().await;
        assert_eq!(
            std::fs::read(&store).expect("read preserved database image"),
            original_bytes,
            "startup validation must not mutate an incompatible database"
        );
        assert!(
            !store.with_extension("sqlite3-wal").exists(),
            "failed startup must not leave a WAL sidecar"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::symlink_metadata(&store)
                    .expect("incompatible store metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600,
                "failed startup still tightens the private store mode"
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }
}

#[tokio::test]
async fn missing_required_trigger_or_unique_index_is_rejected() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    for (label, drop_statement) in [
        ("missing-trigger", "DROP TRIGGER rooms_owner_is_human"),
        (
            "missing-unique-index",
            "DROP INDEX resources_id_room_scope_idx",
        ),
    ] {
        let root = scratch(label);
        let store = root.join("store.sqlite3");
        let initialized = terminalq_store::startup::open_local(&store, true)
            .await
            .expect("initialize valid local store");
        initialized.close().await;

        let options = SqliteConnectOptions::new().filename(&store);
        let tamper = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("open store for tamper fixture");
        sqlx::query(drop_statement)
            .execute(&tamper)
            .await
            .expect("remove required schema object");
        tamper.close().await;

        let error = terminalq_store::startup::open_local(&store, true)
            .await
            .expect_err("tampered schema must fail readiness");
        assert!(
            error.to_string().contains("partial") || error.to_string().contains("incompatible"),
            "unexpected tampered-schema error: {error}"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
