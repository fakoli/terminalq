use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_store::provision::{lock_store_path, provision_night_wire_store};
use terminalq_store::startup::{StoreOwnershipError, acquire_local_ownership, open_local};

static NEXT_ROOT: AtomicU64 = AtomicU64::new(1);

fn scratch_root(label: &str) -> PathBuf {
    let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-provision-{label}-{}-{sequence}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("create scratch root");
    root
}

fn create_private_dir(path: &Path) {
    std::fs::create_dir_all(path).expect("create private directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .expect("make directory private");
    }
}

async fn create_external_store(path: &Path) {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await
        .expect("create external database");
    sqlx::query("CREATE TABLE external_sentinel (value TEXT NOT NULL)")
        .execute(&pool)
        .await
        .expect("create external sentinel");
    sqlx::query("INSERT INTO external_sentinel (value) VALUES ('unchanged')")
        .execute(&pool)
        .await
        .expect("seed external sentinel");
    pool.close().await;
    make_file_private(path);
}

fn make_file_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .expect("make file private");
    }
}

fn assert_no_store_sidecars(path: &Path, context: &str) {
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
        assert!(
            !sidecar.exists(),
            "{context}: unexpected SQLite sidecar {sidecar:?}"
        );
    }
}

async fn create_rejected_wal_fixture(path: &Path, sql: &str) {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal),
        )
        .await
        .expect("create WAL rejected-store fixture");
    sqlx::raw_sql(sql)
        .execute(&pool)
        .await
        .expect("apply WAL rejected-store fixture");
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&pool)
        .await
        .expect("checkpoint WAL rejected-store fixture");
    pool.close().await;
    assert_no_store_sidecars(path, "closed rejected WAL fixture");
}

