//! Consistent SQLite backup verification and atomic restore support.

use sha2::{Digest, Sha256};
use sqlx::pool::PoolConnection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Connection, Sqlite, SqliteConnection, SqlitePool};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::migrations::{MigrationError, MigrationReport, inspect, migrate};

const SQLITE_SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];
const SQLITE_PRIMARY_RESULT_MASK: i32 = 0xff;
const SQLITE_BUSY: i32 = 5;
const SQLITE_LOCKED: i32 = 6;
const SQLITE_CORRUPT: i32 = 11;
const SQLITE_NOTADB: i32 = 26;
const MAINTENANCE_BUSY_TIMEOUT: Duration = Duration::from_secs(3);

/// Verification status of a published backup or raw recovery artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupOutcome {
    VerifiedDurable,
    UnverifiedRecovery,
    CommittedWithWarning(String),
}

/// Verifiable facts about a backup artifact. No application data is included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupReceipt {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
    pub schema_version: u32,
    pub outcome: BackupOutcome,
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

/// Application startup result. A supported upgrade always carries the retained
/// verified pre-upgrade artifact that made the migration recoverable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreInitializationReceipt {
    pub migration: MigrationReport,
    pub recovery_backup: Option<BackupReceipt>,
    pub maintenance_warning: Option<String>,
}

/// Failure while preparing the application store for use.
#[derive(Debug)]
pub enum StoreInitializationError {
    Backup(BackupError),
    MigrationRecovered {
        migration: MigrationError,
        recovery_backup: BackupReceipt,
        restore: RestoreReceipt,
    },
    MigrationRecoveryFailed {
        migration: MigrationError,
        recovery_backup: BackupReceipt,
        restore: BackupError,
    },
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

impl fmt::Display for StoreInitializationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backup(error) => write!(
                formatter,
                "application store initialization failed: {error}"
            ),
            Self::MigrationRecovered {
                migration,
                recovery_backup,
                ..
            } => write!(
                formatter,
                "store migration failed and the verified recovery backup {} was restored: {migration}",
                recovery_backup.path.display()
            ),
            Self::MigrationRecoveryFailed {
                migration,
                recovery_backup,
                restore,
            } => write!(
                formatter,
                "store migration failed ({migration}); restoring verified recovery backup {} also failed: {restore}",
                recovery_backup.path.display()
            ),
        }
    }
}

impl std::error::Error for StoreInitializationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backup(error) => Some(error),
            Self::MigrationRecovered { migration, .. }
            | Self::MigrationRecoveryFailed { migration, .. } => Some(migration),
        }
    }
}

impl From<BackupError> for StoreInitializationError {
    fn from(error: BackupError) -> Self {
        Self::Backup(error)
    }
}

fn classify_maintenance_begin_error(error: sqlx::Error, exclusive: bool) -> BackupError {
    if exclusive && is_sqlite_contention(&error) {
        BackupError::Verification(
            "store maintenance requires every coordinated pool to be closed".to_owned(),
        )
    } else {
        BackupError::Sqlite(error)
    }
}

fn sqlite_primary_code(error: &sqlx::Error) -> Option<i32> {
    error
        .as_database_error()
        .and_then(|database_error| database_error.code())
        .and_then(|code| code.parse::<i32>().ok())
        .map(|code| code & SQLITE_PRIMARY_RESULT_MASK)
}

fn is_sqlite_contention(error: &sqlx::Error) -> bool {
    matches!(
        sqlite_primary_code(error),
        Some(SQLITE_BUSY | SQLITE_LOCKED)
    )
}

fn is_sqlite_corruption(error: &sqlx::Error) -> bool {
    matches!(
        sqlite_primary_code(error),
        Some(SQLITE_CORRUPT | SQLITE_NOTADB)
    )
}

#[derive(Debug)]
struct StoreMaintenanceLock {
    connection: Option<SqliteConnection>,
}

impl StoreMaintenanceLock {
    async fn shared(store: &Path) -> Result<Self, BackupError> {
        Self::acquire(store, false).await
    }

    async fn exclusive(store: &Path) -> Result<Self, BackupError> {
        Self::acquire(store, true).await
    }

    async fn acquire(store: &Path, exclusive: bool) -> Result<Self, BackupError> {
        require_real_parent(store)?;
        let lock_path = maintenance_lock_path(store);
        prepare_maintenance_lock_file(&lock_path)?;

        let options = SqliteConnectOptions::new()
            .filename(&lock_path)
            .create_if_missing(false)
            .busy_timeout(MAINTENANCE_BUSY_TIMEOUT);
        let mut connection = SqliteConnection::connect_with(&options).await?;
        let begin = if exclusive {
            sqlx::query("BEGIN EXCLUSIVE")
                .execute(&mut connection)
                .await
        } else {
            sqlx::query("BEGIN").execute(&mut connection).await
        };
        if let Err(error) = begin {
            let _ = connection.close().await;
            return Err(classify_maintenance_begin_error(error, exclusive));
        }
        if !exclusive {
            if let Err(error) = sqlx::query("SELECT COUNT(*) FROM sqlite_schema")
                .execute(&mut connection)
                .await
            {
                let _ = sqlx::query("ROLLBACK").execute(&mut connection).await;
                let _ = connection.close().await;
                return Err(BackupError::Sqlite(error));
            }
        }
        Ok(Self {
            connection: Some(connection),
        })
    }

    async fn release(mut self) -> Result<(), BackupError> {
        let Some(mut connection) = self.connection.take() else {
            return Ok(());
        };
        sqlx::query("ROLLBACK").execute(&mut connection).await?;
        connection.close().await?;
        Ok(())
    }
}

#[derive(Debug)]
struct CoordinatedStorePoolInner {
    pool: SqlitePool,
    maintenance_lock: Mutex<Option<StoreMaintenanceLock>>,
}

/// Cloneable application pool handle whose maintenance lease remains live until
/// every pool clone and acquired connection is gone. Public callers cannot
/// extract a raw `SqlitePool`; crate-internal callers that construct a
/// `PreferenceStore` via [`Self::preference_store`] must drop it before closing
/// the coordinated pool so no detached handle outlives the lease.
#[derive(Debug, Clone)]
pub struct CoordinatedStorePool {
    inner: Arc<CoordinatedStorePoolInner>,
}

/// Acquired SQLite connection that retains a clone of its pool's maintenance
/// lease until the connection itself is dropped.
#[derive(Debug)]
pub struct CoordinatedConnection {
    connection: PoolConnection<Sqlite>,
    _lease: CoordinatedStorePool,
}

impl Deref for CoordinatedConnection {
    type Target = SqliteConnection;

    fn deref(&self) -> &Self::Target {
        &self.connection
    }
}

impl DerefMut for CoordinatedConnection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.connection
    }
}

impl CoordinatedStorePool {
    pub async fn acquire(&self) -> Result<CoordinatedConnection, BackupError> {
        let connection = self.inner.pool.acquire().await?;
        Ok(CoordinatedConnection {
            connection,
            _lease: self.clone(),
        })
    }

    pub(crate) fn preference_store(&self) -> terminalq_store::preferences::PreferenceStore {
        terminalq_store::preferences::PreferenceStore::new(self.inner.pool.clone())
    }

    pub async fn close(self) -> Result<(), BackupError> {
        let inner = Arc::try_unwrap(self.inner).map_err(|remaining| {
            drop(remaining);
            BackupError::Verification(
                "cannot close coordinated pool while clones or connections remain".to_owned(),
            )
        })?;
        let CoordinatedStorePoolInner {
            pool,
            maintenance_lock,
        } = inner;
        // A shared maintenance lease proves only that restore is excluded. Other
        // coordinated pools may still own SQLite's WAL/SHM state, so pool close
        // must leave checkpointing, journal transitions, and sidecar retirement
        // entirely to SQLite.
        pool.close().await;
        drop(pool);
        let maintenance_lock = maintenance_lock.into_inner().map_err(|_| {
            BackupError::Verification("coordinated pool maintenance lease is poisoned".to_owned())
        })?;
        if let Some(maintenance_lock) = maintenance_lock {
            maintenance_lock.release().await
        } else {
            Ok(())
        }
    }
}

struct OpenedStoreIdentity {
    requested_path: PathBuf,
    canonical_path: PathBuf,
    file: fs::File,
    identity: FileIdentity,
    description: &'static str,
    strict_requested_path: bool,
}

impl OpenedStoreIdentity {
    fn open(requested_path: &Path) -> Result<Self, BackupError> {
        Self::open_inner(requested_path, "application store", false)
    }

    fn open_strict(requested_path: &Path, description: &'static str) -> Result<Self, BackupError> {
        Self::open_inner(requested_path, description, true)
    }

    fn open_inner(
        requested_path: &Path,
        description: &'static str,
        strict_requested_path: bool,
    ) -> Result<Self, BackupError> {
        require_real_parent(requested_path)?;
        let canonical_path = fs::canonicalize(requested_path)?;
        require_real_parent(&canonical_path)?;

        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        // A strict identity opens the public path itself with O_NOFOLLOW, so a
        // symlink swap cannot silently redirect validation or descriptor-bound
        // permission changes to an alias. Alias-tolerant callers open the
        // canonical path and validate the requested alias below.
        let opened_path = if strict_requested_path {
            requested_path
        } else {
            &canonical_path
        };
        let file = options.open(opened_path)?;
        let metadata = file.metadata()?;
        validate_regular_metadata(&metadata, opened_path, description)?;
        let identity = descriptor_identity(opened_path, &metadata)?;
        if (strict_requested_path && file_identity(requested_path)? != identity)
            || file_identity(&canonical_path)? != identity
        {
            return Err(BackupError::UnsafePath(format!(
                "{description} changed while its canonical descriptor was opened"
            )));
        }

        let opened = Self {
            requested_path: requested_path.to_path_buf(),
            canonical_path,
            file,
            identity,
            description,
            strict_requested_path,
        };
        opened.require_alias_unchanged()?;
        Ok(opened)
    }

    fn requested_path(&self) -> &Path {
        &self.requested_path
    }

    fn canonical_path(&self) -> &Path {
        &self.canonical_path
    }

    fn require_alias_unchanged(&self) -> Result<(), BackupError> {
        let descriptor_metadata = self.file.metadata()?;
        validate_regular_metadata(&descriptor_metadata, &self.canonical_path, self.description)?;
        if self.strict_requested_path {
            let requested_metadata = fs::symlink_metadata(&self.requested_path)?;
            if requested_metadata.file_type().is_symlink()
                || !requested_metadata.is_file()
                || file_identity(&self.requested_path)? != self.identity
            {
                return Err(BackupError::UnsafePath(format!(
                    "{} public path changed after its descriptor was validated",
                    self.description
                )));
            }
        }
        let resolved = fs::canonicalize(&self.requested_path)?;
        if resolved != self.canonical_path
            || descriptor_identity(&self.canonical_path, &descriptor_metadata)? != self.identity
            || file_identity(&resolved)? != self.identity
        {
            return Err(BackupError::UnsafePath(format!(
                "{} alias changed while its maintenance identity was established",
                self.description
            )));
        }
        Ok(())
    }

    /// Tighten permissions and durability through the validated descriptor. The
    /// public path is only revalidated; it is never opened or chmodded again.
    fn make_private_and_durable(&self) -> Result<(), BackupError> {
        self.require_alias_unchanged()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            self.file
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        self.file.sync_all()?;
        sync_parent(&self.canonical_path)?;
        self.require_alias_unchanged()
    }
}

