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

#[cfg(unix)]
#[tokio::test]
async fn local_store_open_rejects_linked_shm_sidecar_and_preserves_alias_target() {
    use std::os::unix::fs::symlink;

    for link_kind in ["symlink", "hardlink"] {
        for existing_store in [false, true] {
            let root = scratch(&format!("shm-{link_kind}-{existing_store}"));
            let store = root.join("store.sqlite3");
            let shm = PathBuf::from(format!("{}-shm", store.display()));
            let external = root.join("external-shm.bin");
            std::fs::write(&external, b"external-shm-target")
                .expect("write external SHM alias target");
            let original_store = if existing_store {
                let pool = terminalq_store::startup::open_local(&store, true)
                    .await
                    .expect("initialize valid local store");
                pool.close().await;
                let _ = std::fs::remove_file(&shm);
                let _ = std::fs::remove_file(format!("{}-wal", store.display()));
                Some(std::fs::read(&store).expect("read valid store image"))
            } else {
                None
            };
            match link_kind {
                "symlink" => symlink(&external, &shm).expect("create SHM symlink"),
                "hardlink" => std::fs::hard_link(&external, &shm).expect("create SHM hard link"),
                _ => unreachable!(),
            }

            terminalq_store::startup::open_local(&store, true)
                .await
                .expect_err("startup must reject a linked SHM sidecar");

            assert_eq!(
                std::fs::read(&external).expect("read external SHM alias target"),
                b"external-shm-target",
                "{link_kind}/{existing_store}: startup must not overwrite the unrelated SHM alias target"
            );
            assert!(
                std::fs::symlink_metadata(&shm).is_ok(),
                "{link_kind}/{existing_store}: rejected startup must leave the pre-existing SHM entry intact"
            );
            if let Some(original_store) = original_store {
                assert_eq!(
                    std::fs::read(&store).expect("read preserved store image"),
                    original_store,
                    "{link_kind}: rejected startup must not mutate the existing store image"
                );
            } else {
                assert!(
                    !store.exists(),
                    "{link_kind}: rejected startup must not create a missing store"
                );
            }
            let _ = std::fs::remove_dir_all(root);
        }
    }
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

#[tokio::test]
async fn prior_v0_and_v1_schema_images_upgrade_without_losing_data() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    const PRIOR_INITIAL_MIGRATION: &str = include_str!("../migrations/0001_initial.sql");
    assert!(
        !PRIOR_INITIAL_MIGRATION.contains("event_dispatch_cursors"),
        "migration 0001 is an immutable prior-release image"
    );
    assert!(
        !PRIOR_INITIAL_MIGRATION.contains("PRAGMA user_version"),
        "migration 0001 must not be rewritten to manage startup metadata"
    );

    for version in [0_i64, 1_i64] {
        let root = scratch(&format!("legacy-v{version}"));
        let store = root.join("store.sqlite3");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&store)
                    .create_if_missing(true)
                    .foreign_keys(true),
            )
            .await
            .expect("create prior database image");
        sqlx::raw_sql(PRIOR_INITIAL_MIGRATION)
            .execute(&pool)
            .await
            .expect("apply prior initial migration image");
        sqlx::query(
            "INSERT INTO principals (id, kind, display_name, created_at) \
             VALUES ('prn_legacy', 'human', 'Legacy Owner', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed legacy principal");
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at) \
             VALUES ('room_legacy', 'prn_legacy', 'Preserved Room', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed legacy room");
        sqlx::query(
            "INSERT INTO resources (id, owner_principal_id, room_id, created_at) \
             VALUES ('res_legacy', NULL, 'room_legacy', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed legacy resource");
        sqlx::query(&format!("PRAGMA user_version = {version}"))
            .execute(&pool)
            .await
            .expect("set legacy schema marker");
        pool.close().await;

        let upgraded = terminalq_store::startup::open_local(&store, false)
            .await
            .expect("recognized legacy store must upgrade");
        let title: String = sqlx::query_scalar("SELECT title FROM rooms WHERE id = 'room_legacy'")
            .fetch_one(&upgraded)
            .await
            .expect("preserved room");
        assert_eq!(title, "Preserved Room");
        let resource_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM resources WHERE id = 'res_legacy'")
                .fetch_one(&upgraded)
                .await
                .expect("preserved resource");
        assert_eq!(resource_count, 1);
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&upgraded)
            .await
            .expect("current schema marker");
        assert_eq!(version, i64::from(terminalq_store::STORE_SCHEMA_VERSION));
        let migrations: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&upgraded)
                .await
                .expect("migration ledger");
        assert_eq!(
            migrations,
            (1..=i64::from(terminalq_store::STORE_SCHEMA_VERSION)).collect::<Vec<_>>()
        );
        let dispatch_table: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema \
             WHERE type = 'table' AND name = 'event_dispatch_cursors'",
        )
        .fetch_one(&upgraded)
        .await
        .expect("dispatch table");
        assert_eq!(dispatch_table, 1);
        upgraded.close().await;
        let _ = std::fs::remove_dir_all(root);
    }
}

