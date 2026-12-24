//! Safe bootstrap of the deterministic synthetic Night Wire store.

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();
const CREATED_AT: &str = "2026-01-10T09:00:00Z";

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
}

struct ValidatedStoreFile {
    _file: File,
    created: bool,
}

/// Creates or opens the configured synthetic store, applies the versioned
/// schema, and idempotently provisions the deterministic owner and room.
///
/// The target path is validated under a crash-safe advisory lock before SQLite
/// opens it. Existing databases are always opened by their real path so SQLite
/// shares the canonical WAL and SHM files with every other connection.
pub async fn provision_night_wire_store(path: &Path) -> Result<(), sqlx::Error> {
    let _provision_lock = acquire_provision_lock(path)
        .await
        .map_err(sqlx::Error::Io)?;
    let validated = open_validated_store(path).map_err(sqlx::Error::Io)?;
    let result = initialize_store(path).await;
    if result.is_err() && validated.created {
        cleanup_store(path);
    }
    result
}

fn open_validated_store(path: &Path) -> std::io::Result<ValidatedStoreFile> {
    validated_store_parent(path)?;
    match std::fs::symlink_metadata(path) {
        Ok(before) => {
            validate_private_single_link_store(&before)?;
            let identity = file_identity(&before);
            let file = open_nofollow(path, false)?;
            let opened = file.metadata()?;
            let current = std::fs::symlink_metadata(path)?;
            validate_private_single_link_store(&opened)?;
            validate_private_single_link_store(&current)?;
            if !same_identity(identity, &opened) || !same_identity(identity, &current) {
                return Err(unsafe_path(
                    "synthetic store identity changed during validation",
                ));
            }
            Ok(ValidatedStoreFile {
                _file: file,
                created: false,
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let file = open_nofollow(path, true)?;
            set_private_file_permissions(&file)?;
            let opened = file.metadata()?;
            let current = std::fs::symlink_metadata(path)?;
            validate_private_single_link_store(&opened)?;
            validate_private_single_link_store(&current)?;
            if !same_identity(file_identity(&opened), &current) {
                return Err(unsafe_path(
                    "synthetic store identity changed during creation",
                ));
            }
            Ok(ValidatedStoreFile {
                _file: file,
                created: true,
            })
        }
        Err(error) => Err(error),
    }
}

/// Serializes path validation with store provisioning across processes.
///
/// The lock inode is persistent and protected by an operating-system advisory
/// lock. Process exit releases the lock automatically, so stale lock files do
/// not block a later setup or start.
pub fn lock_store_path(path: &Path) -> std::io::Result<StoreProvisionLock> {
    let parent = validated_store_parent(path)?;
    let lock_path = parent.join(".terminalq-store-provision.lock");
    let file = open_nofollow(&lock_path, false).or_else(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            open_lock_file(&lock_path)
        } else {
            Err(error)
        }
    })?;
    let opened = file.metadata()?;
    validate_regular_single_link(
        &opened,
        "synthetic store provision lock must be a single-link regular file",
    )?;
    let identity = file_identity(&opened);
    let current = std::fs::symlink_metadata(&lock_path)?;
    validate_regular_single_link(
        &current,
        "synthetic store provision lock must be a single-link regular file",
    )?;
    if !same_identity(identity, &current) {
        return Err(unsafe_path(
            "synthetic store provision lock identity changed",
        ));
    }
    set_private_file_permissions(&file)?;
    validate_provision_lock(&file.metadata()?)?;

    fs2::FileExt::lock_exclusive(&file)?;

    let current = std::fs::symlink_metadata(&lock_path)?;
    validate_provision_lock(&current)?;
    if !same_identity(identity, &current) {
        return Err(unsafe_path(
            "synthetic store provision lock identity changed while waiting",
        ));
    }
    Ok(StoreProvisionLock { _file: file })
}

async fn acquire_provision_lock(path: &Path) -> std::io::Result<StoreProvisionLock> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || lock_store_path(&path))
        .await
        .map_err(|error| std::io::Error::other(format!("provision lock task failed: {error}")))?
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if parent_metadata.permissions().mode() & 0o077 != 0 {
            return Err(unsafe_path("synthetic store parent must be private"));
        }
    }
    Ok(parent)
}

fn open_lock_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    configure_private_nofollow(&mut options);
    options.open(path)
}

fn open_nofollow(path: &Path, create_new: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(create_new);
    configure_private_nofollow(&mut options);
    options.open(path)
}

fn configure_private_nofollow(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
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

fn validate_provision_lock(metadata: &std::fs::Metadata) -> std::io::Result<()> {
    validate_regular_single_link(
        metadata,
        "synthetic store provision lock must be a single-link regular file",
    )?;
    validate_private_file(metadata, "synthetic store provision lock must be private")
}

fn validate_private_single_link_store(metadata: &std::fs::Metadata) -> std::io::Result<()> {
    validate_regular_single_link(
        metadata,
        "synthetic store must be a single-link regular file",
    )?;
    validate_private_file(metadata, "synthetic store must be private")
}

fn validate_regular_single_link(
    metadata: &std::fs::Metadata,
    message: &'static str,
) -> std::io::Result<()> {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(unsafe_path(message));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(unsafe_path(message));
        }
    }
    Ok(())
}

fn validate_private_file(
    metadata: &std::fs::Metadata,
    message: &'static str,
) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(unsafe_path(message));
        }
    }
    #[cfg(not(unix))]
    let _ = (metadata, message);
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

fn cleanup_store(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(PathBuf::from(format!("{}-wal", path.display())));
    let _ = std::fs::remove_file(PathBuf::from(format!("{}-shm", path.display())));
}

fn unsafe_path(message: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message)
}