async fn assert_external_unchanged(path: &Path) {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(path))
        .await
        .expect("reopen external database");
    let value: String = sqlx::query_scalar("SELECT value FROM external_sentinel")
        .fetch_one(&pool)
        .await
        .expect("read sentinel");
    assert_eq!(value, "unchanged");
    let terminalq_tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'principals'",
    )
    .fetch_one(&pool)
    .await
    .expect("inspect external schema");
    assert_eq!(terminalq_tables, 0, "external database was mutated");
    pool.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn provisioning_rejects_symlink_and_hardlink_targets_before_any_write() {
    use std::os::unix::fs::symlink;

    for link_kind in ["symlink", "hardlink"] {
        let root = scratch_root(link_kind);
        let external = root.join("external.sqlite3");
        let synthetic_root = root.join("synthetic");
        let store = synthetic_root.join("store.sqlite3");
        create_private_dir(&synthetic_root);
        create_external_store(&external).await;
        match link_kind {
            "symlink" => symlink(&external, &store).expect("create symlink"),
            "hardlink" => std::fs::hard_link(&external, &store).expect("create hard link"),
            _ => unreachable!(),
        }

        provision_night_wire_store(&store)
            .await
            .expect_err("linked store path must fail closed");
        assert_external_unchanged(&external).await;
        std::fs::remove_dir_all(root).expect("remove scratch root");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn fresh_provisioning_rejects_linked_shm_before_creating_store() {
    use std::os::unix::fs::symlink;

    for link_kind in ["symlink", "hardlink"] {
        let root = scratch_root(&format!("fresh-shm-{link_kind}"));
        let synthetic_root = root.join("synthetic");
        let store = synthetic_root.join("store.sqlite3");
        let shm = PathBuf::from(sidecar_bytes(&store, "-shm"));
        let external = root.join("external-shm.bin");
        create_private_dir(&synthetic_root);
        std::fs::write(&external, b"external-shm-target").expect("write external SHM alias target");
        match link_kind {
            "symlink" => symlink(&external, &shm).expect("create SHM symlink"),
            "hardlink" => std::fs::hard_link(&external, &shm).expect("create SHM hard link"),
            _ => unreachable!(),
        }

        provision_night_wire_store(&store)
            .await
            .expect_err("linked SHM sidecar must fail fresh provisioning");

        assert!(
            !store.exists(),
            "{link_kind}: rejected fresh provisioning must not create the store"
        );
        assert_eq!(
            std::fs::read(&external).expect("read external SHM alias target"),
            b"external-shm-target",
            "{link_kind}: provisioning must not overwrite the unrelated SHM alias target"
        );
        assert!(
            std::fs::symlink_metadata(&shm).is_ok(),
            "{link_kind}: rejected provisioning must leave the pre-existing SHM entry intact"
        );
        std::fs::remove_dir_all(root).expect("remove scratch root");
    }
}

#[tokio::test]
async fn stale_unlocked_provision_file_is_recovered_after_a_crash() {
    let root = scratch_root("stale-lock");
    let synthetic_root = root.join("synthetic");
    let store = synthetic_root.join("store.sqlite3");
    create_private_dir(&synthetic_root);
    let lock_path = synthetic_root.join(".terminalq-store-provision.lock");
    std::fs::write(&lock_path, []).expect("simulate stale lock file");

    provision_night_wire_store(&store)
        .await
        .expect("stale unlocked lock file does not block provisioning");
    assert!(lock_path.is_file(), "advisory lock inode remains reusable");
    drop(lock_store_path(&store).expect("released advisory lock can be reacquired"));

    std::fs::remove_dir_all(root).expect("remove scratch root");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn existing_wal_store_is_opened_by_its_real_path_under_concurrent_provisioning() {
    let root = scratch_root("wal-existing");
    let synthetic_root = root.join("synthetic");
    let store = synthetic_root.join("store.sqlite3");
    create_private_dir(&synthetic_root);
    provision_night_wire_store(&store)
        .await
        .expect("provision initial store");

    let writer = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&store)
                .journal_mode(SqliteJournalMode::Wal)
                .foreign_keys(true),
        )
        .await
        .expect("open WAL writer");
    sqlx::query("PRAGMA wal_autocheckpoint = 0")
        .execute(&writer)
        .await
        .expect("disable automatic checkpoints");
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&writer)
        .await
        .expect("disable foreign keys for crash-state fixture");
    sqlx::query("DELETE FROM rooms WHERE id = 'room_night_wire'")
        .execute(&writer)
        .await
        .expect("leave room removal in WAL");
    sqlx::query("DELETE FROM room_members WHERE room_id = 'room_night_wire'")
        .execute(&writer)
        .await
        .expect("leave membership removal in WAL");
    sqlx::query("DELETE FROM principals WHERE id = 'prn_owner_human'")
        .execute(&writer)
        .await
        .expect("leave owner removal in WAL");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM principals")
            .fetch_one(&writer)
            .await
            .expect("read WAL deletion"),
        0
    );
    assert!(
        PathBuf::from(format!("{}-wal", store.display())).is_file(),
        "uncheckpointed WAL exists"
    );

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let store = store.clone();
        tasks.push(tokio::spawn(async move {
            provision_night_wire_store(&store).await
        }));
    }
    for task in tasks {
        task.await
            .expect("provisioning task joins")
            .expect("existing WAL store provisions through canonical path");
    }

    let owner_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM principals WHERE id = 'prn_owner_human'")
            .fetch_one(&writer)
            .await
            .expect("read restored owner through original WAL connection");
    let room_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM rooms WHERE id = 'room_night_wire'")
            .fetch_one(&writer)
            .await
            .expect("read restored room through original WAL connection");
    assert_eq!(owner_count, 1);
    assert_eq!(room_count, 1);

    writer.close().await;
    std::fs::remove_dir_all(root).expect("remove scratch root");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_provisioning_serializes_without_exposing_private_aliases() {
    let root = scratch_root("concurrent");
    let synthetic_root = root.join("synthetic");
    let store = synthetic_root.join("store.sqlite3");
    create_private_dir(&synthetic_root);

    let mut tasks = Vec::new();
    for _ in 0..16 {
        let store = store.clone();
        tasks.push(tokio::spawn(async move {
            provision_night_wire_store(&store).await
        }));
    }
    for task in tasks {
        task.await
            .expect("provisioning task joins")
            .expect("concurrent provisioning succeeds");
    }

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&store))
        .await
        .expect("open provisioned store");
    let owner_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM principals WHERE id = 'prn_owner_human'")
            .fetch_one(&pool)
            .await
            .expect("read owner");
    let room_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM rooms WHERE id = 'room_night_wire'")
            .fetch_one(&pool)
            .await
            .expect("read room");
    assert_eq!(owner_count, 1);
    assert_eq!(room_count, 1);
    pool.close().await;
    std::fs::remove_dir_all(root).expect("remove scratch root");
}

