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