#[tokio::test]
async fn managed_v2_store_applies_forward_dispatch_migration_and_preserves_data() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    let root = scratch("managed-v2");
    let reference = root.join("reference.sqlite3");
    let initialized = terminalq_store::startup::open_local(&reference, true)
        .await
        .expect("initialize reference current store");
    let sqlx_rows: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
        "SELECT version, description, checksum FROM _sqlx_migrations WHERE version <= 2 ORDER BY version",
    )
    .fetch_all(&initialized)
    .await
    .expect("read v1-v2 sqlx migration ledger");
    let versioned_rows: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
        "SELECT version, name, checksum FROM terminalq_schema_migrations WHERE version <= 2 ORDER BY version",
    )
    .fetch_all(&initialized)
    .await
    .expect("read v1-v2 versioned migration ledger");
    initialized.close().await;

    let store = root.join("store.sqlite3");
    let v2 = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&store)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .expect("create managed v2 fixture");
    sqlx::raw_sql(include_str!("../migrations/0001_initial.sql"))
        .execute(&v2)
        .await
        .expect("apply v1 schema");
    sqlx::raw_sql(include_str!("../migrations/0002_preferences.sql"))
        .execute(&v2)
        .await
        .expect("apply v2 preferences schema");
    sqlx::raw_sql(include_str!("../schema/0002_versioned_migrations.sql"))
        .execute(&v2)
        .await
        .expect("apply v2 versioned schema");
    sqlx::raw_sql(
        "CREATE TABLE _sqlx_migrations (
             version BIGINT PRIMARY KEY,
             description TEXT NOT NULL,
             installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
             success BOOLEAN NOT NULL,
             checksum BLOB NOT NULL,
             execution_time BIGINT NOT NULL
         );",
    )
    .execute(&v2)
    .await
    .expect("create sqlx ledger");
    for (version, description, checksum) in sqlx_rows {
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
             VALUES (?, ?, TRUE, ?, 0)",
        )
        .bind(version)
        .bind(description)
        .bind(checksum)
        .execute(&v2)
        .await
        .expect("seed v2 sqlx ledger row");
    }
    for (version, name, checksum) in versioned_rows {
        sqlx::query(
            "INSERT INTO terminalq_schema_migrations (version, name, checksum)
             VALUES (?, ?, ?)",
        )
        .bind(version)
        .bind(name)
        .bind(checksum)
        .execute(&v2)
        .await
        .expect("seed v2 versioned ledger row");
    }
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', ?, ?)",
    )
    .bind(terminalq_store::startup::SEED_OWNER_PRINCIPAL_ID)
    .bind(terminalq_store::startup::SEED_OWNER_DISPLAY_NAME)
    .bind(terminalq_store::startup::SEED_CREATED_AT)
    .execute(&v2)
    .await
    .expect("seed owner");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES (?, ?, 'Preserved V2', ?)",
    )
    .bind(terminalq_store::startup::SEED_ROOM_ID)
    .bind(terminalq_store::startup::SEED_OWNER_PRINCIPAL_ID)
    .bind(terminalq_store::startup::SEED_CREATED_AT)
    .execute(&v2)
    .await
    .expect("seed preserved v2 room");
    sqlx::query("PRAGMA user_version = 2")
        .execute(&v2)
        .await
        .expect("mark v2 version");
    v2.close().await;

    let upgraded = terminalq_store::startup::open_local(&store, false)
        .await
        .expect("supported v2 store must upgrade");
    let title: String = sqlx::query_scalar("SELECT title FROM rooms WHERE id = 'room_night_wire'")
        .fetch_one(&upgraded)
        .await
        .expect("preserved v2 room");
    assert_eq!(title, "Preserved V2");
    let versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&upgraded)
            .await
            .expect("upgraded ledger");
    assert_eq!(
        versions,
        (1..=i64::from(terminalq_store::STORE_SCHEMA_VERSION)).collect::<Vec<_>>()
    );
    upgraded.close().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn same_named_but_redefined_trigger_and_index_are_rejected() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    for (label, tamper_sql) in [
        (
            "redefined-trigger",
            "DROP TRIGGER rooms_owner_is_human; \
             CREATE TRIGGER rooms_owner_is_human BEFORE INSERT ON rooms \
             BEGIN SELECT 1; END;",
        ),
        (
            "redefined-index",
            "DROP INDEX resources_id_room_scope_idx; \
             CREATE UNIQUE INDEX resources_id_room_scope_idx ON resources(id, room_id) \
             WHERE room_id IS NOT NULL;",
        ),
    ] {
        let root = scratch(label);
        let store = root.join("store.sqlite3");
        let initialized = terminalq_store::startup::open_local(&store, true)
            .await
            .expect("initialize current store");
        initialized.close().await;
        let tamper = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&store))
            .await
            .expect("open tamper fixture");
        sqlx::raw_sql(tamper_sql)
            .execute(&tamper)
            .await
            .expect("replace required schema object");
        tamper.close().await;

        terminalq_store::startup::open_local(&store, false)
            .await
            .expect_err("same-named schema replacement must fail readiness");
        let _ = std::fs::remove_dir_all(root);
    }
}

