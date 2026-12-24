use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_store::provision::provision_night_wire_store;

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
        std::fs::create_dir_all(&synthetic_root).expect("create synthetic root");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_provisioning_serializes_without_exposing_private_aliases() {
    let root = scratch_root("concurrent");
    let synthetic_root = root.join("synthetic");
    let store = synthetic_root.join("store.sqlite3");
    std::fs::create_dir_all(&synthetic_root).expect("create synthetic root");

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
    std::fs::create_dir_all(&synthetic_root).expect("create synthetic root");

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