#[tokio::test]
async fn fresh_provisioning_is_published_once_and_is_idempotent() {
    let root = scratch_root("fresh");
    let synthetic_root = root.join("synthetic");
    let store = synthetic_root.join("store.sqlite3");
    create_private_dir(&synthetic_root);

    provision_night_wire_store(&store)
        .await
        .expect("provision fresh store");
    assert_no_store_sidecars(&store, "fresh provisioning");
    provision_night_wire_store(&store)
        .await
        .expect("repeat provisioning");
    assert_no_store_sidecars(&store, "repeat provisioning");

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&store))
        .await
        .expect("open provisioned store");
    let owner_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM principals WHERE id = 'prn_owner_human'")
            .fetch_one(&pool)
            .await
            .expect("read owner");
    let room_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM rooms WHERE id = 'room_night_wire'")
            .fetch_one(&pool)
            .await
            .expect("read room");
    assert_eq!(owner_count, 1);
    assert_eq!(room_count, 1);
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&pool)
        .await
        .expect("read schema version");
    assert_eq!(version, i64::from(terminalq_store::STORE_SCHEMA_VERSION));
    let migrations: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("read migration ledger");
    assert_eq!(
        migrations,
        (1..=i64::from(terminalq_store::STORE_SCHEMA_VERSION)).collect::<Vec<_>>()
    );
    let seed: (String, String) =
        sqlx::query_as("SELECT display_name, created_at FROM principals WHERE id = ?")
            .bind(terminalq_store::startup::SEED_OWNER_PRINCIPAL_ID)
            .fetch_one(&pool)
            .await
            .expect("read owner seed");
    assert_eq!(
        seed,
        (
            terminalq_store::startup::SEED_OWNER_DISPLAY_NAME.to_owned(),
            terminalq_store::startup::SEED_CREATED_AT.to_owned()
        )
    );
    let room_seed: String = sqlx::query_scalar("SELECT created_at FROM rooms WHERE id = ?")
        .bind(terminalq_store::startup::SEED_ROOM_ID)
        .fetch_one(&pool)
        .await
        .expect("read room seed");
    assert_eq!(room_seed, terminalq_store::startup::SEED_CREATED_AT);
    pool.close().await;
    std::fs::remove_dir_all(root).expect("remove scratch root");
}

#[tokio::test]
async fn provisioning_rejects_foreign_and_partial_stores_without_mutation() {
    for (label, fixture) in [
        (
            "foreign",
            "CREATE TABLE external_sentinel (value TEXT NOT NULL); \
             INSERT INTO external_sentinel (value) VALUES ('unchanged');",
        ),
        (
            "partial-ledger",
            "CREATE TABLE _sqlx_migrations (\
                 version BIGINT PRIMARY KEY, \
                 description TEXT NOT NULL, \
                 installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP, \
                 success BOOLEAN NOT NULL, \
                 checksum BLOB NOT NULL, \
                 execution_time BIGINT NOT NULL\
             );",
        ),
        (
            "partial-tables",
            "CREATE TABLE principals (\
                 id TEXT NOT NULL PRIMARY KEY, \
                 kind TEXT NOT NULL, \
                 display_name TEXT NOT NULL, \
                 created_at TEXT NOT NULL\
             );",
        ),
    ] {
        let root = scratch_root(label);
        let synthetic_root = root.join("synthetic");
        let store = synthetic_root.join("store.sqlite3");
        create_private_dir(&synthetic_root);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&store)
                    .create_if_missing(true),
            )
            .await
            .expect("create rejected-store fixture");
        sqlx::raw_sql(fixture)
            .execute(&pool)
            .await
            .expect("apply rejected-store fixture");
        pool.close().await;
        make_file_private(&store);
        let original = std::fs::read(&store).expect("read rejected-store image");

        provision_night_wire_store(&store)
            .await
            .expect_err("foreign and partial stores must fail closed");

        assert_eq!(
            std::fs::read(&store).expect("read preserved rejected-store image"),
            original,
            "{label} database must not be mutated"
        );
        assert!(
            !PathBuf::from(format!("{}-wal", store.display())).exists()
                && !PathBuf::from(format!("{}-shm", store.display())).exists(),
            "{label} rejection must not create WAL sidecars"
        );
        let verify = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&store).read_only(true))
            .await
            .expect("inspect rejected-store fixture read-only");
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&verify)
            .await
            .expect("read preserved version");
        assert_eq!(version, 0);
        let principals_table: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'principals'",
        )
        .fetch_one(&verify)
        .await
        .expect("inspect principals presence");
        if label == "partial-tables" {
            assert_eq!(principals_table, 1);
        } else {
            assert_eq!(
                principals_table, 0,
                "{label} must not gain TerminalQ tables"
            );
        }
        verify.close().await;
        std::fs::remove_dir_all(root).expect("remove scratch root");
    }
}

