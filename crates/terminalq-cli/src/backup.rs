//! Consistent SQLite backup verification and atomic restore support.

use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use terminalq_store::migrations::{MigrationError, inspect};

const SQLITE_SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Verifiable facts about a backup artifact. No application data is included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupReceipt {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
    pub schema_version: u32,
}

/// Whether the switched store was durably re-verified after its atomic replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreOutcome {
    VerifiedDurable,
    CommittedWithWarning(String),
}

/// Result of a restore, including the retained pre-restore recovery artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReceipt {
    pub restored: BackupReceipt,
    pub recovery: Option<BackupReceipt>,
    pub outcome: RestoreOutcome,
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

struct PrivateWorkspace {
    path: PathBuf,
}

impl PrivateWorkspace {
    fn create(destination: &Path, purpose: &str) -> Result<Self, BackupError> {
        let parent = effective_parent(destination);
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
                ".{name}.{purpose}-{}-{nonce}-{sequence}",
                std::process::id()
            ));
            #[cfg(unix)]
            let result = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700).create(&path)
            };
            #[cfg(not(unix))]
            let result = fs::create_dir(&path);
            match result {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(BackupError::Io(error)),
            }
        }
        Err(BackupError::UnsafePath(format!(
            "cannot allocate a private {purpose} workspace"
        )))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for PrivateWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Creates a transactionally consistent SQLite snapshot privately, verifies it,
/// then publishes it without replacing a destination created concurrently.
pub async fn create_verified_backup(
    source: &Path,
    destination: &Path,
) -> Result<BackupReceipt, BackupError> {
    require_regular_file(source, "source store")?;
    require_new_destination(destination)?;
    let workspace = PrivateWorkspace::create(destination, "backup")?;
    let snapshot = workspace.file("snapshot.sqlite3");
    let snapshot_text = snapshot
        .to_str()
        .ok_or_else(|| BackupError::UnsafePath("backup path must be valid UTF-8".to_owned()))?;

    let pool = open_pool(source, false).await?;
    let source_schema = inspect(&pool).await?;
    if source_schema.version == 0 {
        pool.close().await;
        return Err(BackupError::Verification(
            "source store is uninitialized".to_owned(),
        ));
    }
    let backup_result = sqlx::query("VACUUM INTO ?")
        .bind(snapshot_text)
        .execute(&pool)
        .await;
    pool.close().await;
    backup_result.map_err(BackupError::Sqlite)?;

    make_private_and_durable(&snapshot)?;
    let private_receipt = verify_backup(&snapshot).await?;
    if private_receipt.schema_version != source_schema.version {
        return Err(BackupError::Verification(
            "backup schema version differs from its source".to_owned(),
        ));
    }
    publish_no_replace(&snapshot, destination)?;
    sync_parent(destination)?;
    Ok(BackupReceipt {
        path: destination.to_path_buf(),
        sha256: private_receipt.sha256,
        bytes: private_receipt.bytes,
        schema_version: private_receipt.schema_version,
    })
}

/// Validates a standalone backup artifact without changing it.
pub async fn verify_backup(path: &Path) -> Result<BackupReceipt, BackupError> {
    let metadata = require_regular_file(path, "backup")?;
    if metadata.len() == 0 {
        return Err(BackupError::Verification(
            "backup artifact is empty".to_owned(),
        ));
    }
    reject_sqlite_sidecars(path, "backup artifact")?;
    let pool = open_read_only_pool(path).await?;
    let schema = inspect(&pool).await?;
    pool.close().await;
    if schema.version == 0 {
        return Err(BackupError::Verification(
            "backup artifact is an uninitialized SQLite database".to_owned(),
        ));
    }
    reject_sqlite_sidecars(path, "backup artifact")?;
    let (sha256, bytes) = hash_file(path)?;
    reject_sqlite_sidecars(path, "backup artifact")?;
    if bytes == 0 {
        return Err(BackupError::Verification(
            "backup artifact is empty".to_owned(),
        ));
    }
    Ok(BackupReceipt {
        path: path.to_path_buf(),
        sha256,
        bytes,
        schema_version: schema.version,
    })
}