/// Opens an application pool under the shared side of the restore maintenance
/// protocol. Every clone and acquired connection retains the lease.
pub async fn open_coordinated_pool(
    options: SqliteConnectOptions,
) -> Result<CoordinatedStorePool, BackupError> {
    let requested_store_path = options.get_filename().to_path_buf();
    let store_identity = OpenedStoreIdentity::open(&requested_store_path)?;
    let store_path = store_identity.canonical_path().to_path_buf();
    let maintenance_lock = StoreMaintenanceLock::shared(&store_path).await?;
    if let Err(error) = store_identity.require_alias_unchanged() {
        let _ = maintenance_lock.release().await;
        return Err(error);
    }

    // SQLite must open the same canonical path whose descriptor established the
    // maintenance domain. The caller's alias is no longer trusted after this point.
    let canonical_options = options.filename(&store_path);
    let pool_result = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(canonical_options)
        .await;
    match pool_result {
        Ok(pool) => {
            if let Err(error) = store_identity.require_alias_unchanged() {
                pool.close().await;
                let _ = maintenance_lock.release().await;
                return Err(error);
            }
            Ok(CoordinatedStorePool {
                inner: Arc::new(CoordinatedStorePoolInner {
                    pool,
                    maintenance_lock: Mutex::new(Some(maintenance_lock)),
                }),
            })
        }
        Err(error) => {
            let _ = maintenance_lock.release().await;
            Err(BackupError::Sqlite(error))
        }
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

    fn cleanup(&self) -> Result<(), io::Error> {
        fs::remove_dir_all(&self.path)
    }
}

impl Drop for PrivateWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Prepares the application store for use. Fresh stores initialize directly;
/// every supported existing upgrade first retains and re-verifies a durable
/// recovery artifact. A failed migration restores that artifact before startup
/// reports failure.
#[allow(clippy::result_large_err)]
pub async fn initialize_application_store(
    store: &Path,
) -> Result<StoreInitializationReceipt, StoreInitializationError> {
    require_application_store_path(store)?;
    let maintenance = StoreMaintenanceLock::exclusive(store).await?;
    let result = initialize_application_store_locked(store)
        .await
        .map(|(receipt, _identity)| receipt);
    let release = maintenance.release().await;
    match (result, release) {
        (Ok(mut receipt), Err(error)) => {
            receipt.maintenance_warning = Some(format!(
                "exclusive initialization maintenance lease release failed: {error}"
            ));
            Ok(receipt)
        }
        (result, _) => result,
    }
}

/// Initializes or migrates the application store, synchronizes the `_sqlx_migrations`
/// ledger, and loads owner principals all inside a single exclusive
/// [`StoreMaintenanceLock`] scope with `busy_timeout`, preventing any unlocked write
/// window between schema migration and ledger synchronization.
#[allow(clippy::result_large_err)]
pub(crate) async fn initialize_application_store_and_sync_ledger(
    store: &Path,
) -> Result<(StoreInitializationReceipt, Vec<String>), StoreInitializationError> {
    require_application_store_path(store)?;
    let maintenance = StoreMaintenanceLock::exclusive(store).await?;
    let init_and_sync = async {
        let (receipt, identity) = initialize_application_store_locked(store).await?;
        identity.require_alias_unchanged()?;
        let canonical = identity.canonical_path().to_path_buf();
        let options = SqliteConnectOptions::new()
            .filename(&canonical)
            .create_if_missing(false)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .map_err(BackupError::Sqlite)?;
        let sync_result = terminalq_store::encrypted_backup::sync_sqlx_migration_ledger(&pool)
            .await
            .map_err(|err| match err {
                terminalq_store::encrypted_backup::EncryptedBackupError::Sqlite(sqlite) => {
                    BackupError::Sqlite(sqlite)
                }
                other => BackupError::UnsafePath(other.to_string()),
            });
        let owners = if sync_result.is_ok() {
            sqlx::query_scalar::<_, String>(
                "SELECT id FROM principals WHERE kind = 'human' ORDER BY id ASC",
            )
            .fetch_all(&pool)
            .await
            .unwrap_or_default()
        } else {
            Vec::new()
        };
        pool.close().await;
        sync_result?;
        identity.require_alias_unchanged()?;
        Ok::<(StoreInitializationReceipt, Vec<String>), StoreInitializationError>((receipt, owners))
    }
    .await;
    let release = maintenance.release().await;
    match (init_and_sync, release) {
        (Ok((mut receipt, owners)), Err(error)) => {
            receipt.maintenance_warning = Some(format!(
                "exclusive initialization maintenance lease release failed: {error}"
            ));
            Ok((receipt, owners))
        }
        (result, _) => result,
    }
}

/// Initializes the production store and opens its live SQLite pool before
/// handing the exclusive maintenance domain over to a shared runtime lease.
/// A pinned read transaction keeps the opened store observable to restore for
/// the whole handoff, so replacement cannot interleave between initialization
/// and server ownership.
#[allow(clippy::result_large_err)]
pub async fn initialize_application_store_for_runtime(
    store: &Path,
) -> Result<(StoreInitializationReceipt, CoordinatedStorePool), StoreInitializationError> {
    require_application_store_path(store)?;
    let maintenance = StoreMaintenanceLock::exclusive(store).await?;
    let (receipt, identity) = match initialize_application_store_locked(store).await {
        Ok(result) => result,
        Err(error) => {
            let _ = maintenance.release().await;
            return Err(error);
        }
    };

    if let Err(error) = identity.require_alias_unchanged() {
        let _ = maintenance.release().await;
        return Err(error.into());
    }
    let canonical = identity.canonical_path().to_path_buf();
    let options = SqliteConnectOptions::new()
        .filename(&canonical)
        .create_if_missing(false)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    let pool = match SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
    {
        Ok(pool) => pool,
        Err(error) => {
            let _ = maintenance.release().await;
            return Err(BackupError::Sqlite(error).into());
        }
    };
    if let Err(error) = identity.require_alias_unchanged() {
        pool.close().await;
        let _ = maintenance.release().await;
        return Err(error.into());
    }
    let mut pinned = match pool.acquire().await {
        Ok(connection) => connection,
        Err(error) => {
            pool.close().await;
            let _ = maintenance.release().await;
            return Err(BackupError::Sqlite(error).into());
        }
    };
    let pin_result = async {
        sqlx::query("BEGIN").execute(&mut *pinned).await?;
        sqlx::query("SELECT COUNT(*) FROM sqlite_schema")
            .execute(&mut *pinned)
            .await?;
        Ok::<(), sqlx::Error>(())
    }
    .await;
    if let Err(error) = pin_result {
        drop(pinned);
        pool.close().await;
        let _ = maintenance.release().await;
        return Err(BackupError::Sqlite(error).into());
    }

    if let Err(error) = maintenance.release().await {
        let _ = sqlx::query("ROLLBACK").execute(&mut *pinned).await;
        drop(pinned);
        pool.close().await;
        return Err(error.into());
    }
    let shared = match StoreMaintenanceLock::shared(&canonical).await {
        Ok(shared) => shared,
        Err(error) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *pinned).await;
            drop(pinned);
            pool.close().await;
            return Err(error.into());
        }
    };
    if let Err(error) = sqlx::query("ROLLBACK").execute(&mut *pinned).await {
        drop(pinned);
        pool.close().await;
        let _ = shared.release().await;
        return Err(BackupError::Sqlite(error).into());
    }
    drop(pinned);
    if let Err(error) = identity.require_alias_unchanged() {
        pool.close().await;
        let _ = shared.release().await;
        return Err(error.into());
    }

    Ok((
        receipt,
        CoordinatedStorePool {
            inner: Arc::new(CoordinatedStorePoolInner {
                pool,
                maintenance_lock: Mutex::new(Some(shared)),
            }),
        },
    ))
}

#[allow(clippy::result_large_err)]
async fn initialize_application_store_locked(
    store: &Path,
) -> Result<(StoreInitializationReceipt, OpenedStoreIdentity), StoreInitializationError> {
    let exists = match fs::symlink_metadata(store) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(BackupError::Io(error).into()),
    };

    if !exists {
        create_private_store_file(store)?;
        let store_identity = OpenedStoreIdentity::open_strict(store, "application store")?;
        let pool = open_store_pool_bound(&store_identity, false).await?;
        let migration = migrate(&pool)
            .await
            .map_err(BackupError::Schema)
            .map_err(StoreInitializationError::Backup)?;
        pool.close().await;
        store_identity.require_alias_unchanged()?;
        return Ok((
            StoreInitializationReceipt {
                migration,
                recovery_backup: None,
                maintenance_warning: None,
            },
            store_identity,
        ));
    }

    // Bind inspection, permission tightening and every later open to one
    // validated no-follow descriptor instead of reopening the public path.
    let store_identity = OpenedStoreIdentity::open_strict(store, "application store")?;
    let inspection_pool = open_read_only_pool_bound(&store_identity).await?;
    let inspection = inspect(&inspection_pool)
        .await
        .map_err(BackupError::Schema)
        .map_err(StoreInitializationError::Backup)?;
    inspection_pool.close().await;
    store_identity.require_alias_unchanged()?;

    if inspection.version == STORE_SCHEMA_VERSION {
        return Ok((
            StoreInitializationReceipt {
                migration: MigrationReport {
                    from_version: inspection.version,
                    to_version: inspection.version,
                    applied_versions: Vec::new(),
                },
                recovery_backup: None,
                maintenance_warning: None,
            },
            store_identity,
        ));
    }
    if inspection.version == 0 {
        // Tighten the validated descriptor before SQLite performs the first
        // schema write; the public path is never chmodded again.
        store_identity.make_private_and_durable()?;
        let pool = open_store_pool_bound(&store_identity, false).await?;
        let migration = migrate(&pool)
            .await
            .map_err(BackupError::Schema)
            .map_err(StoreInitializationError::Backup)?;
        pool.close().await;
        store_identity.require_alias_unchanged()?;
        return Ok((
            StoreInitializationReceipt {
                migration,
                recovery_backup: None,
                maintenance_warning: None,
            },
            store_identity,
        ));
    }

    let receipt = initialize_upgrade_locked(&store_identity, inspection.version).await?;
    Ok((receipt, store_identity))
}

#[allow(clippy::result_large_err)]
async fn initialize_upgrade_locked(
    store_identity: &OpenedStoreIdentity,
    source_version: u32,
) -> Result<StoreInitializationReceipt, StoreInitializationError> {
    let recovery_path = pre_upgrade_backup_path(store_identity.canonical_path(), source_version);
    let recovery_backup = create_verified_backup_locked(store_identity, &recovery_path).await?;
    if recovery_backup.outcome != BackupOutcome::VerifiedDurable {
        return Err(BackupError::Verification(
            "pre-upgrade recovery backup was published with a durability warning".to_owned(),
        )
        .into());
    }

    let pool = open_store_pool_bound(store_identity, false).await?;
    let migration = migrate(&pool).await;
    pool.close().await;
    if let Err(error) = store_identity.require_alias_unchanged() {
        return Err(error.into());
    }
    match migration {
        Ok(migration) => Ok(StoreInitializationReceipt {
            migration,
            recovery_backup: Some(recovery_backup),
            maintenance_warning: None,
        }),
        Err(migration) => {
            match restore_verified_backup_locked(
                &recovery_backup.path,
                &recovery_backup.sha256,
                store_identity.canonical_path(),
            )
            .await
            {
                Ok(restore) => Err(StoreInitializationError::MigrationRecovered {
                    migration,
                    recovery_backup,
                    restore,
                }),
                Err(restore) => Err(StoreInitializationError::MigrationRecoveryFailed {
                    migration,
                    recovery_backup,
                    restore,
                }),
            }
        }
    }
}

fn pre_upgrade_backup_path(store: &Path, version: u32) -> PathBuf {
    let parent = effective_parent(store);
    let mut name = store
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("store.sqlite3"))
        .to_os_string();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    name.push(format!(
        ".pre-upgrade-v{version}-{}-{nonce}.sqlite3",
        std::process::id()
    ));
    parent.join(name)
}

/// Creates a transactionally consistent SQLite snapshot privately, verifies it,
/// then publishes it without replacing a destination created concurrently.
pub async fn create_verified_backup(
    source: &Path,
    destination: &Path,
) -> Result<BackupReceipt, BackupError> {
    require_regular_file(source, "source store")?;
    let source_identity = OpenedStoreIdentity::open_strict(source, "source store")?;
    source_identity.require_alias_unchanged()?;
    // Bind the maintenance lease to the validated canonical identity, never to
    // a public alias that may have been swapped between validation and open.
    let maintenance_source = source_identity.canonical_path().to_path_buf();
    let source_access = StoreMaintenanceLock::shared(&maintenance_source).await?;
    let result = create_verified_backup_locked(&source_identity, destination).await;
    let release = source_access.release().await;
    match (result, release) {
        (Ok(mut receipt), Err(error)) => {
            append_backup_warning(
                &mut receipt,
                format!("source maintenance lease release failed: {error}"),
            );
            Ok(receipt)
        }
        (result, _) => result,
    }
}

