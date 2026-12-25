//! Safe bootstrap of the deterministic synthetic Night Wire store.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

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
///
/// Schema inspection and migration reuse [`startup::open_local`] semantics, so
/// foreign, future, partial or tampered stores fail closed before any journal
/// mode or schema write. A fresh store is initialized transactionally with its
/// migration ledger and version marker.
pub async fn provision_night_wire_store(path: &Path) -> Result<(), sqlx::Error> {
    let _provision_lock = acquire_provision_lock(path)
        .await
        .map_err(sqlx::Error::Io)?;
    // Serialize provisioning against the single active server. The provision
    // lock is always acquired first, then the startup ownership lock, matching
    // startup's order (prepare uses only the provision lock and releases it
    // before initialize_services takes ownership). A setup invoked while a
    // server owns the store fails closed before opening SQLite or touching any
    // database sidecar.
    let _ownership = crate::startup::acquire_local_ownership(path).map_err(map_ownership_error)?;
    let validated = open_validated_store(path).map_err(sqlx::Error::Io)?;
    let result = initialize_store(path).await;
    if result.is_err() && validated.created {
        cleanup_store(path);
    }
    result
}

fn map_ownership_error(error: crate::startup::StoreOwnershipError) -> sqlx::Error {
    match error {
        crate::startup::StoreOwnershipError::AlreadyOwned => sqlx::Error::Io(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            error.to_string(),
        )),
        crate::startup::StoreOwnershipError::Io(error) => sqlx::Error::Io(error),
    }
}

fn open_validated_store(path: &Path) -> std::io::Result<ValidatedStoreFile> {
    validated_store_parent(path)?;
    // Validate the SHM sidecar before touching or creating the real database.
    crate::startup::validate_store_sidecar(
        path,
        "-shm",
        "synthetic store SHM sidecar must be a single-link regular file",
    )?;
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
    let wal_path = sidecar_path(path, "-wal");
    let shm_path = sidecar_path(path, "-shm");
    let wal_preexisting = std::fs::symlink_metadata(&wal_path).is_ok();
    let shm_preexisting = std::fs::symlink_metadata(&shm_path).is_ok();
    let pool = crate::startup::open_local(path, true).await?;
    let checkpoint_result: Result<(i64, i64, i64), sqlx::Error> =
        sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(&pool)
            .await;
    let checkpoint = match checkpoint_result {
        Ok(checkpoint) => checkpoint,
        Err(error) => {
            // Close every connection before the caller can remove the store
            // or any sidecar on the failed fresh-provisioning path.
            pool.close().await;
            return Err(error);
        }
    };
    if checkpoint.0 != 0 || checkpoint.1 != checkpoint.2 {
        pool.close().await;
        return Err(sqlx::Error::Protocol(format!(
            "synthetic store checkpoint did not complete cleanly: busy={}, log={}, checkpointed={}",
            checkpoint.0, checkpoint.1, checkpoint.2
        )));
    }
    pool.close().await;

    // SQLite may leave a zero-length WAL and a reused SHM after closing the
    // last connection on some platforms/timings. A freshly provisioned store
    // must be self-contained: remove sidecars that did not exist before this
    // provisioning once the WAL proves fully checkpointed.
    if !wal_preexisting {
        match std::fs::symlink_metadata(&wal_path) {
            Ok(metadata) => {
                if !already_unlinked(&metadata) {
                    validate_regular_single_link(
                        &metadata,
                        "synthetic store WAL sidecar must be a single-link regular file",
                    )?;
                    if metadata.len() != 0 {
                        return Err(sqlx::Error::Protocol(format!(
                            "synthetic store WAL retained {} uncheckpointed bytes",
                            metadata.len()
                        )));
                    }
                    match std::fs::remove_file(&wal_path) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(sqlx::Error::Io(error)),
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(sqlx::Error::Io(error)),
        }
    }
    if !shm_preexisting {
        match std::fs::symlink_metadata(&shm_path) {
            Ok(metadata) => {
                if !already_unlinked(&metadata) {
                    validate_regular_single_link(
                        &metadata,
                        "synthetic store SHM sidecar must be a single-link regular file",
                    )?;
                    match std::fs::remove_file(&shm_path) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(sqlx::Error::Io(error)),
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(sqlx::Error::Io(error)),
        }
    }
    Ok(())
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut sidecar = path.as_os_str().to_os_string();
    sidecar.push(suffix);
    PathBuf::from(sidecar)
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
    remove_owned_regular_file(path);
    remove_owned_regular_file(&sidecar_path(path, "-wal"));
    remove_owned_regular_file(&sidecar_path(path, "-shm"));
}

fn remove_owned_regular_file(path: &Path) {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if already_unlinked(&metadata)
        || validate_regular_single_link(
            &metadata,
            "store cleanup target must be a single-link regular file",
        )
        .is_err()
    {
        return;
    }
    let _ = std::fs::remove_file(path);
}

/// A concurrent SQLite connection close may unlink a sidecar while path
/// metadata is being read; `nlink == 0` means the entry is already gone.
fn already_unlinked(metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.nlink() == 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

fn unsafe_path(message: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn cleanup_store_preserves_non_utf8_sidecar_path_bytes() {
        let root = std::env::temp_dir().join(format!(
            "terminalq-provision-cleanup-nonutf8-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create scratch root");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
            .expect("private scratch root");

        let name = OsString::from_vec(b"store-\xff.sqlite3".to_vec());
        let store = root.join(&name);
        let wal = sidecar_path(&store, "-wal");
        let shm = sidecar_path(&store, "-shm");
        std::fs::write(&store, b"store").expect("write store");
        std::fs::write(&wal, b"wal").expect("write non-utf8 wal sidecar");
        std::fs::write(&shm, b"shm").expect("write non-utf8 shm sidecar");

        // The lossy display form is a distinct pathname; cleanup must never
        // touch it instead of the real byte-preserving sidecar names.
        let lossy_wal = PathBuf::from(format!("{}-wal", store.display()));
        let lossy_shm = PathBuf::from(format!("{}-shm", store.display()));
        assert_ne!(lossy_wal, wal, "lossy sidecar path must differ");
        std::fs::write(&lossy_wal, b"sentinel-wal").expect("write lossy wal sentinel");
        std::fs::write(&lossy_shm, b"sentinel-shm").expect("write lossy shm sentinel");

        cleanup_store(&store);

        assert!(
            !store.exists() && !wal.exists() && !shm.exists(),
            "cleanup must remove the store and its byte-preserving sidecars"
        );
        assert_eq!(
            std::fs::read(&lossy_wal).expect("lossy wal sentinel preserved"),
            b"sentinel-wal"
        );
        assert_eq!(
            std::fs::read(&lossy_shm).expect("lossy shm sentinel preserved"),
            b"sentinel-shm"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
