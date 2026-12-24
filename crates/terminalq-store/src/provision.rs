//! Safe bootstrap of the deterministic synthetic Night Wire store.

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();
const CREATED_AT: &str = "2026-01-10T09:00:00Z";
static NEXT_PRIVATE_PATH: AtomicU64 = AtomicU64::new(1);

enum PreparedStore {
    Fresh {
        working: PathBuf,
    },
    Existing {
        working: PathBuf,
        identity: FileIdentity,
    },
}

#[derive(Clone, Copy)]
struct FileIdentity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

/// Opaque single-writer guard for validating or provisioning one store path.
#[must_use]
pub struct StoreProvisionLock {
    _file: File,
    path: PathBuf,
    identity: FileIdentity,
}

impl Drop for StoreProvisionLock {
    fn drop(&mut self) {
        let Ok(metadata) = std::fs::symlink_metadata(&self.path) else {
            return;
        };
        if metadata.is_file()
            && !metadata.file_type().is_symlink()
            && same_identity(self.identity, &metadata)
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Creates or opens the configured synthetic store, applies the versioned
/// schema, and idempotently provisions the deterministic owner and room.
///
/// The path is never opened by SQLite until it has been validated. Fresh
/// databases are built under a private single-link name and published with a
/// no-overwrite hard link. Existing databases are opened through a temporary
/// identity-pinned hard link, so a concurrent replacement cannot redirect a
/// write to another file.
pub async fn provision_night_wire_store(path: &Path) -> Result<(), sqlx::Error> {
    let _provision_lock = acquire_provision_lock(path)
        .await
        .map_err(sqlx::Error::Io)?;
    validate_store_target(path).map_err(sqlx::Error::Io)?;
    let prepared = prepare_store(path).map_err(sqlx::Error::Io)?;
    let working = match &prepared {
        PreparedStore::Fresh { working } | PreparedStore::Existing { working, .. } => working,
    };
    let result = initialize_store(working).await;
    if let Err(error) = result {
        cleanup_working(working);
        return Err(error);
    }

    match prepared {
        PreparedStore::Fresh { working } => publish_fresh(&working, path).map_err(sqlx::Error::Io),
        PreparedStore::Existing { working, identity } => {
            finish_existing(&working, path, identity).map_err(sqlx::Error::Io)
        }
    }
}

fn validate_store_target(path: &Path) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| unsafe_path("store path has no parent"))?;
    let parent_metadata = std::fs::symlink_metadata(parent)?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(unsafe_path(
            "synthetic store parent must be a real directory",
        ));
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => validate_single_link_file(&metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Serializes path validation with store provisioning across processes.
///
/// Callers that inspect the store path outside [`provision_night_wire_store`]
/// must hold this guard so they never mistake the provisioner's temporary,
/// identity-pinning link for an external hard link.
pub fn lock_store_path(path: &Path) -> std::io::Result<StoreProvisionLock> {
    let parent = validated_store_parent(path)?;
    let lock_path = parent.join(".terminalq-store-provision.lock");

    for _ in 0..1_000 {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(file) => return finish_provision_lock(file, lock_path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                validate_provision_lock(&std::fs::symlink_metadata(&lock_path)?)?;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }

    Err(provision_lock_timeout())
}

async fn acquire_provision_lock(path: &Path) -> std::io::Result<StoreProvisionLock> {
    let parent = validated_store_parent(path)?;
    let lock_path = parent.join(".terminalq-store-provision.lock");

    for _ in 0..1_000 {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(file) => return finish_provision_lock(file, lock_path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                validate_provision_lock(&std::fs::symlink_metadata(&lock_path)?)?;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => return Err(error),
        }
    }

    Err(provision_lock_timeout())
}

fn validated_store_parent(path: &Path) -> std::io::Result<&Path> {
    let parent = path
        .parent()
        .ok_or_else(|| unsafe_path("store path has no parent"))?;
    let parent_metadata = std::fs::symlink_metadata(parent)?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(unsafe_path(
            "synthetic store parent must be a real directory",
        ));
    }
    Ok(parent)
}

fn finish_provision_lock(file: File, lock_path: PathBuf) -> std::io::Result<StoreProvisionLock> {
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            let _ = std::fs::remove_file(&lock_path);
            return Err(error);
        }
    };
    let guard = StoreProvisionLock {
        _file: file,
        path: lock_path,
        identity: file_identity(&metadata),
    };
    set_private_file_permissions(&guard._file)?;
    validate_provision_lock(&metadata)?;
    Ok(guard)
}

fn provision_lock_timeout() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "timed out waiting for synthetic store provisioning lock",
    )
}