async fn create_verified_backup_locked(
    source_identity: &OpenedStoreIdentity,
    destination: &Path,
) -> Result<BackupReceipt, BackupError> {
    require_new_destination(destination)?;
    reject_reserved_sidecar_destination_for_identity(
        destination,
        source_identity,
        "backup destination",
    )?;
    reject_sqlite_sidecars(destination, "backup destination")?;
    let workspace = PrivateWorkspace::create(destination, "backup")?;
    let snapshot = workspace.file("snapshot.sqlite3");
    let snapshot_text = snapshot
        .to_str()
        .ok_or_else(|| BackupError::UnsafePath("backup path must be valid UTF-8".to_owned()))?;

    // VACUUM INTO only writes the new snapshot. Keep the source connection
    // read-only so backup cannot alter its journal mode or any source bytes.
    let pool = open_read_only_pool_bound(source_identity).await?;
    let source_schema = match inspect(&pool).await {
        Ok(schema) => schema,
        Err(error) => {
            pool.close().await;
            return Err(BackupError::Schema(error));
        }
    };
    if source_schema.version == 0 {
        pool.close().await;
        return Err(BackupError::Verification(
            "source store is uninitialized".to_owned(),
        ));
    }
    if let Err(error) = source_identity.require_alias_unchanged() {
        pool.close().await;
        return Err(error);
    }
    let backup_result = sqlx::query("VACUUM INTO ?")
        .bind(snapshot_text)
        .execute(&pool)
        .await;
    pool.close().await;
    backup_result.map_err(BackupError::Sqlite)?;
    source_identity.require_alias_unchanged()?;

    make_private_and_durable(&snapshot)?;
    let private_receipt = verify_backup(&snapshot).await?;
    if private_receipt.schema_version != source_schema.version {
        return Err(BackupError::Verification(
            "backup schema version differs from its source".to_owned(),
        ));
    }

    // Recheck immediately before the no-replace publication. In particular,
    // never report success for a destination that already has SQLite sidecars.
    reject_sqlite_sidecars(destination, "backup destination")?;
    let mut warnings = Vec::new();
    if let Some(warning) = publish_no_replace(&snapshot, destination)? {
        warnings.push(warning);
    }

    // Publication is the commit point. Everything after this records an
    // explicit outcome rather than returning an error that implies rollback.
    if let Err(error) = workspace.cleanup() {
        warnings.push(format!("private backup workspace cleanup failed: {error}"));
    }
    if let Err(error) = sync_parent(destination) {
        warnings.push(format!("parent directory sync failed: {error}"));
    }
    match verify_backup(destination).await {
        Ok(actual) if same_artifact(&actual, &private_receipt) => {}
        Ok(_) => warnings.push(
            "published backup digest or schema differs from the verified snapshot".to_owned(),
        ),
        Err(error) => warnings.push(format!("published backup re-verification failed: {error}")),
    }

    let outcome = backup_outcome(warnings);
    Ok(BackupReceipt {
        path: destination.to_path_buf(),
        sha256: private_receipt.sha256,
        bytes: private_receipt.bytes,
        schema_version: private_receipt.schema_version,
        outcome,
    })
}

/// Validates a standalone immutable backup artifact without changing it or its
/// parent directory. Live-store coordination belongs to backup creation and
/// restore, never to offline artifact verification.
pub async fn verify_backup(path: &Path) -> Result<BackupReceipt, BackupError> {
    verify_backup_unlocked(path).await
}

async fn verify_backup_unlocked(path: &Path) -> Result<BackupReceipt, BackupError> {
    // Stage from one no-follow descriptor into a private directory. Schema
    // inspection and hashing are then both bound to that inaccessible snapshot;
    // the public path is rechecked before any verification result is returned.
    let mut opened = OpenedBackup::open(path)?;
    let workspace_hint = std::env::temp_dir().join(
        path.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("backup.sqlite3")),
    );
    let workspace = PrivateWorkspace::create(&workspace_hint, "verify")?;
    let snapshot = workspace.file("artifact.sqlite3");
    opened.copy_to(&snapshot)?;
    opened.require_path_unchanged(path)?;
    reject_sqlite_sidecars(path, "backup artifact")?;

    let mut private = OpenedBackup::open(&snapshot)?;
    let pool = open_read_only_pool(&snapshot).await?;
    let schema = inspect(&pool).await?;
    if schema.version != 0 {
        validate_durable_history(&pool, schema.version).await?;
    }
    pool.close().await;
    if schema.version == 0 {
        return Err(BackupError::Verification(
            "backup artifact is an uninitialized SQLite database".to_owned(),
        ));
    }
    let (sha256, bytes) = private.hash()?;
    if bytes == 0 {
        return Err(BackupError::Verification(
            "backup artifact is empty".to_owned(),
        ));
    }
    opened.require_path_unchanged(path)?;
    reject_sqlite_sidecars(path, "backup artifact")?;
    workspace.cleanup()?;
    Ok(BackupReceipt {
        path: path.to_path_buf(),
        sha256,
        bytes,
        schema_version: schema.version,
        outcome: BackupOutcome::VerifiedDurable,
    })
}

/// Restores an artifact only when its digest matches a trusted digest retained
/// from `create_verified_backup`. Existing stores are switched only while an
/// exclusive SQLite maintenance lock is held, after a durable recovery copy is
/// retained. No fallible post-switch step is reported as a pre-switch failure.
pub async fn restore_verified_backup(
    backup: &Path,
    expected_sha256: &str,
    destination: &Path,
) -> Result<RestoreReceipt, BackupError> {
    validate_expected_digest(expected_sha256)?;
    reject_same_restore_path(backup, destination)?;
    require_restore_destination(destination)?;
    reject_reserved_sidecar_destination(destination, backup, "restore destination")?;
    let maintenance = StoreMaintenanceLock::exclusive(destination).await?;
    let result = restore_verified_backup_locked(backup, expected_sha256, destination).await;
    let release = maintenance.release().await;
    match (result, release) {
        (Ok(mut receipt), Err(error)) => {
            append_restore_warning(
                &mut receipt,
                format!("exclusive maintenance lease release failed: {error}"),
            );
            Ok(receipt)
        }
        (result, _) => result,
    }
}

async fn restore_verified_backup_locked(
    backup: &Path,
    expected_sha256: &str,
    destination: &Path,
) -> Result<RestoreReceipt, BackupError> {
    require_restore_destination(destination)?;
    reject_reserved_sidecar_destination(destination, backup, "restore destination")?;
    reject_sqlite_sidecars(destination, "restore destination")?;

    // Bind every subsequent check and byte copy to one no-follow descriptor.
    // The public path may be replaced concurrently, but it is never reopened as
    // the restore source after this point.
    let mut opened = OpenedBackup::open(backup)?;
    let workspace = PrivateWorkspace::create(destination, "restore")?;
    let replacement = workspace.file("replacement.sqlite3");
    opened.copy_to(&replacement)?;
    make_private_and_durable(&replacement)?;
    reject_sqlite_sidecars(backup, "backup artifact")?;
    opened.require_path_unchanged(backup)?;

    let replacement_anchor = OpenedBackup::open(&replacement)?;
    let verified = verify_backup(&replacement).await?;
    if verified.sha256 != expected_sha256 {
        return Err(BackupError::Verification(
            "backup digest does not match the trusted creation receipt".to_owned(),
        ));
    }
    let mut opened_destination = match fs::symlink_metadata(destination) {
        Ok(_) => Some(OpenedBackup::open_recovery_source(destination)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(BackupError::Io(error)),
    };
    let destination_status = if let Some(opened_destination) = opened_destination.as_mut() {
        inspect_destination_version(opened_destination, destination).await?
    } else {
        DestinationVersion::default()
    };
    if let Some(current_version) = destination_status.detected {
        if verified.schema_version < current_version {
            return Err(BackupError::Verification(format!(
                "older schema version {} cannot replace existing schema version {}",
                verified.schema_version, current_version
            )));
        }
        if destination_status.inspectable && current_version > 0 {
            if let Some(opened) = opened_destination.as_ref() {
                let destination_history =
                    read_destination_history_position(opened, destination, current_version).await?;
                replacement_anchor.require_path_unchanged(&replacement)?;
                let backup_history = read_history_position_from_descriptor(
                    &replacement_anchor,
                    verified.schema_version,
                )
                .await?;
                replacement_anchor.require_path_unchanged(&replacement)?;
                if backup_history.is_strictly_older_than(&destination_history) {
                    return Err(BackupError::Verification(format!(
                        "backup history is older than the existing destination history: \
                         backup revisions={} watermark={} resource_revisions={} event_watermark={} \
                         receipt_watermark={} rooms={} floor={}, \
                         destination revisions={} watermark={} resource_revisions={} event_watermark={} \
                         receipt_watermark={} rooms={} floor={}",
                        backup_history.room_revision_total,
                        backup_history.event_watermark_total,
                        backup_history.resource_revision_total,
                        backup_history.max_event_sequence,
                        backup_history.receipt_watermark_total,
                        backup_history.room_count,
                        backup_history.retention_floor_total,
                        destination_history.room_revision_total,
                        destination_history.event_watermark_total,
                        destination_history.resource_revision_total,
                        destination_history.max_event_sequence,
                        destination_history.receipt_watermark_total,
                        destination_history.room_count,
                        destination_history.retention_floor_total
                    )));
                }
            }
        }
    }

    let (recovery, publication_warnings) = if let Some(opened_destination) = opened_destination {
        let (recovery, warnings) = replace_existing_with_recovery(
            destination,
            &replacement,
            &workspace,
            &verified,
            !destination_status.inspectable,
            opened_destination,
        )
        .await?;
        (Some(recovery), warnings)
    } else {
        let warning = publish_no_replace(&replacement, destination)?;
        (None, warning.into_iter().collect::<Vec<_>>())
    };

    let restored = BackupReceipt {
        path: destination.to_path_buf(),
        sha256: verified.sha256,
        bytes: verified.bytes,
        schema_version: verified.schema_version,
        outcome: BackupOutcome::VerifiedDurable,
    };
    let mut warnings = publication_warnings;
    if let Err(error) = workspace.cleanup() {
        warnings.push(format!("private restore workspace cleanup failed: {error}"));
    }
    let outcome = post_commit_outcome(destination, &restored, warnings).await;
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
    destination_was_uninspectable: bool,
    mut opened_destination: OpenedBackup,
) -> Result<(BackupReceipt, Vec<String>), BackupError> {
    if destination_was_uninspectable {
        reject_sqlite_sidecars(destination, "restore destination")?;
        return replace_damaged_with_recovery(
            destination,
            replacement,
            workspace,
            expected_replacement,
            opened_destination,
        )
        .await;
    }

    switch_inspectable_destination(
        destination,
        replacement,
        workspace,
        expected_replacement,
        &mut opened_destination,
    )
    .await
}

async fn switch_inspectable_destination(
    destination: &Path,
    replacement: &Path,
    workspace: &PrivateWorkspace,
    expected_replacement: &BackupReceipt,
    opened_destination: &mut OpenedBackup,
) -> Result<(BackupReceipt, Vec<String>), BackupError> {
    let original_journal = read_journal_mode(opened_destination, destination).await?;
    let pool = open_maintenance_pool(destination).await?;
    if let Err(error) = opened_destination.require_path_unchanged(destination) {
        pool.close().await;
        return Err(error);
    }
    let maintenance_journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await?;
    if !maintenance_journal.eq_ignore_ascii_case(&original_journal) {
        pool.close().await;
        return Err(BackupError::Verification(format!(
            "maintenance connection changed journal mode from {original_journal} to {maintenance_journal}"
        )));
    }
    let changed_from_wal = original_journal.eq_ignore_ascii_case("wal");
    if changed_from_wal {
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
            let error = BackupError::Verification(
                "could not enter rollback-journal maintenance mode".to_owned(),
            );
            return Err(restore_wal_after_failure(&pool, changed_from_wal, error).await);
        }
    }
    if let Err(error) = reject_sqlite_sidecars(destination, "restore destination") {
        return Err(restore_wal_after_failure(&pool, changed_from_wal, error).await);
    }
    let transaction = match pool.begin_with("BEGIN EXCLUSIVE").await {
        Ok(transaction) => transaction,
        Err(error) => {
            let error = BackupError::Sqlite(error);
            return Err(restore_wal_after_failure(&pool, changed_from_wal, error).await);
        }
    };
    if let Err(error) = opened_destination.require_path_unchanged(destination) {
        let _ = transaction.rollback().await;
        return Err(restore_wal_after_failure(&pool, changed_from_wal, error).await);
    }

    // The SQLite write lock is acquired before the recovery bytes are captured
    // and remains live through the namespace switch. A raw writer can therefore
    // neither commit into the omitted window nor survive behind a stale inode.
    let recovery = match prepare_recovery(
        destination,
        replacement,
        workspace,
        expected_replacement,
        opened_destination,
    )
    .await
    {
        Ok(recovery) => recovery,
        Err(error) => {
            let _ = transaction.rollback().await;
            return Err(restore_wal_after_failure(&pool, changed_from_wal, error).await);
        }
    };

    let mut warnings = Vec::new();
    match atomic_replace_bound(destination, replacement, opened_destination) {
        Ok(atomic_warnings) => {
            warnings.extend(atomic_warnings);
            // The switch is committed when the no-replace publication succeeds.
            // Post-publication failures are reported as warnings while the
            // durable recovery artifact remains retained.
            if let Err(error) = transaction.rollback().await {
                warnings.push(format!(
                    "maintenance transaction rollback after restore switch failed: {error}"
                ));
            }
            pool.close().await;
            Ok((recovery, warnings))
        }
        Err(failure) => {
            let original_restored = failure.original_restored;
            let cleanup = if original_restored {
                remove_owned_recovery(&recovery.path)
            } else {
                Ok(())
            };
            let _ = transaction.rollback().await;
            let error = failure.with_recovery_context(&recovery.path);
            let error = if original_restored {
                restore_wal_after_restoring_original(&pool, changed_from_wal, error).await
            } else {
                pool.close().await;
                error
            };
            match cleanup {
                Ok(()) => Err(error),
                Err(cleanup) => Err(BackupError::Verification(format!(
                    "{error}; published recovery cleanup failed: {cleanup}"
                ))),
            }
        }
    }
}

