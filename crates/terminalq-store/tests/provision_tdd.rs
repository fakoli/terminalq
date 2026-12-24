use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_store::provision::{lock_store_path, provision_night_wire_store};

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
    provision_night_wire_store(&store)
        .await
        .expect("repeat provisioning");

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