async fn initialize_store(path: &Path) -> Result<(), sqlx::Error> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(false)
                .foreign_keys(true),
        )
        .await?;
    MIGRATOR
        .run(&pool)
        .await
        .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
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
    Ok(())
}

fn prepare_store(path: &Path) -> std::io::Result<PreparedStore> {
    let parent = path
        .parent()
        .ok_or_else(|| unsafe_path("store path has no parent"))?;
    let parent_metadata = std::fs::symlink_metadata(parent)?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(unsafe_path(
            "synthetic store parent must be a real directory",
        ));
    }

    match std::fs::symlink_metadata(path) {
        Ok(metadata) => prepare_existing(path, &metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => prepare_fresh(path),
        Err(error) => Err(error),
    }
}

fn prepare_fresh(path: &Path) -> std::io::Result<PreparedStore> {
    let working = private_path(path, "new")?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&working)?;
    set_private_permissions(&working)?;
    Ok(PreparedStore::Fresh { working })
}

fn prepare_existing(path: &Path, metadata: &std::fs::Metadata) -> std::io::Result<PreparedStore> {
    validate_single_link_file(metadata)?;
    let identity = file_identity(metadata);
    let working = private_path(path, "open")?;
    std::fs::hard_link(path, &working)?;
    let alias_metadata = std::fs::symlink_metadata(&working)?;
    let current_metadata = std::fs::symlink_metadata(path)?;
    if alias_metadata.file_type().is_symlink()
        || !alias_metadata.is_file()
        || !same_identity(identity, &alias_metadata)
        || !same_identity(identity, &current_metadata)
    {
        cleanup_working(&working);
        return Err(unsafe_path(
            "synthetic store identity changed during validation",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if alias_metadata.nlink() != 2 || current_metadata.nlink() != 2 {
            cleanup_working(&working);
            return Err(unsafe_path(
                "synthetic store link count changed during validation",
            ));
        }
    }
    Ok(PreparedStore::Existing { working, identity })
}

fn publish_fresh(working: &Path, path: &Path) -> std::io::Result<()> {
    if let Err(error) = std::fs::hard_link(working, path) {
        cleanup_working(working);
        return Err(error);
    }
    let working_metadata = std::fs::symlink_metadata(working)?;
    let published_metadata = std::fs::symlink_metadata(path)?;
    let identity = file_identity(&working_metadata);
    if !same_identity(identity, &published_metadata) {
        let _ = std::fs::remove_file(path);
        cleanup_working(working);
        return Err(unsafe_path("published synthetic store identity mismatch"));
    }
    std::fs::remove_file(working)?;
    set_private_permissions(path)?;
    validate_single_link_file(&std::fs::symlink_metadata(path)?)
}

fn finish_existing(working: &Path, path: &Path, identity: FileIdentity) -> std::io::Result<()> {
    let current = std::fs::symlink_metadata(path)?;
    if current.file_type().is_symlink() || !same_identity(identity, &current) {
        cleanup_working(working);
        return Err(unsafe_path(
            "synthetic store identity changed while provisioning",
        ));
    }
    std::fs::remove_file(working)?;
    set_private_permissions(path)?;
    validate_single_link_file(&std::fs::symlink_metadata(path)?)
}

fn private_path(path: &Path, purpose: &str) -> std::io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| unsafe_path("store path has no parent"))?;
    for _ in 0..32 {
        let sequence = NEXT_PRIVATE_PATH.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(
            ".terminalq-store-{purpose}-{}-{sequence}",
            std::process::id()
        ));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "cannot allocate private synthetic store path",
    ))
}

fn validate_provision_lock(metadata: &std::fs::Metadata) -> std::io::Result<()> {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(unsafe_path("synthetic store provision lock is unsafe"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(unsafe_path(
                "synthetic store provision lock must be a single-link file",
            ));
        }
    }
    Ok(())
}

fn validate_single_link_file(metadata: &std::fs::Metadata) -> std::io::Result<()> {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(unsafe_path("synthetic store must be a real file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(unsafe_path("synthetic store must be a single-link file"));
        }
    }
    Ok(())
}

fn file_identity(metadata: &std::fs::Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        FileIdentity {}
    }
}

fn same_identity(identity: FileIdentity, metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        identity.device == metadata.dev() && identity.inode == metadata.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = (identity, metadata);
        true
    }
}

fn set_private_file_permissions(file: &File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

fn set_private_permissions(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn cleanup_working(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(PathBuf::from(format!("{}-wal", path.display())));
    let _ = std::fs::remove_file(PathBuf::from(format!("{}-shm", path.display())));
}

fn unsafe_path(message: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message)
}
