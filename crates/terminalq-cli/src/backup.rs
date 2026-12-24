//! Consistent SQLite backup verification and atomic restore support.

use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use terminalq_store::migrations::{MigrationError, inspect};

/// Verifiable facts about a backup artifact. No application data is included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupReceipt {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
    pub schema_version: u32,
}

/// Backup or restore failure.
#[derive(Debug)]
pub enum BackupError {
    Io(io::Error),
    Sqlite(sqlx::Error),
    Schema(MigrationError),
    UnsafePath(String),
    Verification(String),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "backup I/O failed: {error}"),
            Self::Sqlite(error) => write!(f, "SQLite backup failed: {error}"),
            Self::Schema(error) => write!(f, "backup schema is not supported: {error}"),
            Self::UnsafePath(message) => write!(f, "unsafe backup path: {message}"),
            Self::Verification(message) => write!(f, "backup verification failed: {message}"),
        }
    }
}

impl std::error::Error for BackupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::Schema(error) => Some(error),
            Self::UnsafePath(_) | Self::Verification(_) => None,
        }
    }
}

impl From<io::Error> for BackupError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<sqlx::Error> for BackupError {
    fn from(error: sqlx::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<MigrationError> for BackupError {
    fn from(error: MigrationError) -> Self {
        Self::Schema(error)
    }
}

/// Creates a transactionally consistent SQLite backup at a new path, then
/// validates its schema, integrity and digest before returning it.
pub async fn create_verified_backup(
    source: &Path,
    destination: &Path,
) -> Result<BackupReceipt, BackupError> {
    require_regular_file(source, "source store")?;
    require_new_destination(destination)?;
    let destination_text = destination
        .to_str()
        .ok_or_else(|| BackupError::UnsafePath("backup path must be valid UTF-8".to_owned()))?;

    let options = SqliteConnectOptions::new()
        .filename(source)
        .create_if_missing(false)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let source_schema = inspect(&pool).await?;
    let backup_result = sqlx::query("VACUUM INTO ?")
        .bind(destination_text)
        .execute(&pool)
        .await;
    pool.close().await;
    if let Err(error) = backup_result {
        let _ = fs::remove_file(destination);
        return Err(BackupError::Sqlite(error));
    }

    if let Err(error) = make_private_and_durable(destination) {
        let _ = fs::remove_file(destination);
        return Err(error);
    }
    let receipt = match verify_backup(destination).await {
        Ok(receipt) => receipt,
        Err(error) => {
            let _ = fs::remove_file(destination);
            return Err(error);
        }
    };
    if receipt.schema_version != source_schema.version {
        let _ = fs::remove_file(destination);
        return Err(BackupError::Verification(
            "backup schema version differs from its source".to_owned(),
        ));
    }
    Ok(receipt)
}

/// Validates a backup without changing it.
pub async fn verify_backup(path: &Path) -> Result<BackupReceipt, BackupError> {
    require_regular_file(path, "backup")?;
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .read_only(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let schema = inspect(&pool).await?;
    pool.close().await;

    let (sha256, bytes) = hash_file(path)?;
    Ok(BackupReceipt {
        path: path.to_path_buf(),
        sha256,
        bytes,
        schema_version: schema.version,
    })
}

/// Restores a verified artifact through a private sibling file and an atomic
/// replacement. Invalid artifacts are rejected before the destination changes.
pub async fn restore_verified_backup(
    backup: &Path,
    destination: &Path,
) -> Result<BackupReceipt, BackupError> {
    let expected = verify_backup(backup).await?;
    require_restore_destination(destination)?;
    if destination.exists() && fs::canonicalize(backup)? == fs::canonicalize(destination)? {
        return Err(BackupError::UnsafePath(
            "backup and restore destination must be different files".to_owned(),
        ));
    }
    for sidecar in [
        sqlite_sidecar(destination, "-wal"),
        sqlite_sidecar(destination, "-shm"),
    ] {
        if fs::symlink_metadata(&sidecar).is_ok() {
            return Err(BackupError::UnsafePath(format!(
                "restore destination has active SQLite sidecar {}",
                sidecar.display()
            )));
        }
    }

    let (temp_path, mut temp_file) = create_restore_temp(destination)?;
    let copy_result = (|| -> Result<(), BackupError> {
        let mut source = OpenOptions::new().read(true).open(backup)?;
        io::copy(&mut source, &mut temp_file)?;
        temp_file.flush()?;
        temp_file.sync_all()?;
        drop(temp_file);
        Ok(())
    })();
    if let Err(error) = copy_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }

    let copied = verify_backup(&temp_path).await;
    let copied = match copied {
        Ok(receipt) => receipt,
        Err(error) => {
            let _ = fs::remove_file(&temp_path);
            return Err(error);
        }
    };
    if copied.sha256 != expected.sha256
        || copied.bytes != expected.bytes
        || copied.schema_version != expected.schema_version
    {
        let _ = fs::remove_file(&temp_path);
        return Err(BackupError::Verification(
            "backup changed while it was being restored".to_owned(),
        ));
    }

    if let Err(error) = fs::rename(&temp_path, destination) {
        let _ = fs::remove_file(&temp_path);
        return Err(BackupError::Io(error));
    }
    sync_parent(destination)?;
    let restored = verify_backup(destination).await?;
    if restored.sha256 != expected.sha256 {
        return Err(BackupError::Verification(
            "restored file digest differs from the verified backup".to_owned(),
        ));
    }
    Ok(restored)
}

fn require_new_destination(path: &Path) -> Result<(), BackupError> {
    require_real_parent(path)?;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(BackupError::UnsafePath(format!(
            "destination {} already exists",
            path.display()
        ))),
        Err(error) => Err(BackupError::Io(error)),
    }
}

fn require_restore_destination(path: &Path) -> Result<(), BackupError> {
    require_real_parent(path)?;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => require_regular_file(path, "restore destination"),
        Err(error) => Err(BackupError::Io(error)),
    }
}