/// Restores a verified artifact. Existing stores are switched only while an
/// exclusive SQLite maintenance lock is held, after a durable recovery copy is
/// retained. No fallible post-switch step is reported as a pre-switch failure.
pub async fn restore_verified_backup(
    backup: &Path,
    destination: &Path,
) -> Result<RestoreReceipt, BackupError> {
    let expected = verify_backup(backup).await?;
    require_restore_destination(destination)?;
    if destination.exists() && fs::canonicalize(backup)? == fs::canonicalize(destination)? {
        return Err(BackupError::UnsafePath(
            "backup and restore destination must be different files".to_owned(),
        ));
    }
    reject_sqlite_sidecars(destination, "restore destination")?;

    let workspace = PrivateWorkspace::create(destination, "restore")?;
    let replacement = workspace.file("replacement.sqlite3");
    copy_owned_file(backup, &replacement)?;
    make_private_and_durable(&replacement)?;
    reject_sqlite_sidecars(backup, "backup artifact")?;
    let copied = verify_backup(&replacement).await?;
    if !same_artifact(&copied, &expected) {
        return Err(BackupError::Verification(
            "backup changed while it was being restored".to_owned(),
        ));
    }

    let recovery = if destination.exists() {
        Some(replace_existing_with_recovery(destination, &replacement, &workspace, &copied).await?)
    } else {
        publish_no_replace(&replacement, destination)?;
        None
    };

    let restored = BackupReceipt {
        path: destination.to_path_buf(),
        sha256: expected.sha256,
        bytes: expected.bytes,
        schema_version: expected.schema_version,
    };
    let outcome = post_commit_outcome(destination, &restored).await;
    Ok(RestoreReceipt {
        restored,
        recovery,
        outcome,
    })
}

async fn replace_existing_with_recovery(
    destination: &Path,
    replacement: &Path,
    workspace: &PrivateWorkspace,
    expected_replacement: &BackupReceipt,
) -> Result<BackupReceipt, BackupError> {
    let locked_identity = file_identity(destination)?;
    let pool = open_pool(destination, false).await?;
    let original_journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await?;
    let delete_journal: String = match sqlx::query_scalar("PRAGMA journal_mode = DELETE")
        .fetch_one(&pool)
        .await
    {
        Ok(mode) => mode,
        Err(error) => {
            pool.close().await;
            return Err(BackupError::Sqlite(error));
        }
    };
    if !delete_journal.eq_ignore_ascii_case("delete") {
        restore_journal_mode(&pool, &original_journal).await;
        pool.close().await;
        return Err(BackupError::Verification(
            "could not enter rollback-journal maintenance mode".to_owned(),
        ));
    }
    if let Err(error) = reject_sqlite_sidecars(destination, "restore destination") {
        restore_journal_mode(&pool, &original_journal).await;
        pool.close().await;
        return Err(error);
    }

    let transaction = match pool.begin_with("BEGIN EXCLUSIVE").await {
        Ok(transaction) => transaction,
        Err(error) => {
            restore_journal_mode(&pool, &original_journal).await;
            pool.close().await;
            return Err(BackupError::Sqlite(error));
        }
    };
    let preparation = prepare_recovery(
        destination,
        replacement,
        workspace,
        expected_replacement,
        &locked_identity,
    )
    .await;
    let recovery = match preparation {
        Ok(recovery) => recovery,
        Err(error) => {
            let _ = transaction.rollback().await;
            restore_journal_mode(&pool, &original_journal).await;
            pool.close().await;
            return Err(error);
        }
    };

    if let Err(error) = fs::rename(replacement, destination) {
        let _ = fs::remove_file(&recovery.path);
        let _ = transaction.rollback().await;
        restore_journal_mode(&pool, &original_journal).await;
        pool.close().await;
        return Err(BackupError::Io(error));
    }

    // The switch is committed at rename. Lock release failures cannot honestly
    // turn that committed state change back into a pre-commit error.
    let _ = transaction.rollback().await;
    pool.close().await;
    Ok(recovery)
}

async fn prepare_recovery(
    destination: &Path,
    replacement: &Path,
    workspace: &PrivateWorkspace,
    expected_replacement: &BackupReceipt,
    locked_identity: &FileIdentity,
) -> Result<BackupReceipt, BackupError> {
    reject_sqlite_sidecars(destination, "restore destination")?;
    if file_identity(destination)? != *locked_identity {
        return Err(BackupError::UnsafePath(
            "restore destination changed before the maintenance lock was acquired".to_owned(),
        ));
    }
    let replacement_now = verify_backup(replacement).await?;
    if !same_artifact(&replacement_now, expected_replacement) {
        return Err(BackupError::Verification(
            "verified replacement changed before the atomic switch".to_owned(),
        ));
    }

    let recovery_temp = workspace.file("recovery.sqlite3");
    copy_owned_file(destination, &recovery_temp)?;
    make_private_and_durable(&recovery_temp)?;
    let recovery = verify_backup(&recovery_temp).await?;
    publish_unique_recovery(&recovery_temp, destination, recovery)
}