#[tokio::test]
async fn migration_ledger_absence_or_checksum_tamper_fails_before_wal_without_repair() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    for (label, tamper_sql, expected_ledger) in [
        ("missing-ledger", "DROP TABLE _sqlx_migrations", false),
        (
            "bad-checksum",
            "UPDATE _sqlx_migrations SET checksum = X'00' WHERE version = 1",
            true,
        ),
    ] {
        let root = scratch(label);
        let store = root.join("store.sqlite3");
        let initialized = terminalq_store::startup::open_local(&store, true)
            .await
            .expect("initialize current store");
        initialized.close().await;

        let options = SqliteConnectOptions::new().filename(&store);
        let tamper = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .expect("open ledger fixture");
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
            .fetch_one(&tamper)
            .await
            .expect("return fixture to rollback journal");
        assert_eq!(mode, "delete");
        sqlx::query(tamper_sql)
            .execute(&tamper)
            .await
            .expect("tamper migration ledger");
        tamper.close().await;
        let original_bytes = std::fs::read(&store).expect("read tampered image");

        terminalq_store::startup::open_local(&store, false)
            .await
            .expect_err("invalid migration metadata must fail closed");

        let verify = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("reopen rejected ledger fixture");
        let preserved_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&verify)
            .await
            .expect("preserved journal mode");
        assert_eq!(preserved_mode, "delete");
        let ledger_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema \
             WHERE type = 'table' AND name = '_sqlx_migrations'",
        )
        .fetch_one(&verify)
        .await
        .expect("ledger presence");
        assert_eq!(ledger_exists == 1, expected_ledger);
        if expected_ledger {
            let checksum: Vec<u8> =
                sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = 1")
                    .fetch_one(&verify)
                    .await
                    .expect("tampered checksum");
            assert_eq!(checksum, vec![0]);
        }
        verify.close().await;
        assert_eq!(
            std::fs::read(&store).expect("read rejected image"),
            original_bytes,
            "pre-WAL ledger inspection must not rewrite the database"
        );
        assert!(
            !store.with_extension("sqlite3-wal").exists(),
            "rejected ledger must not create a WAL sidecar"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

#[tokio::test]
async fn unmanaged_application_schema_objects_fail_closed_before_wal_startup() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    for (label, tamper_sql) in [
        (
            "extra-trigger",
            "CREATE TRIGGER destroy_new_events AFTER INSERT ON durable_events \
             BEGIN DELETE FROM durable_events WHERE event_id = NEW.event_id; END;",
        ),
        (
            "extra-view",
            "CREATE VIEW leaked_room_titles AS SELECT id, title FROM rooms;",
        ),
        (
            "extra-index",
            "CREATE INDEX untracked_room_title_idx ON rooms(title);",
        ),
    ] {
        let root = scratch(label);
        let store = root.join("store.sqlite3");
        let initialized = terminalq_store::startup::open_local(&store, true)
            .await
            .expect("initialize managed store");
        initialized.close().await;

        let options = SqliteConnectOptions::new().filename(&store);
        let tamper = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .expect("open unmanaged-object fixture");
        sqlx::raw_sql(tamper_sql)
            .execute(&tamper)
            .await
            .expect("install unmanaged schema object");
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
            .fetch_one(&tamper)
            .await
            .expect("return fixture to rollback journal");
        assert_eq!(mode, "delete");
        tamper.close().await;

        terminalq_store::startup::open_local(&store, false)
            .await
            .expect_err("unmanaged application schema object must fail closed");
        let verify = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("reopen rejected fixture");
        let preserved_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&verify)
            .await
            .expect("preserved journal mode");
        assert_eq!(preserved_mode, "delete");
        verify.close().await;
        assert!(
            !store.with_extension("sqlite3-wal").exists(),
            "rejected unmanaged object must not create a WAL sidecar"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

#[tokio::test]
async fn constraint_free_migration_ledger_is_rejected_before_it_can_authorize_recovery() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    let root = scratch("constraint-free-ledger");
    let store = root.join("store.sqlite3");
    let initialized = terminalq_store::startup::open_local(&store, true)
        .await
        .expect("initialize managed store");
    initialized.close().await;

    let options = SqliteConnectOptions::new().filename(&store);
    let tamper = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .expect("open ledger fixture");
    sqlx::raw_sql(
        "ALTER TABLE _sqlx_migrations RENAME TO original_sqlx_migrations; \
         CREATE TABLE _sqlx_migrations (\
             version BIGINT, description TEXT, installed_on TIMESTAMP, \
             success BOOLEAN, checksum BLOB, execution_time BIGINT\
         ); \
         INSERT INTO _sqlx_migrations \
             (version, description, installed_on, success, checksum, execution_time) \
         SELECT version, description, installed_on, success, checksum, execution_time \
         FROM original_sqlx_migrations; \
         DROP TABLE original_sqlx_migrations;",
    )
    .execute(&tamper)
    .await
    .expect("replace migration ledger without constraints");
    sqlx::query("PRAGMA user_version = 2")
        .execute(&tamper)
        .await
        .expect("simulate lagging version marker");
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&tamper)
        .await
        .expect("return fixture to rollback journal");
    assert_eq!(mode, "delete");
    tamper.close().await;

    terminalq_store::startup::open_local(&store, false)
        .await
        .expect_err("constraint-free migration ledger must not be trusted");
    let verify = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("reopen rejected ledger fixture");
    let preserved_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&verify)
        .await
        .expect("preserved journal mode");
    assert_eq!(preserved_mode, "delete");
    let columns: Vec<(String, i64, Option<String>, i64)> = sqlx::query_as(
        "SELECT name, \"notnull\", dflt_value, pk \
         FROM pragma_table_info('_sqlx_migrations') ORDER BY cid",
    )
    .fetch_all(&verify)
    .await
    .expect("read rejected ledger definition");
    assert!(
        columns
            .iter()
            .all(|(_, not_null, _, pk)| *not_null == 0 && *pk == 0)
    );
    verify.close().await;
    assert!(
        !store.with_extension("sqlite3-wal").exists(),
        "rejected ledger must not create a WAL sidecar"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn canonical_table_definitions_reject_weakened_legacy_and_managed_tables() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    let legacy_root = scratch("legacy-weakened-table");
    let legacy_store = legacy_root.join("store.sqlite3");
    let legacy = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&legacy_store)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .expect("create legacy fixture");
    sqlx::raw_sql(include_str!("../migrations/0001_initial.sql"))
        .execute(&legacy)
        .await
        .expect("apply immutable legacy migration");
    sqlx::raw_sql(
        "DROP TABLE room_mutation_heads; \
         CREATE TABLE room_mutation_heads (\
             room_id TEXT, revision INTEGER, last_event_sequence INTEGER\
         );",
    )
    .execute(&legacy)
    .await
    .expect("weaken legacy table");
    sqlx::query("PRAGMA user_version = 1")
        .execute(&legacy)
        .await
        .expect("mark legacy schema");
    legacy.close().await;
    terminalq_store::startup::open_local(&legacy_store, false)
        .await
        .expect_err("legacy baselining must reject weakened table DDL");

    let managed_root = scratch("managed-weakened-table");
    let managed_store = managed_root.join("store.sqlite3");
    let managed = terminalq_store::startup::open_local(&managed_store, true)
        .await
        .expect("initialize managed store");
    sqlx::raw_sql(
        "DROP TABLE event_dispatch_cursors; \
         CREATE TABLE event_dispatch_cursors (\
             room_id TEXT, last_dispatched_sequence INTEGER\
         );",
    )
    .execute(&managed)
    .await
    .expect("weaken managed dispatch table");
    managed.close().await;
    terminalq_store::startup::open_local(&managed_store, false)
        .await
        .expect_err("managed startup must reject constraint-free table DDL");

    let _ = std::fs::remove_dir_all(legacy_root);
    let _ = std::fs::remove_dir_all(managed_root);
}