fn require_real_parent(path: &Path) -> Result<(), BackupError> {
    let parent = path.parent().ok_or_else(|| {
        BackupError::UnsafePath("destination must have an existing parent directory".to_owned())
    })?;
    let metadata = fs::symlink_metadata(parent)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(BackupError::UnsafePath(format!(
            "parent {} must be a real directory",
            parent.display()
        )));
    }
    Ok(())
}

fn require_regular_file(path: &Path, description: &str) -> Result<(), BackupError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(BackupError::UnsafePath(format!(
            "{description} {} must be a real file",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(BackupError::UnsafePath(format!(
                "{description} {} must not be hard-linked",
                path.display()
            )));
        }
    }
    Ok(())
}

fn make_private_and_durable(path: &Path) -> Result<(), BackupError> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.sync_all()?;
    sync_parent(path)
}

fn create_restore_temp(destination: &Path) -> Result<(PathBuf, fs::File), BackupError> {
    let parent = destination.parent().ok_or_else(|| {
        BackupError::UnsafePath("restore destination must have a parent directory".to_owned())
    })?;
    let name = destination
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("store.sqlite3");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for sequence in 0..16_u8 {
        let path = parent.join(format!(
            ".{name}.restore-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(BackupError::Io(error)),
        }
    }
    Err(BackupError::UnsafePath(
        "cannot allocate a private restore file".to_owned(),
    ))
}

fn hash_file(path: &Path) -> Result<(String, u64), BackupError> {
    let mut file = OpenOptions::new().read(true).open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut bytes = 0_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        bytes = bytes
            .checked_add(read as u64)
            .ok_or_else(|| BackupError::Verification("backup size overflow".to_owned()))?;
    }
    Ok((format!("{:x}", hasher.finalize()), bytes))
}

fn sqlite_sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn sync_parent(path: &Path) -> Result<(), BackupError> {
    let parent = path.parent().ok_or_else(|| {
        BackupError::UnsafePath("backup path must have a parent directory".to_owned())
    })?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