async fn post_commit_outcome(destination: &Path, expected: &BackupReceipt) -> RestoreOutcome {
    let mut warnings = Vec::new();
    if let Err(error) = sync_parent(destination) {
        warnings.push(format!("parent directory sync failed: {error}"));
    }
    match verify_backup(destination).await {
        Ok(actual) if same_artifact(&actual, expected) => {}
        Ok(_) => {
            warnings.push("restored store digest or schema differs from the backup".to_owned())
        }
        Err(error) => warnings.push(format!("restored store re-verification failed: {error}")),
    }
    if warnings.is_empty() {
        RestoreOutcome::VerifiedDurable
    } else {
        RestoreOutcome::CommittedWithWarning(warnings.join("; "))
    }
}

async fn open_pool(path: &Path, create: bool) -> Result<SqlitePool, BackupError> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(create)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(100));
    Ok(SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?)
}

async fn open_read_only_pool(path: &Path) -> Result<SqlitePool, BackupError> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .read_only(true)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(100));
    Ok(SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?)
}

async fn restore_journal_mode(pool: &SqlitePool, original: &str) {
    if original.eq_ignore_ascii_case("wal") {
        let _ = sqlx::query("PRAGMA journal_mode = WAL").execute(pool).await;
    }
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
        Ok(_) => {
            require_regular_file(path, "restore destination")?;
            Ok(())
        }
        Err(error) => Err(BackupError::Io(error)),
    }
}

fn require_real_parent(path: &Path) -> Result<(), BackupError> {
    let parent = effective_parent(path);
    let metadata = fs::symlink_metadata(parent)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(BackupError::UnsafePath(format!(
            "parent {} must be a real directory",
            parent.display()
        )));
    }
    Ok(())
}

fn effective_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn require_regular_file(path: &Path, description: &str) -> Result<fs::Metadata, BackupError> {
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
    Ok(metadata)
}

fn reject_sqlite_sidecars(path: &Path, description: &str) -> Result<(), BackupError> {
    for suffix in SQLITE_SIDECARS {
        let sidecar = sqlite_sidecar(path, suffix);
        match fs::symlink_metadata(&sidecar) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(BackupError::UnsafePath(format!(
                    "{description} has SQLite sidecar {}",
                    sidecar.display()
                )));
            }
            Err(error) => return Err(BackupError::Io(error)),
        }
    }
    Ok(())
}

fn copy_owned_file(source: &Path, destination: &Path) -> Result<(), BackupError> {
    let mut input = OpenOptions::new().read(true).open(source)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.open(destination)?;
    io::copy(&mut input, &mut output)?;
    output.flush()?;
    output.sync_all()?;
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

fn publish_no_replace(source: &Path, destination: &Path) -> Result<(), BackupError> {
    match fs::hard_link(source, destination) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(BackupError::UnsafePath(format!(
                "destination {} was created concurrently",
                destination.display()
            )));
        }
        Err(error) => return Err(BackupError::Io(error)),
    }
    fs::remove_file(source)?;
    Ok(())
}

fn publish_unique_recovery(
    source: &Path,
    destination: &Path,
    receipt: BackupReceipt,
) -> Result<BackupReceipt, BackupError> {
    let parent = effective_parent(destination);
    let name = destination
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("store.sqlite3");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for sequence in 0..16_u8 {
        let recovery_path = parent.join(format!(
            ".{name}.recovery-{}-{nonce}-{sequence}.sqlite3",
            std::process::id()
        ));
        match fs::hard_link(source, &recovery_path) {
            Ok(()) => {
                fs::remove_file(source)?;
                sync_parent(&recovery_path)?;
                return Ok(BackupReceipt {
                    path: recovery_path,
                    sha256: receipt.sha256,
                    bytes: receipt.bytes,
                    schema_version: receipt.schema_version,
                });
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(BackupError::Io(error)),
        }
    }
    Err(BackupError::UnsafePath(
        "cannot publish a unique pre-restore recovery artifact".to_owned(),
    ))
}

fn same_artifact(left: &BackupReceipt, right: &BackupReceipt) -> bool {
    left.sha256 == right.sha256
        && left.bytes == right.bytes
        && left.schema_version == right.schema_version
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
    fs::File::open(effective_parent(path))?.sync_all()?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(not(unix))]
    canonical: PathBuf,
}

fn file_identity(path: &Path) -> Result<FileIdentity, BackupError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(path)?;
        Ok(FileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        Ok(FileIdentity {
            canonical: fs::canonicalize(path)?,
        })
    }
}