#[tokio::test]
async fn migration_ledger_recovers_a_lagging_user_version_marker() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    let root = scratch("lagging-user-version");
    let store = root.join("store.sqlite3");
    let initialized = terminalq_store::startup::open_local(&store, true)
        .await
        .expect("initialize current store");
    initialized.close().await;

    let fixture = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&store))
        .await
        .expect("open crash-state fixture");
    sqlx::query("PRAGMA user_version = 2")
        .execute(&fixture)
        .await
        .expect("simulate crash before version marker update");
    fixture.close().await;

    let recovered = terminalq_store::startup::open_local(&store, false)
        .await
        .expect("validated migration ledger must recover lagging marker");
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&recovered)
        .await
        .expect("read recovered marker");
    assert_eq!(version, i64::from(terminalq_store::STORE_SCHEMA_VERSION));
    recovered.close().await;
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[tokio::test]
async fn database_and_ownership_sidecar_must_be_regular_files() {
    let root = scratch("regular-files");
    let database_fifo = root.join("database-fifo");
    let status = std::process::Command::new("mkfifo")
        .arg(&database_fifo)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "create database FIFO");
    let error = terminalq_store::startup::open_local(&database_fifo, false)
        .await
        .expect_err("database FIFO must be rejected");
    assert!(error.to_string().contains("regular file"), "{error}");

    let store = root.join("store.sqlite3");
    let mut sidecar = store.as_os_str().to_os_string();
    sidecar.push(".owner.lock");
    let status = std::process::Command::new("mkfifo")
        .arg(std::path::Path::new(&sidecar))
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "create ownership FIFO");
    let error = terminalq_store::startup::acquire_local_ownership(&store)
        .expect_err("ownership FIFO must be rejected");
    assert!(error.to_string().contains("regular file"), "{error}");

    let _ = std::fs::remove_dir_all(root);
}