async fn replace_damaged_with_recovery(
    destination: &Path,
    replacement: &Path,
    workspace: &PrivateWorkspace,
    expected_replacement: &BackupReceipt,
    mut opened_destination: OpenedBackup,
) -> Result<(BackupReceipt, Vec<String>), BackupError> {
    let recovery = prepare_recovery(
        destination,
        replacement,
        workspace,
        expected_replacement,
        &mut opened_destination,
    )
    .await?;
    if let Err(error) = reject_sqlite_sidecars(destination, "restore destination")
        .and_then(|()| opened_destination.require_path_unchanged(destination))
    {
        return match remove_owned_recovery(&recovery.path) {
            Ok(()) => Err(error),
            Err(cleanup) => Err(BackupError::Verification(format!(
                "{error}; published recovery cleanup failed: {cleanup}"
            ))),
        };
    }
    match atomic_replace_bound(destination, replacement, &mut opened_destination) {
        Ok(warnings) => Ok((recovery, warnings)),
        Err(failure) => {
            let cleanup = if failure.original_restored {
                remove_owned_recovery(&recovery.path)
            } else {
                Ok(())
            };
            let error = failure.with_recovery_context(&recovery.path);
            match cleanup {
                Ok(()) => Err(error),
                Err(cleanup) => Err(BackupError::Verification(format!(
                    "{error}; published recovery cleanup failed: {cleanup}"
                ))),
            }
        }
    }
}

async fn prepare_recovery(
    destination: &Path,
    replacement: &Path,
    workspace: &PrivateWorkspace,
    expected_replacement: &BackupReceipt,
    opened_destination: &mut OpenedBackup,
) -> Result<BackupReceipt, BackupError> {
    reject_sqlite_sidecars(destination, "restore destination")?;
    opened_destination.require_path_unchanged(destination)?;
    let replacement_now = verify_backup(replacement).await?;
    if !same_artifact(&replacement_now, expected_replacement) {
        return Err(BackupError::Verification(
            "verified replacement changed before the atomic switch".to_owned(),
        ));
    }

    let recovery_temp = workspace.file("recovery.sqlite3");
    opened_destination.copy_to(&recovery_temp)?;
    opened_destination.require_path_unchanged(destination)?;
    make_private_and_durable(&recovery_temp)?;
    let (sha256, bytes) = hash_file(&recovery_temp)?;
    let schema_version = detect_recovery_version(&recovery_temp).await;
    let recovery = BackupReceipt {
        path: recovery_temp.clone(),
        sha256,
        bytes,
        schema_version,
        outcome: BackupOutcome::UnverifiedRecovery,
    };
    publish_unique_recovery(&recovery_temp, destination, recovery)
}

fn atomic_replace_bound(
    destination: &Path,
    replacement: &Path,
    opened_destination: &mut OpenedBackup,
) -> Result<Vec<String>, AtomicReplaceFailure> {
    atomic_replace_bound_with(
        destination,
        replacement,
        opened_destination,
        || {},
        |source, published| fs::hard_link(source, published),
        |path| fs::remove_file(path),
        || Ok(()),
    )
}

#[derive(Debug)]
struct AtomicReplaceFailure {
    error: BackupError,
    original_restored: bool,
}

impl AtomicReplaceFailure {
    fn precommit(error: BackupError) -> Self {
        Self {
            error,
            original_restored: true,
        }
    }

    fn with_recovery_context(self, recovery: &Path) -> BackupError {
        if self.original_restored {
            append_error_context(
                self.error,
                "the original destination was restored under its public name".to_owned(),
            )
        } else {
            BackupError::Verification(format!(
                "{}; the original destination was not restored under its public name and durable recovery was retained at {}",
                self.error,
                recovery.display()
            ))
        }
    }
}

fn atomic_replace_bound_with<B, P, R, V>(
    destination: &Path,
    replacement: &Path,
    opened_destination: &mut OpenedBackup,
    before_rename: B,
    publish: P,
    remove: R,
    post_commit_verify: V,
) -> Result<Vec<String>, AtomicReplaceFailure>
where
    B: FnOnce(),
    P: FnOnce(&Path, &Path) -> io::Result<()>,
    R: FnOnce(&Path) -> io::Result<()>,
    V: FnOnce() -> Result<(), BackupError>,
{
    let replacement_anchor =
        OpenedBackup::open(replacement).map_err(AtomicReplaceFailure::precommit)?;
    opened_destination
        .require_path_unchanged(destination)
        .map_err(AtomicReplaceFailure::precommit)?;
    replacement_anchor
        .require_path_unchanged(replacement)
        .map_err(AtomicReplaceFailure::precommit)?;

    // First move the public name out of the way without overwriting anything.
    // The moved inode is then checked against the anchored descriptor. If an
    // attacker swapped the path in the final pre-rename gap, that file is put
    // back with a no-replace hard link and the restore fails closed.
    let displaced = replacement.with_file_name("displaced-destination.sqlite3");
    match fs::symlink_metadata(&displaced) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Ok(_) => {
            return Err(AtomicReplaceFailure::precommit(BackupError::UnsafePath(
                "private restore displacement path already exists".to_owned(),
            )));
        }
        Err(error) => {
            return Err(AtomicReplaceFailure::precommit(BackupError::Io(error)));
        }
    }
    before_rename();
    fs::rename(destination, &displaced)
        .map_err(|error| AtomicReplaceFailure::precommit(BackupError::Io(error)))?;
    let displaced_validation = opened_destination
        .require_path_unchanged(&displaced)
        .and_then(|()| opened_destination.hash().map(|_| ()))
        .and_then(|()| opened_destination.require_path_unchanged(&displaced));
    if let Err(error) = displaced_validation {
        // Attempt to put the displaced file back without overwriting any newer
        // replacement, but never classify it as restoring the original inode:
        // validation failed, so callers must retain the durable recovery copy
        // and skip WAL revert on the detached original pool.
        let mut failure = failure_after_displacement(error, &displaced, destination);
        failure.original_restored = false;
        return Err(failure);
    }

    // Publish only if the destination name is still absent. A concurrent
    // replacement wins and is never overwritten. Removing the private source
    // after linking leaves the public path with one link again, allowing both
    // descriptor anchors to be validated after the commit point.
    if let Err(error) = publish(replacement, destination) {
        let mapped = if error.kind() == io::ErrorKind::AlreadyExists {
            BackupError::UnsafePath("restore destination was created concurrently".to_owned())
        } else {
            BackupError::Io(error)
        };
        return Err(failure_after_displacement(mapped, &displaced, destination));
    }

    // Publication is the commit point. Cleanup and descriptor-validation
    // failures after this point are warnings: the destination has switched and
    // its durable recovery artifact must remain retained.
    let mut warnings = Vec::new();
    if let Err(error) = remove(replacement) {
        warnings.push(format!(
            "published replacement temporary source cleanup failed: {error}"
        ));
    } else {
        if let Err(error) = replacement_anchor.require_path_unchanged(destination) {
            warnings.push(format!(
                "published destination descriptor validation failed: {error}"
            ));
        }
        if let Err(error) = opened_destination.require_path_unchanged(&displaced) {
            warnings.push(format!(
                "displaced destination descriptor validation failed: {error}"
            ));
        }
    }
    if let Err(error) = post_commit_verify() {
        warnings.push(error.to_string());
    }
    Ok(warnings)
}

fn failure_after_displacement(
    error: BackupError,
    displaced: &Path,
    destination: &Path,
) -> AtomicReplaceFailure {
    failure_after_displacement_with(error, displaced, destination, restore_displaced_no_replace)
}

fn failure_after_displacement_with<T>(
    error: BackupError,
    displaced: &Path,
    destination: &Path,
    restore: T,
) -> AtomicReplaceFailure
where
    T: FnOnce(&Path, &Path) -> Result<DisplacedRestoreOutcome, BackupError>,
{
    match restore(displaced, destination) {
        Ok(outcome) if outcome.original_restored => AtomicReplaceFailure {
            error: attach_post_restore_warnings(error, &outcome.warnings),
            original_restored: true,
        },
        Ok(_) => AtomicReplaceFailure {
            error,
            original_restored: false,
        },
        Err(restore_error) => AtomicReplaceFailure {
            error: BackupError::Verification(format!(
                "{error}; restoring the displaced destination failed: {restore_error}"
            )),
            original_restored: false,
        },
    }
}

fn attach_post_restore_warnings(error: BackupError, warnings: &[String]) -> BackupError {
    let Some(context) =
        (!warnings.is_empty()).then(|| format!("post-restore warning: {}", warnings.join("; ")))
    else {
        return error;
    };
    append_error_context(error, context)
}

#[derive(Debug, PartialEq, Eq)]
struct DisplacedRestoreOutcome {
    original_restored: bool,
    warnings: Vec<String>,
}

fn restore_displaced_no_replace(
    displaced: &Path,
    destination: &Path,
) -> Result<DisplacedRestoreOutcome, BackupError> {
    restore_displaced_no_replace_with(
        displaced,
        destination,
        |path| fs::remove_file(path),
        sync_parent,
    )
}