#[tokio::test]
async fn provisioning_rejects_wal_foreign_partial_and_future_stores_without_mutation() {
    for (label, fixture) in [
        (
            "wal-foreign",
            "CREATE TABLE external_sentinel (value TEXT NOT NULL); \
             INSERT INTO external_sentinel (value) VALUES ('unchanged');",
        ),
        (
            "wal-partial-ledger",
            "CREATE TABLE _sqlx_migrations (\
                 version BIGINT PRIMARY KEY, \
                 description TEXT NOT NULL, \
                 installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP, \
                 success BOOLEAN NOT NULL, \
                 checksum BLOB NOT NULL, \
                 execution_time BIGINT NOT NULL\
             );",
        ),
        (
            "wal-partial-tables",
            "CREATE TABLE principals (\
                 id TEXT NOT NULL PRIMARY KEY, \
                 kind TEXT NOT NULL, \
                 display_name TEXT NOT NULL, \
                 created_at TEXT NOT NULL\
             );",
        ),
        (
            "wal-future",
            "CREATE TABLE future_only (value TEXT NOT NULL); PRAGMA user_version = 99;",
        ),
    ] {
        let root = scratch_root(label);
        let synthetic_root = root.join("synthetic");
        let store = synthetic_root.join("store.sqlite3");
        create_private_dir(&synthetic_root);
        create_rejected_wal_fixture(&store, fixture).await;
        make_file_private(&store);
        let header = std::fs::read(&store).expect("read rejected WAL-store header");
        assert!(
            header.len() >= 20 && header[18] == 2 && header[19] == 2,
            "{label} fixture must retain its WAL header"
        );
        assert_no_store_sidecars(&store, &format!("{label} before rejection"));
        let original = header;

        provision_night_wire_store(&store)
            .await
            .expect_err("WAL foreign, partial and future stores must fail closed");

        assert_eq!(
            std::fs::read(&store).expect("read preserved rejected WAL-store image"),
            original,
            "{label} database must not be mutated"
        );
        assert_no_store_sidecars(&store, &format!("{label} after rejection"));
        std::fs::remove_dir_all(root).expect("remove scratch root");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cleanup_store_preserves_non_utf8_sidecar_path_bytes_on_failed_provisioning() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let root = scratch_root("nonutf8-cleanup");
    let synthetic_root = root.join("synthetic");
    create_private_dir(&synthetic_root);
    let name = OsString::from_vec(b"store-\xff.sqlite3".to_vec());
    let store = synthetic_root.join(&name);
    let wal = PathBuf::from(sidecar_bytes(&store, "-wal"));
    let shm = PathBuf::from(sidecar_bytes(&store, "-shm"));
    // A rejected store-recovery sidecar forces initialize_store to fail after
    // the fresh store file has been created, exercising cleanup_store.
    std::fs::create_dir(&wal).expect("create rejected WAL sidecar directory");
    std::fs::write(&shm, b"shm").expect("create non-utf8 shm sidecar");

    let lossy_shm = PathBuf::from(format!("{}-shm", store.display()));
    assert_ne!(lossy_shm, shm, "lossy path must differ from byte path");
    std::fs::write(&lossy_shm, b"lossy-sentinel").expect("write lossy shm sentinel");

    let error = provision_night_wire_store(&store)
        .await
        .expect_err("rejected sidecar must fail provisioning");
    assert!(
        error.to_string().contains("regular files"),
        "unexpected failure: {error}"
    );
    assert!(
        !store.exists(),
        "failed fresh provisioning must remove store"
    );
    assert!(!shm.exists(), "cleanup must remove real non-utf8 shm bytes");
    assert_eq!(
        std::fs::read(&lossy_shm).expect("lossy sentinel preserved"),
        b"lossy-sentinel",
        "cleanup must not touch the lossy display-path sibling"
    );
    std::fs::remove_dir_all(root).expect("remove scratch root");
}

fn sidecar_bytes(path: &Path, suffix: &str) -> std::ffi::OsString {
    let mut sidecar = path.as_os_str().to_os_string();
    sidecar.push(suffix);
    sidecar
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn setup_and_start_serialize_and_repeated_setup_preserves_active_store_sidecars() {
    let root = scratch_root("active-server");
    let synthetic_root = root.join("synthetic");
    let store = synthetic_root.join("store.sqlite3");
    let wal_path = PathBuf::from(sidecar_bytes(&store, "-wal"));
    let shm_path = PathBuf::from(sidecar_bytes(&store, "-shm"));
    create_private_dir(&synthetic_root);

    let setup_store = store.clone();
    let setup_task = tokio::spawn(async move { provision_night_wire_store(&setup_store).await });
    let start_store = store.clone();
    let start_task = tokio::spawn(async move {
        loop {
            match acquire_local_ownership(&start_store) {
                Ok(ownership) => {
                    let pool = open_local(&start_store, true).await?;
                    return Ok::<_, sqlx::Error>((ownership, pool));
                }
                Err(StoreOwnershipError::AlreadyOwned) => {
                    tokio::task::yield_now().await;
                }
                Err(StoreOwnershipError::Io(error)) => return Err(sqlx::Error::Io(error)),
            }
        }
    });

    let setup_result = setup_task.await.expect("setup task joins");
    if let Err(error) = &setup_result {
        assert!(
            error
                .to_string()
                .contains("already in use by another TerminalQ server"),
            "concurrent setup must fail only on active ownership, got: {error}"
        );
    }
    let (ownership, active_pool) = start_task
        .await
        .expect("start task joins")
        .expect("start acquires ownership and opens store");

    sqlx::query("PRAGMA wal_autocheckpoint = 0")
        .execute(&active_pool)
        .await
        .expect("disable auto checkpoint on active server");
    sqlx::query("UPDATE rooms SET title = 'Active Server Room' WHERE id = ?")
        .bind(terminalq_store::startup::SEED_ROOM_ID)
        .execute(&active_pool)
        .await
        .expect("write through active server");
    assert!(
        wal_path.is_file(),
        "active server retains an uncheckpointed WAL"
    );
    assert!(shm_path.is_file(), "active server retains its SHM sidecar");
    let store_before = std::fs::read(&store).expect("read active store image");
    let wal_before = std::fs::read(&wal_path).expect("read active WAL image");

    let mut repeated = Vec::new();
    for _ in 0..8 {
        let store = store.clone();
        repeated.push(tokio::spawn(async move {
            provision_night_wire_store(&store).await
        }));
    }
    for task in repeated {
        let error = task
            .await
            .expect("repeated setup task joins")
            .expect_err("setup must fail while server owns store");
        assert!(
            error
                .to_string()
                .contains("already in use by another TerminalQ server"),
            "repeated setup did not report exclusive ownership: {error}"
        );
    }
    assert_eq!(
        std::fs::read(&store).expect("read store after rejected setup"),
        store_before,
        "rejected setup must not mutate the active store image"
    );
    assert_eq!(
        std::fs::read(&wal_path).expect("read WAL after rejected setup"),
        wal_before,
        "rejected setup must not checkpoint, truncate or unlink the active WAL"
    );
    assert!(
        shm_path.is_file(),
        "rejected setup must not unlink the active SHM sidecar"
    );
    let title: String = sqlx::query_scalar("SELECT title FROM rooms WHERE id = ?")
        .bind(terminalq_store::startup::SEED_ROOM_ID)
        .fetch_one(&active_pool)
        .await
        .expect("active server connection remains consistent");
    assert_eq!(title, "Active Server Room");

    active_pool.close().await;
    drop(ownership);
    provision_night_wire_store(&store)
        .await
        .expect("setup succeeds after server releases ownership");
    let reopened = open_local(&store, true)
        .await
        .expect("authoritative store reopens after serialized provisioning");
    let preserved: String = sqlx::query_scalar("SELECT title FROM rooms WHERE id = ?")
        .bind(terminalq_store::startup::SEED_ROOM_ID)
        .fetch_one(&reopened)
        .await
        .expect("read persisted active-server write");
    assert_eq!(preserved, "Active Server Room");
    reopened.close().await;
    std::fs::remove_dir_all(root).expect("remove scratch root");
}