fn restore_displaced_no_replace_with<R, S>(
    displaced: &Path,
    destination: &Path,
    remove_displaced: R,
    sync_destination_parent: S,
) -> Result<DisplacedRestoreOutcome, BackupError>
where
    R: FnOnce(&Path) -> io::Result<()>,
    S: FnOnce(&Path) -> Result<(), BackupError>,
{
    match fs::hard_link(displaced, destination) {
        Ok(()) => {
            // The public name already denotes the original inode at this point.
            // Record restoration immediately so cleanup or durability failures
            // after the link cannot misclassify it as an unrestored original.
            let original_restored = true;
            let mut warnings = Vec::new();
            if let Err(error) = remove_displaced(displaced) {
                warnings.push(format!(
                    "displaced destination cleanup failed after restoring the original: {error}"
                ));
            }
            if let Err(error) = sync_destination_parent(destination) {
                warnings.push(format!(
                    "restored original destination parent sync failed: {error}"
                ));
            }
            Ok(DisplacedRestoreOutcome {
                original_restored,
                warnings,
            })
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(DisplacedRestoreOutcome {
            original_restored: false,
            warnings: Vec::new(),
        }),
        Err(error) => Err(BackupError::Io(error)),
    }
}

fn remove_owned_recovery(path: &Path) -> Result<(), BackupError> {
    remove_owned_recovery_with(path, |owned| fs::remove_file(owned), sync_parent)
}

fn remove_owned_recovery_with<R, S>(path: &Path, remove: R, sync: S) -> Result<(), BackupError>
where
    R: FnOnce(&Path) -> io::Result<()>,
    S: FnOnce(&Path) -> Result<(), BackupError>,
{
    remove(path)?;
    sync(path)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DestinationVersion {
    detected: Option<u32>,
    inspectable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HistoryPosition {
    room_revision_total: i64,
    event_watermark_total: i64,
    resource_revision_total: i64,
    /// Retained-event maximum, reported for diagnostics only. Retention pruning
    /// makes this value non-monotonic, so it is never used for ordering.
    max_event_sequence: i64,
    /// Clamped receipt watermark, reported for diagnostics only. Receipts may
    /// be pruned and never exceed the authoritative room head watermark.
    receipt_watermark_total: i64,
    room_count: i64,
    /// Effective retention floor total: persisted floors for v2, and inferred
    /// from the retained suffix (or the head watermark when fully pruned) for v1.
    retention_floor_total: i64,
}

impl HistoryPosition {
    fn monotonic_metrics(&self) -> [i64; 4] {
        [
            self.room_revision_total,
            self.event_watermark_total,
            self.resource_revision_total,
            self.room_count,
        ]
    }

    /// True when every comparable committed-history dimension is at or behind
    /// `newer` and at least one dimension is strictly behind it. Retained
    /// event/receipt watermarks are deliberately excluded: retention pruning
    /// lowers or removes retained history while the store's revisions, head
    /// event watermarks, and effective retention floor advance.
    fn is_strictly_older_than(&self, newer: &Self) -> bool {
        let older = self.monotonic_metrics();
        let newer_metrics = newer.monotonic_metrics();
        let mut strictly_behind = false;
        for (older_value, newer_value) in older.iter().zip(newer_metrics.iter()) {
            if older_value > newer_value {
                return false;
            }
            if older_value < newer_value {
                strictly_behind = true;
            }
        }
        if self.retention_floor_total > newer.retention_floor_total {
            return false;
        }
        if self.retention_floor_total < newer.retention_floor_total {
            strictly_behind = true;
        }
        strictly_behind
    }
}

async fn history_position_from_pool(
    pool: &SqlitePool,
    schema_version: u32,
) -> Result<HistoryPosition, BackupError> {
    let (floor_expr, floors_join, floor_violation_sql) = if schema_version >= 2 {
        (
            "floors.first_retained_sequence",
            "LEFT JOIN durable_event_retention_floors AS floors ON floors.room_id = heads.room_id",
            "COALESCE((SELECT COUNT(*) FROM room_mutation_heads AS heads \
             LEFT JOIN durable_event_retention_floors AS floors \
               ON floors.room_id = heads.room_id \
             LEFT JOIN ( \
                 SELECT room_id, MIN(room_sequence) AS min_sequence \
                 FROM durable_events GROUP BY room_id \
             ) AS events ON events.room_id = heads.room_id \
             WHERE floors.room_id IS NULL \
                OR floors.first_retained_sequence > heads.last_event_sequence + 1 \
                OR floors.first_retained_sequence \
                   <> COALESCE(events.min_sequence, heads.last_event_sequence + 1)), 0)",
        )
    } else {
        (
            "COALESCE(events.min_sequence, heads.last_event_sequence + 1)",
            "",
            "0",
        )
    };
    let query = format!(
        "SELECT
             COALESCE((SELECT SUM(revision) FROM room_mutation_heads), 0),
             COALESCE((SELECT SUM(last_event_sequence) FROM room_mutation_heads), 0),
             COALESCE((SELECT SUM(revision) FROM resource_states), 0),
             (SELECT COUNT(*) FROM rooms),
             COALESCE((SELECT SUM({floor_expr})
                 FROM room_mutation_heads AS heads
                 LEFT JOIN (
                     SELECT room_id, MIN(room_sequence) AS min_sequence
                     FROM durable_events
                     GROUP BY room_id
                 ) AS events ON events.room_id = heads.room_id
                 {floors_join}), 0),
             COALESCE((SELECT MAX(room_sequence) FROM durable_events), 0),
             COALESCE((SELECT SUM(room_watermark) FROM (
                 SELECT heads.room_id,
                        MIN(
                            COALESCE(receipts.receipt_watermark, 0),
                            heads.last_event_sequence
                        ) AS room_watermark
                 FROM room_mutation_heads AS heads
                 LEFT JOIN (
                     SELECT room_id, MAX(last_event_sequence) AS receipt_watermark
                     FROM idempotency_records
                     GROUP BY room_id
                 ) AS receipts ON receipts.room_id = heads.room_id
             )), 0),
             COALESCE((SELECT COUNT(*)
                 FROM durable_events AS events
                 LEFT JOIN room_mutation_heads AS heads
                   ON heads.room_id = events.room_id
                 WHERE heads.room_id IS NULL
                    OR events.room_sequence > heads.last_event_sequence), 0),
             COALESCE((SELECT COUNT(*)
                 FROM idempotency_records AS receipts
                 LEFT JOIN room_mutation_heads AS heads
                   ON heads.room_id = receipts.room_id
                 WHERE heads.room_id IS NULL
                    OR receipts.last_event_sequence > heads.last_event_sequence), 0),
             {floor_violation_sql}"
    );
    let metrics: (i64, i64, i64, i64, i64, i64, i64, i64, i64, i64) =
        sqlx::query_as(&query).fetch_one(pool).await?;
    let (
        room_revision_total,
        event_watermark_total,
        resource_revision_total,
        room_count,
        retention_floor_total,
        max_event_sequence,
        receipt_watermark_total,
        event_head_violations,
        receipt_head_violations,
        floor_violations,
    ) = metrics;
    if event_head_violations != 0 || receipt_head_violations != 0 || floor_violations != 0 {
        return Err(BackupError::Verification(format!(
            "store history position is non-monotonic and cannot be compared: \
             events_exceed_head={event_head_violations}, \
             receipts_exceed_head={receipt_head_violations}, \
             retention_floor_violations={floor_violations}"
        )));
    }
    Ok(HistoryPosition {
        room_revision_total,
        event_watermark_total,
        resource_revision_total,
        max_event_sequence,
        receipt_watermark_total,
        room_count,
        retention_floor_total,
    })
}

async fn read_history_position_from_descriptor(
    opened: &OpenedBackup,
    schema_version: u32,
) -> Result<HistoryPosition, BackupError> {
    let pool = open_descriptor_read_only_pool(opened).await?;
    let position = history_position_from_pool(&pool, schema_version).await;
    pool.close().await;
    position
}

async fn read_destination_history_position(
    opened: &OpenedBackup,
    path: &Path,
    schema_version: u32,
) -> Result<HistoryPosition, BackupError> {
    opened.require_path_unchanged(path)?;
    let position = read_history_position_from_descriptor(opened, schema_version).await?;
    opened.require_path_unchanged(path)?;
    Ok(position)
}

async fn inspect_destination_version(
    opened: &mut OpenedBackup,
    path: &Path,
) -> Result<DestinationVersion, BackupError> {
    opened.require_path_unchanged(path)?;
    let header = opened.read_header()?;
    match header {
        Some(header) if &header == b"SQLite format 3\0" => {}
        _ => return Ok(DestinationVersion::default()),
    }

    // A valid SQLite header makes open/query failures operational failures, not
    // evidence of corruption, except for SQLite CORRUPT/NOTADB results from a
    // page-one defect. BUSY/LOCKED must never route a healthy destination through
    // the damaged-file replacement path.
    opened.require_path_unchanged(path)?;
    let pool = match open_descriptor_read_only_pool(opened).await {
        Ok(pool) => pool,
        Err(BackupError::Sqlite(error)) if is_sqlite_corruption(&error) => {
            return Ok(DestinationVersion {
                detected: None,
                inspectable: false,
            });
        }
        Err(error) => return Err(error),
    };
    let declared_result = sqlx::query_scalar::<_, i64>("PRAGMA user_version")
        .fetch_one(&pool)
        .await;
    let inspection_result = inspect(&pool).await;
    pool.close().await;
    opened.require_path_unchanged(path)?;

    let declared = match declared_result {
        Ok(declared) => declared.try_into().ok(),
        Err(error) if is_sqlite_corruption(&error) => {
            return Ok(DestinationVersion {
                detected: None,
                inspectable: false,
            });
        }
        Err(error) => return Err(BackupError::Sqlite(error)),
    };
    match inspection_result {
        Ok(inspection) => Ok(DestinationVersion {
            detected: Some(inspection.version),
            inspectable: true,
        }),
        Err(MigrationError::Storage(error)) if is_sqlite_corruption(&error) => {
            Ok(DestinationVersion {
                detected: declared,
                inspectable: false,
            })
        }
        Err(MigrationError::Storage(error)) => Err(BackupError::Sqlite(error)),
        Err(_) => Ok(DestinationVersion {
            detected: declared,
            inspectable: false,
        }),
    }
}

async fn detect_recovery_version(path: &Path) -> u32 {
    let Ok(pool) = open_read_only_pool(path).await else {
        return 0;
    };
    let version = inspect(&pool)
        .await
        .map(|inspection| inspection.version)
        .unwrap_or(0);
    pool.close().await;
    version
}

async fn post_commit_outcome(
    destination: &Path,
    expected: &BackupReceipt,
    mut warnings: Vec<String>,
) -> RestoreOutcome {
    if let Err(error) = sync_parent(destination) {
        warnings.push(format!("parent directory sync failed: {error}"));
    }
    match verify_backup_unlocked(destination).await {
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

async fn validate_durable_history(
    pool: &SqlitePool,
    schema_version: u32,
) -> Result<(), BackupError> {
    let has_retention_floors = schema_version >= 2;
    let floors_join = if has_retention_floors {
        "LEFT JOIN durable_event_retention_floors AS floors ON floors.room_id = heads.room_id"
    } else {
        ""
    };
    let retention_floor_expr = if has_retention_floors {
        "floors.first_retained_sequence"
    } else {
        "NULL"
    };
    let fully_pruned_floor_filter = if has_retention_floors {
        "AND retention_floor = last_event_sequence + 1
         AND last_event_sequence >= head_revision"
    } else {
        "AND last_event_sequence >= head_revision"
    };
    let floor_cte = if has_retention_floors {
        ", floor_violations AS (
             SELECT room_id
             FROM room_floor_state
             WHERE retention_floor IS NULL
                OR retention_floor > last_event_sequence + 1
                OR retention_floor
                   <> COALESCE(min_sequence, last_event_sequence + 1)
         )"
    } else {
        ""
    };
    let floor_sum = if has_retention_floors {
        " + (SELECT COUNT(*) FROM floor_violations)"
    } else {
        ""
    };
    let query = format!(
        "WITH event_stats AS (
             SELECT room_id,
                    COUNT(*) AS event_count,
                    MIN(room_sequence) AS min_sequence,
                    MAX(room_sequence) AS max_sequence
             FROM durable_events
             GROUP BY room_id
         ),
         resource_event_stats AS (
             SELECT room_id,
                    entity_id,
                    MAX(entity_revision) AS max_entity_revision
             FROM durable_events
             GROUP BY room_id, entity_id
         ),
         resource_receipt_stats AS (
             SELECT room_id,
                    resource_id,
                    MAX(entity_revision) AS max_entity_revision
             FROM idempotency_records
             GROUP BY room_id, resource_id
         ),
         room_receipt_stats AS (
             SELECT room_id,
                    MAX(room_revision) AS max_room_revision,
                    MAX(last_event_sequence) AS max_last_event_sequence
             FROM idempotency_records
             GROUP BY room_id
         ),
         unreceipted_update_groups AS (
             SELECT DISTINCT events.room_id,
                    events.entity_id,
                    events.entity_revision
             FROM durable_events AS events
             JOIN room_receipt_stats AS receipts
               ON receipts.room_id = events.room_id
             WHERE events.room_sequence > receipts.max_last_event_sequence
         ),
         room_update_stats AS (
             SELECT room_id,
                    COUNT(*) AS update_group_count
             FROM unreceipted_update_groups
             GROUP BY room_id
         ),
         retained_unreceipted_groups AS (
             SELECT DISTINCT events.room_id,
                    events.entity_id,
                    events.entity_revision
             FROM durable_events AS events
             LEFT JOIN room_receipt_stats AS receipts
               ON receipts.room_id = events.room_id
             WHERE receipts.room_id IS NULL
         ),
         room_retained_unreceipted_stats AS (
             SELECT room_id,
                    COUNT(*) AS update_group_count
             FROM retained_unreceipted_groups
             GROUP BY room_id
         ),
         room_floor_state AS (
             SELECT heads.room_id,
                    heads.revision AS head_revision,
                    heads.last_event_sequence,
                    event_stats.event_count,
                    event_stats.min_sequence,
                    {retention_floor_expr} AS retention_floor,
                    room_receipt_stats.room_id AS receipt_room_id
             FROM room_mutation_heads AS heads
             LEFT JOIN event_stats ON event_stats.room_id = heads.room_id
             LEFT JOIN room_receipt_stats
               ON room_receipt_stats.room_id = heads.room_id
             {floors_join}
         ),
         fully_pruned_rooms AS (
             SELECT room_id
             FROM room_floor_state
             WHERE event_count IS NULL
                AND receipt_room_id IS NULL
                AND last_event_sequence > 0
                {fully_pruned_floor_filter}
         ){floor_cte},
         head_violations AS (
             SELECT heads.room_id
             FROM room_mutation_heads AS heads
             LEFT JOIN event_stats ON event_stats.room_id = heads.room_id
             LEFT JOIN room_receipt_stats AS room_receipts
               ON room_receipts.room_id = heads.room_id
             LEFT JOIN room_update_stats AS update_stats
               ON update_stats.room_id = heads.room_id
             LEFT JOIN room_retained_unreceipted_stats AS retained_updates
               ON retained_updates.room_id = heads.room_id
             LEFT JOIN fully_pruned_rooms AS fully_pruned
               ON fully_pruned.room_id = heads.room_id
             WHERE (fully_pruned.room_id IS NULL
                    AND ((heads.last_event_sequence = 0
                            AND COALESCE(event_stats.event_count, 0) <> 0)
                       OR (heads.last_event_sequence > 0
                            AND (event_stats.event_count IS NULL
                                 OR event_stats.max_sequence <> heads.last_event_sequence))
                       OR (heads.revision > 0
                            AND COALESCE(event_stats.event_count, 0) = 0)
                       OR (heads.revision > 0
                            AND room_receipts.max_room_revision IS NOT NULL
                            AND heads.revision
                                <> room_receipts.max_room_revision
                                   + COALESCE(update_stats.update_group_count, 0))
                       OR (heads.revision > 0
                            AND room_receipts.max_room_revision IS NULL
                            AND (COALESCE(event_stats.min_sequence, 1) <= 1
                                 OR COALESCE(retained_updates.update_group_count, 0) = 0
                                 OR heads.revision <= retained_updates.update_group_count
                                 OR heads.revision
                                    > (event_stats.min_sequence - 1)
                                      + retained_updates.update_group_count))
                       OR (heads.revision = 0
                            AND (room_receipts.max_room_revision IS NOT NULL
                                 OR COALESCE(update_stats.update_group_count, 0) <> 0))))
                OR (event_stats.event_count IS NOT NULL
                       AND event_stats.event_count
                           <> event_stats.max_sequence - event_stats.min_sequence + 1)
         ),
         event_violations AS (
             SELECT events.event_id
             FROM durable_events AS events
             LEFT JOIN room_mutation_heads AS heads ON heads.room_id = events.room_id
             LEFT JOIN resource_states AS states
               ON states.resource_id = events.entity_id
              AND states.room_id = events.room_id
             WHERE heads.room_id IS NULL
                OR states.resource_id IS NULL
                OR events.room_sequence > heads.last_event_sequence
                OR events.entity_revision > heads.revision
                OR events.entity_revision > states.revision
                OR EXISTS (
                    SELECT 1
                    FROM durable_events AS earlier
                    WHERE earlier.room_id = events.room_id
                      AND earlier.entity_id = events.entity_id
                      AND earlier.room_sequence < events.room_sequence
                      AND earlier.entity_revision > events.entity_revision
                )
         ),
         state_violations AS (
             SELECT states.resource_id
             FROM resource_states AS states
             LEFT JOIN room_mutation_heads AS heads ON heads.room_id = states.room_id
             LEFT JOIN event_stats AS room_events ON room_events.room_id = states.room_id
             LEFT JOIN resource_event_stats AS events
               ON events.room_id = states.room_id
              AND events.entity_id = states.resource_id
             LEFT JOIN resource_receipt_stats AS receipts
               ON receipts.room_id = states.room_id
              AND receipts.resource_id = states.resource_id
             LEFT JOIN fully_pruned_rooms AS fully_pruned
               ON fully_pruned.room_id = states.room_id
             WHERE heads.room_id IS NULL
                OR states.revision > heads.revision
                OR (fully_pruned.room_id IS NULL
                    AND states.revision > 0
                    AND (receipts.max_entity_revision > states.revision
                         OR (COALESCE(room_events.min_sequence, 1) <= 1
                             AND (events.max_entity_revision IS NULL
                                  OR events.max_entity_revision <> states.revision
                                  OR receipts.max_entity_revision IS NULL))
                         OR (COALESCE(room_events.min_sequence, 1) > 1
                             AND ((events.max_entity_revision IS NOT NULL
                                   AND (events.max_entity_revision <> states.revision
                                        OR (receipts.max_entity_revision IS NULL
                                            AND states.revision < 2)))
                                  OR (events.max_entity_revision IS NULL
                                      AND (receipts.max_entity_revision IS NOT NULL
                                           OR states.revision > room_events.min_sequence - 1))))))
         ),
         idempotency_violations AS (
             SELECT records.idempotency_key
             FROM idempotency_records AS records
             LEFT JOIN room_mutation_heads AS heads ON heads.room_id = records.room_id
             LEFT JOIN resource_states AS states
               ON states.resource_id = records.resource_id
              AND states.room_id = records.room_id
             WHERE heads.room_id IS NULL
                OR states.resource_id IS NULL
                OR records.room_revision > heads.revision
                OR records.room_revision < records.entity_revision
                OR records.entity_revision > states.revision
                OR records.last_event_sequence > heads.last_event_sequence
                OR (SELECT COUNT(*)
                    FROM durable_events AS events
                    WHERE events.room_id = records.room_id
                      AND events.room_sequence BETWEEN records.first_event_sequence
                                                   AND records.last_event_sequence
                      AND events.entity_id = records.resource_id
                      AND events.actor_principal_id = records.principal_id
                      AND events.entity_revision = records.entity_revision)
                   <> records.last_event_sequence - records.first_event_sequence + 1
         ),
         ownership_violations AS (
             SELECT rooms.id
             FROM rooms
             LEFT JOIN room_members AS membership
               ON membership.room_id = rooms.id
              AND membership.principal_id = rooms.owner_principal_id
              AND membership.role = 'owner'
             WHERE membership.room_id IS NULL
         )
         SELECT (SELECT COUNT(*) FROM room_mutation_heads),
                (SELECT COUNT(*) FROM durable_events),
                (SELECT COUNT(*) FROM idempotency_records),
                (SELECT COUNT(*) FROM head_violations)
                  + (SELECT COUNT(*) FROM event_violations)
                  + (SELECT COUNT(*) FROM state_violations)
                  + (SELECT COUNT(*) FROM idempotency_violations)
                  + (SELECT COUNT(*) FROM ownership_violations){floor_sum}"
    );
    let (head_count, event_count, idempotency_count, violation_count): (i64, i64, i64, i64) =
        sqlx::query_as(&query).fetch_one(pool).await?;
    if violation_count != 0 {
        return Err(BackupError::Verification(format!(
            "backup durable history is inconsistent: heads={head_count}, events={event_count}, \
             idempotency_records={idempotency_count}, violations={violation_count}"
        )));
    }
    Ok(())
}

async fn read_journal_mode(opened: &OpenedBackup, path: &Path) -> Result<String, BackupError> {
    opened.require_path_unchanged(path)?;
    let pool = open_descriptor_read_only_pool(opened).await?;
    let mode = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await;
    pool.close().await;
    opened.require_path_unchanged(path)?;
    Ok(mode?)
}

async fn open_store_pool(path: &Path, create: bool) -> Result<SqlitePool, BackupError> {
    // Deliberately omit journal_mode so startup never changes an existing store
    // merely by inspecting or migrating it.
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

async fn open_maintenance_pool(path: &Path) -> Result<SqlitePool, BackupError> {
    // Deliberately omit journal_mode: SQLx then preserves the existing mode.
    // Restore changes WAL to DELETE only in the explicit maintenance transition.
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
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

/// Opens SQLite through the already validated descriptor instead of reopening
/// the public path. A concurrent path swap (including a swap-back) therefore
/// cannot change which file schema, journal mode or history is observed.
async fn open_descriptor_read_only_pool(opened: &OpenedBackup) -> Result<SqlitePool, BackupError> {
    let descriptor_path = opened.descriptor_path()?;
    let options = SqliteConnectOptions::new()
        .filename(&descriptor_path)
        .create_if_missing(false)
        .read_only(true)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(100));
    Ok(SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?)
}

/// Opens a read-only pool only while the canonical path still denotes the
/// validated descriptor identity, and revalidates immediately after connect.
async fn open_read_only_pool_bound(
    identity: &OpenedStoreIdentity,
) -> Result<SqlitePool, BackupError> {
    identity.require_alias_unchanged()?;
    let pool = open_read_only_pool(identity.canonical_path()).await?;
    if let Err(error) = identity.require_alias_unchanged() {
        pool.close().await;
        return Err(error);
    }
    Ok(pool)
}

async fn open_store_pool_bound(
    identity: &OpenedStoreIdentity,
    create: bool,
) -> Result<SqlitePool, BackupError> {
    identity.require_alias_unchanged()?;
    let pool = open_store_pool(identity.canonical_path(), create).await?;
    if let Err(error) = identity.require_alias_unchanged() {
        pool.close().await;
        return Err(error);
    }
    Ok(pool)
}

async fn restore_wal_mode_if_changed(
    pool: &SqlitePool,
    changed_from_wal: bool,
) -> Result<(), sqlx::Error> {
    if changed_from_wal {
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
            .fetch_one(pool)
            .await?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(sqlx::Error::Protocol(format!(
                "SQLite refused to restore WAL journal mode (reported {mode})"
            )));
        }
    }
    Ok(())
}

async fn restore_wal_after_failure(
    pool: &SqlitePool,
    changed_from_wal: bool,
    error: BackupError,
) -> BackupError {
    let revert = restore_wal_mode_if_changed(pool, changed_from_wal).await;
    pool.close().await;
    append_wal_revert_failure(error, revert)
}

async fn restore_wal_after_restoring_original(
    pool: &SqlitePool,
    changed_from_wal: bool,
    error: BackupError,
) -> BackupError {
    let revert = restore_wal_mode_if_changed(pool, changed_from_wal).await;
    pool.close().await;
    match revert {
        Ok(()) if changed_from_wal => {
            append_error_context(error, "WAL journal mode was restored".to_owned())
        }
        Ok(()) => error,
        Err(revert_error) => append_wal_revert_failure(error, Err(revert_error)),
    }
}

fn append_error_context(error: BackupError, context: String) -> BackupError {
    match error {
        BackupError::Verification(message) => {
            BackupError::Verification(format!("{message}; {context}"))
        }
        BackupError::UnsafePath(message) => {
            BackupError::UnsafePath(format!("{message}; {context}"))
        }
        error => BackupError::Verification(format!("{error}; {context}")),
    }
}

fn append_wal_revert_failure(error: BackupError, revert: Result<(), sqlx::Error>) -> BackupError {
    let Err(revert_error) = revert else {
        return error;
    };
    append_error_context(
        error,
        format!("failed to restore WAL journal mode: {revert_error}"),
    )
}

fn validate_expected_digest(expected_sha256: &str) -> Result<(), BackupError> {
    if expected_sha256.len() != 64
        || !expected_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(BackupError::Verification(
            "trusted backup digest must be 64 lowercase hexadecimal characters".to_owned(),
        ));
    }
    Ok(())
}

fn reject_same_restore_path(backup: &Path, destination: &Path) -> Result<(), BackupError> {
    require_regular_file(backup, "backup")?;
    let same_path = backup == destination
        || (destination.exists() && fs::canonicalize(backup)? == fs::canonicalize(destination)?);
    if same_path {
        return Err(BackupError::UnsafePath(
            "backup and restore destination must be different files".to_owned(),
        ));
    }
    Ok(())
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

fn require_application_store_path(path: &Path) -> Result<(), BackupError> {
    require_real_parent(path)?;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => {
            require_regular_file(path, "application store")?;
            Ok(())
        }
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

fn reject_reserved_sidecar_destination_for_identity(
    destination: &Path,
    source_identity: &OpenedStoreIdentity,
    description: &str,
) -> Result<(), BackupError> {
    reject_reserved_sidecar_destination(
        destination,
        source_identity.requested_path(),
        description,
    )?;
    reject_reserved_sidecar_destination(destination, source_identity.canonical_path(), description)
}

fn reject_reserved_sidecar_destination(
    destination: &Path,
    source: &Path,
    description: &str,
) -> Result<(), BackupError> {
    let canonical_destination = canonical_parent_with_name(destination)?;
    for suffix in SQLITE_SIDECARS {
        let reserved = sqlite_sidecar(source, suffix);
        if canonical_parent_with_name(&reserved)? == canonical_destination {
            return Err(BackupError::UnsafePath(format!(
                "{description} {} is reserved as a SQLite sidecar of {}",
                destination.display(),
                source.display()
            )));
        }
    }
    Ok(())
}

/// Resolves the real parent directory while preserving the requested final
/// component. Sidecar destinations generally do not exist yet, so canonicalizing
/// the whole path is not available; resolving the parent still folds `.` and
/// `..` aliases into one comparable path.
fn canonical_parent_with_name(path: &Path) -> Result<PathBuf, BackupError> {
    let parent = effective_parent(path);
    let name = path
        .file_name()
        .ok_or_else(|| BackupError::UnsafePath(format!("{} has no file name", path.display())))?;
    let canonical_parent = fs::canonicalize(parent)?;
    Ok(canonical_parent.join(name))
}

struct OpenedBackup {
    file: fs::File,
    source: PathBuf,
    identity: FileIdentity,
    bytes: u64,
    description: &'static str,
}

impl OpenedBackup {
    fn open(path: &Path) -> Result<Self, BackupError> {
        reject_sqlite_sidecars(path, "backup artifact")?;
        Self::open_as(path, "backup artifact", true)
    }

    fn open_recovery_source(path: &Path) -> Result<Self, BackupError> {
        Self::open_as(path, "restore destination", false)
    }

    fn open_as(
        path: &Path,
        description: &'static str,
        require_nonempty: bool,
    ) -> Result<Self, BackupError> {
        require_real_parent(path)?;
        require_regular_file(path, description)?;

        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        validate_regular_metadata(&metadata, path, description)?;
        if require_nonempty && metadata.len() == 0 {
            return Err(BackupError::Verification(format!("{description} is empty")));
        }
        let identity = descriptor_identity(path, &metadata)?;
        if file_identity(path)? != identity {
            return Err(BackupError::UnsafePath(format!(
                "{description} path changed while its descriptor was opened"
            )));
        }
        Ok(Self {
            file,
            source: path.to_path_buf(),
            identity,
            bytes: metadata.len(),
            description,
        })
    }

    fn read_header(&mut self) -> Result<Option<[u8; 16]>, BackupError> {
        self.file.seek(SeekFrom::Start(0))?;
        let mut header = [0_u8; 16];
        match self.file.read_exact(&mut header) {
            Ok(()) => Ok(Some(header)),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            Err(error) => Err(BackupError::Io(error)),
        }
    }

    fn copy_to(&mut self, destination: &Path) -> Result<(), BackupError> {
        self.file.seek(SeekFrom::Start(0))?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options.open(destination)?;
        let copied = io::copy(&mut self.file, &mut output)?;
        output.flush()?;
        output.sync_all()?;

        let metadata = self.file.metadata()?;
        validate_regular_metadata(&metadata, &self.source, self.description)?;
        if descriptor_identity(&self.source, &metadata)? != self.identity
            || metadata.len() != self.bytes
            || copied != self.bytes
        {
            return Err(BackupError::Verification(format!(
                "opened {} changed while it was being staged",
                self.description
            )));
        }
        Ok(())
    }

    fn hash(&mut self) -> Result<(String, u64), BackupError> {
        self.file.seek(SeekFrom::Start(0))?;
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];
        let mut bytes = 0_u64;
        loop {
            let read = self.file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            bytes = bytes
                .checked_add(read as u64)
                .ok_or_else(|| BackupError::Verification("backup size overflow".to_owned()))?;
        }
        let metadata = self.file.metadata()?;
        if descriptor_identity(&self.source, &metadata)? != self.identity
            || metadata.len() != self.bytes
            || bytes != self.bytes
        {
            return Err(BackupError::Verification(format!(
                "opened {} changed while it was being hashed",
                self.description
            )));
        }
        Ok((format!("{:x}", hasher.finalize()), bytes))
    }

    fn require_path_unchanged(&self, path: &Path) -> Result<(), BackupError> {
        let descriptor_metadata = self.file.metadata()?;
        validate_regular_metadata(&descriptor_metadata, &self.source, self.description)?;
        let path_metadata = require_regular_file(path, self.description)?;
        if descriptor_identity(&self.source, &descriptor_metadata)? != self.identity
            || descriptor_metadata.len() != self.bytes
            || file_identity(path)? != self.identity
            || path_metadata.len() != self.bytes
        {
            return Err(BackupError::UnsafePath(format!(
                "{} path changed after its descriptor was validated",
                self.description
            )));
        }
        Ok(())
    }

    /// Path selecting exactly this validated descriptor, so SQLite cannot be
    /// redirected by a concurrent public-path swap between validation and open.
    fn descriptor_path(&self) -> Result<PathBuf, BackupError> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let fd = self.file.as_raw_fd();
            if Path::new("/proc/self/fd").is_dir() {
                return Ok(Path::new("/proc/self/fd").join(fd.to_string()));
            }
            if Path::new("/dev/fd").is_dir() {
                return Ok(Path::new("/dev/fd").join(fd.to_string()));
            }
            Err(BackupError::UnsafePath(
                "descriptor-bound path is unavailable on this platform".to_owned(),
            ))
        }
        #[cfg(not(unix))]
        {
            let _ = self;
            Err(BackupError::UnsafePath(
                "descriptor-bound pools require a Unix descriptor filesystem".to_owned(),
            ))
        }
    }
}

fn validate_regular_metadata(
    metadata: &fs::Metadata,
    path: &Path,
    description: &str,
) -> Result<(), BackupError> {
    if !metadata.is_file() {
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

fn descriptor_identity(_path: &Path, metadata: &fs::Metadata) -> Result<FileIdentity, BackupError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(FileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        file_identity(_path)
    }
}

fn create_private_store_file(path: &Path) -> Result<(), BackupError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    file.sync_all()?;
    sync_parent(path)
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

fn publish_no_replace(source: &Path, destination: &Path) -> Result<Option<String>, BackupError> {
    publish_no_replace_with_cleanup(source, destination, |path| fs::remove_file(path))
}

fn publish_no_replace_with_cleanup<F>(
    source: &Path,
    destination: &Path,
    cleanup: F,
) -> Result<Option<String>, BackupError>
where
    F: FnOnce(&Path) -> io::Result<()>,
{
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
    Ok(cleanup(source)
        .err()
        .map(|error| format!("published artifact temporary source cleanup failed: {error}")))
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
                if let Err(error) = fs::remove_file(source) {
                    return match remove_owned_recovery(&recovery_path) {
                        Ok(()) => Err(BackupError::Io(error)),
                        Err(cleanup) => Err(BackupError::Verification(format!(
                            "recovery publication source cleanup failed: {error}; published recovery cleanup failed: {cleanup}"
                        ))),
                    };
                }
                if let Err(error) = sync_parent(&recovery_path) {
                    return match remove_owned_recovery(&recovery_path) {
                        Ok(()) => Err(error),
                        Err(cleanup) => Err(BackupError::Verification(format!(
                            "recovery publication parent sync failed: {error}; published recovery cleanup failed: {cleanup}"
                        ))),
                    };
                }
                return Ok(BackupReceipt {
                    path: recovery_path,
                    sha256: receipt.sha256,
                    bytes: receipt.bytes,
                    schema_version: receipt.schema_version,
                    outcome: receipt.outcome,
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

fn append_backup_warning(receipt: &mut BackupReceipt, warning: String) {
    receipt.outcome = match std::mem::replace(&mut receipt.outcome, BackupOutcome::VerifiedDurable)
    {
        BackupOutcome::VerifiedDurable => BackupOutcome::CommittedWithWarning(warning),
        BackupOutcome::UnverifiedRecovery => {
            BackupOutcome::CommittedWithWarning(format!("unverified recovery; {warning}"))
        }
        BackupOutcome::CommittedWithWarning(existing) => {
            BackupOutcome::CommittedWithWarning(format!("{existing}; {warning}"))
        }
    };
}

fn append_restore_warning(receipt: &mut RestoreReceipt, warning: String) {
    receipt.outcome = match std::mem::replace(&mut receipt.outcome, RestoreOutcome::VerifiedDurable)
    {
        RestoreOutcome::VerifiedDurable => RestoreOutcome::CommittedWithWarning(warning),
        RestoreOutcome::CommittedWithWarning(existing) => {
            RestoreOutcome::CommittedWithWarning(format!("{existing}; {warning}"))
        }
    };
}

fn backup_outcome(warnings: Vec<String>) -> BackupOutcome {
    if warnings.is_empty() {
        BackupOutcome::VerifiedDurable
    } else {
        BackupOutcome::CommittedWithWarning(warnings.join("; "))
    }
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

fn prepare_maintenance_lock_file(path: &Path) -> Result<(), BackupError> {
    loop {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                validate_regular_metadata(&metadata, path, "maintenance database")?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::{MetadataExt, PermissionsExt};
                    if metadata.permissions().mode() & 0o777 != 0o600 || metadata.nlink() != 1 {
                        return Err(BackupError::UnsafePath(format!(
                            "maintenance database {} must have mode 0600 and one link",
                            path.display()
                        )));
                    }
                }
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut options = OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                match options.open(path) {
                    Ok(file) => {
                        file.sync_all()?;
                        sync_parent(path)?;
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(BackupError::Io(error)),
                }
            }
            Err(error) => return Err(BackupError::Io(error)),
        }
    }
}

fn maintenance_lock_path(path: &Path) -> PathBuf {
    let parent = effective_parent(path);
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("store.sqlite3");
    parent.join(format!(".{name}.terminalq-maintenance.lock"))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(1);

    #[tokio::test]
    async fn non_contention_begin_failure_preserves_the_sqlite_error() {
        let options = SqliteConnectOptions::new().in_memory(true);
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        let error = sqlx::query("BEGIN EXCLUSIVE INVALID")
            .execute(&mut connection)
            .await
            .unwrap_err();
        assert!(!is_sqlite_contention(&error));

        let classified = classify_maintenance_begin_error(error, true);
        assert!(
            matches!(classified, BackupError::Sqlite(_)),
            "non-contention failure was misreported as maintenance contention: {classified}"
        );
    }

    #[test]
    fn publish_reports_cleanup_failure_after_the_destination_is_committed() {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-backup-publication-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("private-snapshot.sqlite3");
        let destination = root.join("published.sqlite3");
        fs::write(&source, b"verified snapshot").unwrap();

        let warning = publish_no_replace_with_cleanup(&source, &destination, |_| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected temporary cleanup failure",
            ))
        })
        .expect("publication is committed before cleanup");

        assert_eq!(fs::read(&destination).unwrap(), b"verified snapshot");
        assert!(source.exists());
        let warning = warning.expect("report post-commit cleanup warning");
        assert!(warning.contains("injected temporary cleanup failure"));
        assert!(matches!(
            backup_outcome(vec![warning]),
            BackupOutcome::CommittedWithWarning(message)
                if message.contains("injected temporary cleanup failure")
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replacement_publication_failure_restores_the_original_namespace_entry() {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-restore-precommit-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("destination.sqlite3");
        let replacement = root.join("replacement.sqlite3");
        fs::write(&destination, b"original store").unwrap();
        fs::write(&replacement, b"replacement store").unwrap();
        let mut opened_destination = OpenedBackup::open_recovery_source(&destination).unwrap();

        let result = atomic_replace_bound_with(
            &destination,
            &replacement,
            &mut opened_destination,
            || {},
            |_, _| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected hard-link failure",
                ))
            },
            |path| fs::remove_file(path),
            || Ok(()),
        );

        assert!(result.is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"original store");
        assert_eq!(fs::read(&replacement).unwrap(), b"replacement store");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn post_publication_failure_is_a_warning_not_a_false_rollback_error() {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-restore-postcommit-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("destination.sqlite3");
        let replacement = root.join("replacement.sqlite3");
        fs::write(&destination, b"original store").unwrap();
        fs::write(&replacement, b"replacement store").unwrap();
        let mut opened_destination = OpenedBackup::open_recovery_source(&destination).unwrap();

        let warnings = atomic_replace_bound_with(
            &destination,
            &replacement,
            &mut opened_destination,
            || {},
            |source, published| fs::hard_link(source, published),
            |path| fs::remove_file(path),
            || {
                Err(BackupError::Verification(
                    "injected post-publication descriptor failure".to_owned(),
                ))
            },
        )
        .expect("publication already committed");

        assert_eq!(fs::read(&destination).unwrap(), b"replacement store");
        assert!(
            warnings.iter().any(|warning| {
                warning.contains("injected post-publication descriptor failure")
            })
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_cleanup_propagates_remove_and_parent_sync_failures() {
        let path = Path::new("owned-recovery.sqlite3");
        let remove_error = remove_owned_recovery_with(
            path,
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected remove failure",
                ))
            },
            |_| Ok(()),
        )
        .unwrap_err()
        .to_string();
        assert!(remove_error.contains("injected remove failure"));

        let sync_error = remove_owned_recovery_with(
            path,
            |_| Ok(()),
            |_| {
                Err(BackupError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected parent sync failure",
                )))
            },
        )
        .unwrap_err()
        .to_string();
        assert!(sync_error.contains("injected parent sync failure"));
    }

    #[test]
    fn partial_displacement_cleanup_or_sync_failure_still_reports_original_restored() {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-restore-partial-displacement-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();

        // Cleanup failure after the restoring hard link: the public name is
        // already the original inode and must be classified as restored.
        let displaced = root.join("displaced-cleanup.sqlite3");
        let destination = root.join("destination-cleanup.sqlite3");
        fs::write(&displaced, b"original store").unwrap();
        let cleanup_failure = restore_displaced_no_replace_with(
            &displaced,
            &destination,
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected displaced cleanup failure",
                ))
            },
            |_| Ok(()),
        )
        .expect("hard link restored the original before cleanup failed");
        assert!(cleanup_failure.original_restored);
        assert_eq!(fs::read(&destination).unwrap(), b"original store");
        assert_eq!(cleanup_failure.warnings.len(), 1);
        assert!(cleanup_failure.warnings[0].contains("injected displaced cleanup failure"));

        // Durability sync failure after cleanup: restoration already succeeded.
        let displaced = root.join("displaced-sync.sqlite3");
        let destination = root.join("destination-sync.sqlite3");
        fs::write(&displaced, b"original store").unwrap();
        let sync_failure = restore_displaced_no_replace_with(
            &displaced,
            &destination,
            |path| fs::remove_file(path),
            |_| {
                Err(BackupError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected restored parent sync failure",
                )))
            },
        )
        .expect("hard link restored the original before parent sync failed");
        assert!(sync_failure.original_restored);
        assert_eq!(fs::read(&destination).unwrap(), b"original store");
        assert!(!displaced.exists());
        assert_eq!(sync_failure.warnings.len(), 1);
        assert!(sync_failure.warnings[0].contains("injected restored parent sync failure"));

        let failure = failure_after_displacement_with(
            BackupError::Verification("restore destination was created concurrently".to_owned()),
            &displaced,
            &destination,
            |_, _| {
                Ok(DisplacedRestoreOutcome {
                    original_restored: true,
                    warnings: vec!["injected post-restore cleanup failure".to_owned()],
                })
            },
        );
        assert!(failure.original_restored);
        let error = failure
            .with_recovery_context(&root.join("recovery.sqlite3"))
            .to_string();
        assert!(error.contains("injected post-restore cleanup failure"));
        assert!(error.contains("the original destination was restored under its public name"));
        assert!(!error.contains("was not restored"));
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn original_restoration_classification_reports_and_reverts_wal_mode() {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-restore-wal-classification-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("destination.sqlite3");
        let pool = open_store_pool(&destination, true).await.unwrap();
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA journal_mode = DELETE")
            .execute(&pool)
            .await
            .unwrap();

        let error = AtomicReplaceFailure::precommit(BackupError::Verification(
            "injected switch failure".to_owned(),
        ))
        .with_recovery_context(&root.join("recovery.sqlite3"));
        assert!(
            error
                .to_string()
                .contains("the original destination was restored under its public name")
        );

        let error = restore_wal_after_restoring_original(&pool, true, error).await;
        let message = error.to_string();
        assert!(message.contains("the original destination was restored under its public name"));
        assert!(message.contains("WAL journal mode was restored"));

        let verified = open_read_only_pool(&destination).await.unwrap();
        let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&verified)
            .await
            .unwrap();
        verified.close().await;
        assert_eq!(journal.to_ascii_lowercase(), "wal");
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn wal_journal_mode_restore_rejects_an_unchanged_reported_mode() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true))
            .await
            .unwrap();
        let error = restore_wal_mode_if_changed(&pool, true)
            .await
            .expect_err("an in-memory database reports memory instead of WAL");
        assert!(
            error.to_string().contains("WAL journal mode"),
            "unexpected WAL verification error: {error}"
        );
        pool.close().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn descriptor_bound_inspection_ignores_a_swapped_public_path() {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-descriptor-swap-back-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("destination.sqlite3");
        let preserved = root.join("destination.preserved.sqlite3");
        let replacement = root.join("replacement.sqlite3");

        let original_pool = open_store_pool(&destination, true).await.unwrap();
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&original_pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA user_version = 7")
            .execute(&original_pool)
            .await
            .unwrap();
        original_pool.close().await;

        let replacement_pool = open_store_pool(&replacement, true).await.unwrap();
        sqlx::query("PRAGMA journal_mode = DELETE")
            .execute(&replacement_pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA user_version = 9")
            .execute(&replacement_pool)
            .await
            .unwrap();
        replacement_pool.close().await;

        let opened = OpenedBackup::open_recovery_source(&destination).unwrap();
        fs::rename(&destination, &preserved).unwrap();
        fs::rename(&replacement, &destination).unwrap();

        let pool = open_descriptor_read_only_pool(&opened).await.unwrap();
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&pool)
            .await
            .unwrap();
        let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .unwrap();
        pool.close().await;
        assert_eq!(
            version, 7,
            "descriptor pool observed the swapped public path"
        );
        assert_eq!(journal.to_ascii_lowercase(), "wal");

        fs::rename(&destination, &replacement).unwrap();
        fs::rename(&preserved, &destination).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn descriptor_bound_permission_tightening_rejects_a_post_validation_path_swap() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-store-chmod-swap-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let store = root.join("store.sqlite3");
        let saved = root.join("store.saved.sqlite3");
        let alias = root.join("alias.sqlite3");
        fs::write(&store, b"validated store").unwrap();
        fs::write(&alias, b"alias target").unwrap();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&alias, fs::Permissions::from_mode(0o644)).unwrap();

        let identity = OpenedStoreIdentity::open_strict(&store, "application store").unwrap();
        fs::rename(&store, &saved).unwrap();
        symlink(&alias, &store).unwrap();
        let error = identity.make_private_and_durable().unwrap_err().to_string();
        assert!(
            error.contains("changed") || error.contains("alias"),
            "unexpected post-swap error: {error}"
        );
        assert_eq!(
            fs::metadata(&alias).unwrap().permissions().mode() & 0o777,
            0o644,
            "descriptor-bound tightening redirected chmod to the swapped alias"
        );
        assert_eq!(
            fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(fs::read(&alias).unwrap(), b"alias target");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn staged_replacement_history_read_is_bound_to_the_validated_descriptor() {
        async fn write_history_fixture(path: &Path, revision: i64, sequence: i64) {
            let options = SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Delete);
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(options)
                .await
                .unwrap();
            sqlx::raw_sql(
                "CREATE TABLE rooms (id TEXT NOT NULL PRIMARY KEY);
                 CREATE TABLE room_mutation_heads (
                     room_id TEXT NOT NULL PRIMARY KEY,
                     revision INTEGER NOT NULL,
                     last_event_sequence INTEGER NOT NULL
                 );
                 CREATE TABLE resource_states (
                     resource_id TEXT NOT NULL PRIMARY KEY,
                     room_id TEXT NOT NULL,
                     revision INTEGER NOT NULL
                 );
                 CREATE TABLE durable_events (
                     event_id TEXT NOT NULL PRIMARY KEY,
                     room_id TEXT NOT NULL,
                     room_sequence INTEGER NOT NULL
                 );
                 CREATE TABLE idempotency_records (
                     principal_id TEXT NOT NULL,
                     room_id TEXT NOT NULL,
                     operation TEXT NOT NULL,
                     idempotency_key TEXT NOT NULL,
                     resource_id TEXT NOT NULL,
                     room_revision INTEGER NOT NULL,
                     entity_revision INTEGER NOT NULL,
                     first_event_sequence INTEGER NOT NULL,
                     last_event_sequence INTEGER NOT NULL
                 );
                 CREATE TABLE durable_event_retention_floors (
                     room_id TEXT NOT NULL PRIMARY KEY,
                     first_retained_sequence INTEGER NOT NULL
                 );",
            )
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO rooms (id) VALUES ('room_wire')")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO room_mutation_heads (room_id, revision, last_event_sequence)
                 VALUES ('room_wire', ?, ?)",
            )
            .bind(revision)
            .bind(sequence)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO resource_states (resource_id, room_id, revision)
                 VALUES ('res_brief', 'room_wire', ?)",
            )
            .bind(revision)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO durable_events (event_id, room_id, room_sequence)
                 VALUES ('evt_fixture', 'room_wire', ?)",
            )
            .bind(sequence)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO idempotency_records (
                     principal_id, room_id, operation, idempotency_key, resource_id,
                     room_revision, entity_revision, first_event_sequence,
                     last_event_sequence
                 ) VALUES ('prn_owner', 'room_wire', 'brief.update', 'request-0001',
                           'res_brief', ?, ?, ?, ?)",
            )
            .bind(revision)
            .bind(revision)
            .bind(sequence)
            .bind(sequence)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO durable_event_retention_floors
                     (room_id, first_retained_sequence)
                 VALUES ('room_wire', ?)",
            )
            .bind(sequence)
            .execute(&pool)
            .await
            .unwrap();
            pool.close().await;
        }

        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-history-swap-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let staged = root.join("replacement.sqlite3");
        let saved = root.join("replacement.saved.sqlite3");
        let decoy = root.join("decoy.sqlite3");
        write_history_fixture(&staged, 2, 2).await;
        write_history_fixture(&decoy, 4, 4).await;

        let opened = OpenedBackup::open(&staged).unwrap();
        fs::rename(&staged, &saved).unwrap();
        fs::rename(&decoy, &staged).unwrap();

        let position = read_history_position_from_descriptor(&opened, 2)
            .await
            .expect("descriptor-bound history read must stay on the validated inode");
        assert_eq!(position.room_revision_total, 2);
        assert_eq!(position.event_watermark_total, 2);
        assert_eq!(position.resource_revision_total, 2);
        assert_eq!(position.retention_floor_total, 2);

        drop(opened);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn displaced_validation_failure_preserves_swapped_file_and_retains_recovery() {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "terminalq-displaced-swap-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("destination.sqlite3");
        let replacement = root.join("replacement.sqlite3");
        let swapped = root.join("swapped.sqlite3");
        fs::write(&destination, b"original-store").unwrap();
        fs::write(&replacement, b"replacement-store").unwrap();
        fs::write(&swapped, b"concurrent-swapped-store").unwrap();

        let mut opened_destination = OpenedBackup::open(&destination).unwrap();
        let dest_for_swap = destination.clone();
        let swapped_for_swap = swapped.clone();
        let failure = atomic_replace_bound_with(
            &destination,
            &replacement,
            &mut opened_destination,
            move || {
                fs::rename(&swapped_for_swap, &dest_for_swap).unwrap();
            },
            |source, published| fs::hard_link(source, published),
            |path| fs::remove_file(path),
            || Ok(()),
        )
        .expect_err("concurrent pre-rename swap must fail displaced validation");

        assert!(
            !failure.original_restored,
            "swapped file restored at destination must not be classified as original_restored"
        );
        assert_eq!(fs::read(&destination).unwrap(), b"concurrent-swapped-store");
        let message = failure
            .with_recovery_context(&root.join("recovery.sqlite3"))
            .to_string();
        assert!(message.contains("was not restored"));
        assert!(message.contains("durable recovery was retained"));

        drop(opened_destination);
        fs::remove_dir_all(root).unwrap();
    }
}
