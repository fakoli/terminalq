//! Isolated live-mode SQLite persistence for validated local portfolio books.
//!
//! Uses `terminalq-store`'s transactional `AtomicMutationStore` (`BEGIN IMMEDIATE`)
//! on a dedicated live SQLite database (never seeded with synthetic demo holdings),
//! enforces principal-scoped `idempotency_key` replay and `409`-mapped conflict
//! detection, associates each book with an owner-scoped read-only `ServiceBinding`
//! with zero automatic bot/room access, and returns an explicit unconfigured state
//! before any local book has been imported.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::startup::{SEED_OWNER_DISPLAY_NAME, SEED_OWNER_PRINCIPAL_ID, open_local};
use terminalq_store::tx::{AtomicMutationStore, CreateResourceMutation, MutationError, NewEvent};
use thiserror::Error;

use crate::portfolio_ingest::{PortfolioIngestFormat, ValidatedPortfolioBook, hex_lower};

/// Dedicated live-store room identifier for owner-scoped portfolio imports.
pub const LIVE_PORTFOLIO_ROOM_ID: &str = "room_live_portfolio";

/// Idempotency operation name for live portfolio imports.
pub const LIVE_PORTFOLIO_OPERATION: &str = "portfolio.import";

/// Resource state `kind` tag persisted in `resource_states.state_json`.
const LIVE_PORTFOLIO_RESOURCE_KIND: &str = "live_portfolio_import";

/// Access mode for the owner-scoped portfolio `ServiceBinding` (PRD R005 / D006).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingAccessMode {
    ReadOnly,
}

/// Owner-scoped read-only `ServiceBinding` metadata linked to an imported live book.
///
/// Never grants automatic bot or room access and never stores literal credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortfolioServiceBinding {
    pub binding_id: String,
    pub owner_principal_id: String,
    pub access_mode: BindingAccessMode,
    pub automatic_bot_access: bool,
    pub automatic_room_access: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_ref: Option<String>,
}

/// Durable record persisted atomically inside the isolated live SQLite store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedPortfolioImport {
    pub kind: String,
    pub import_id: String,
    /// Monotonic committed room revision assigned transactionally by
    /// `AtomicMutationStore` via `final_room_revision_json_pointer`.
    pub room_revision: u64,
    pub owner_principal_id: String,
    pub source_format: PortfolioIngestFormat,
    pub imported_at: String,
    pub service_binding: PortfolioServiceBinding,
    pub book: ValidatedPortfolioBook,
}

/// Unified persisted record stored in `resource_states.state_json`, flattening
/// [`PersistedPortfolioImport`] with optional API-level metadata so CLI imports
/// and HTTP API imports share one authoritative SQLite schema (`TQ-105`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedPortfolioImportRecord {
    #[serde(flatten)]
    pub import: PersistedPortfolioImport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub single_name_cap_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub holding_asset_class_overrides: BTreeMap<String, String>,
}

/// Optional metadata and concurrency guards attached to an authoritative
/// [`LivePortfolioStore::import_book_with_options`] commit.
#[derive(Debug, Clone, Default)]
pub struct PortfolioImportOptions {
    pub account_label: Option<String>,
    pub provider_binding_id: Option<String>,
    pub single_name_cap_pct: Option<f64>,
    pub warnings: Vec<String>,
    pub holding_asset_class_overrides: BTreeMap<String, String>,
    pub expected_room_revision: Option<Revision>,
    pub unmatchable_expected_room_revision: Option<u64>,
    pub request_fingerprint_override: Option<RequestFingerprint>,
    pub import_id_override: Option<String>,
    pub event_id_override: Option<String>,
}

/// Receipt returned by [`LivePortfolioStore::import_book_with_options`] carrying
/// the full unified [`PersistedPortfolioImportRecord`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioImportReceiptWithMeta {
    pub import_id: String,
    pub room_revision: u64,
    pub entity_revision: u64,
    pub replayed: bool,
    pub record: PersistedPortfolioImportRecord,
}

/// Input request for committing a validated local portfolio book into the live store.
#[derive(Debug, Clone)]
pub struct ImportPortfolioRequest {
    pub owner_principal_id: PrincipalId,
    pub idempotency_key: IdempotencyKey,
    pub source_format: PortfolioIngestFormat,
    pub book: ValidatedPortfolioBook,
    pub imported_at: DateTime<Utc>,
    pub vault_ref: Option<String>,
}

/// Receipt returned after an atomic portfolio import or idempotent replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioImportReceipt {
    pub import_id: String,
    pub room_revision: u64,
    pub entity_revision: u64,
    pub replayed: bool,
    pub record: PersistedPortfolioImport,
}

/// Explicit result of querying live mode for the current local portfolio book.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LiveBookQueryState {
    /// No local portfolio book has been imported yet; live mode never falls back
    /// to synthetic demo holdings.
    Unconfigured { message: String },
    /// A validated local portfolio book is persisted in the isolated live store.
    Configured {
        room_revision: u64,
        latest: Box<PersistedPortfolioImport>,
    },
}

/// Fail-closed live portfolio store errors.
#[derive(Debug, Error)]
pub enum LivePortfolioStoreError {
    #[error("live portfolio store is unconfigured: no local portfolio book has been imported")]
    Unconfigured,

    #[error(
        "idempotency key {idempotency_key:?} was already used for a different portfolio import"
    )]
    ImportConflict { idempotency_key: String },

    #[error("portfolio revision conflict: expected {expected}, actual {actual}")]
    StaleRevision { expected: u64, actual: u64 },

    #[error("actor is not authorized to access the live portfolio store")]
    Unauthorized,

    #[error("refusing to open synthetic Night Wire store in live mode")]
    SyntheticStoreForbidden,

    #[error("invalid live store identifier: {0}")]
    InvalidIdentifier(String),

    #[error("live store storage failure: {0}")]
    Storage(#[from] sqlx::Error),

    #[error("live store mutation failure: {0}")]
    Mutation(#[from] MutationError),

    #[error("corrupt persisted live portfolio record: {0}")]
    CorruptState(String),
}

/// Lightweight deserialization probe to filter `resource_states.state_json`
/// and compare committed `room_revision` without allocating a full DOM or
/// deserializing non-winning import records.
#[derive(Debug, Deserialize)]
struct KindProbe<'a> {
    #[serde(default, borrow)]
    kind: Option<Cow<'a, str>>,
    #[serde(default)]
    room_revision: Option<u64>,
}

/// Validates that a `PrincipalId` satisfies `terminalq-store`'s contract
/// identifier pattern (`<prefix>_<suffix>`, lowercase ASCII/digits with `. _ -`
/// in the suffix) before provisioning a live store room.
fn validate_contract_principal_id(principal: &PrincipalId) -> Result<(), LivePortfolioStoreError> {
    let value = principal.as_str();
    let Some((prefix, suffix)) = value.split_once('_') else {
        return Err(LivePortfolioStoreError::InvalidIdentifier(format!(
            "owner_principal_id {value:?} must use contract '<prefix>_<suffix>' format"
        )));
    };
    let valid_prefix = prefix
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && prefix
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
    let valid_suffix = suffix
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && suffix.chars().all(|ch| {
            ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-')
        });
    if valid_prefix && valid_suffix {
        Ok(())
    } else {
        Err(LivePortfolioStoreError::InvalidIdentifier(format!(
            "owner_principal_id {value:?} must match contract identifier pattern"
        )))
    }
}

/// Validates an opaque `vault_ref` handle matching the OpenAPI `VaultRef`
/// contract (`^vlt_[a-z0-9][a-z0-9_.-]*$`, 5..=128 ASCII chars, never echoing
/// raw input on failure).
pub fn validate_vault_ref(raw: &str) -> Result<(), LivePortfolioStoreError> {
    if raw.is_empty() || raw.len() > 128 {
        return Err(LivePortfolioStoreError::InvalidIdentifier(
            "vault_ref must match OpenAPI VaultRef pattern '^vlt_[a-z0-9][a-z0-9_.-]*$' (max 128 ASCII chars)"
                .to_string(),
        ));
    }
    let Some(rest) = raw.strip_prefix("vlt_") else {
        return Err(LivePortfolioStoreError::InvalidIdentifier(
            "vault_ref must match OpenAPI VaultRef pattern '^vlt_[a-z0-9][a-z0-9_.-]*$'"
                .to_string(),
        ));
    };
    let mut chars = rest.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest_ok =
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if !first_ok || !rest_ok {
        return Err(LivePortfolioStoreError::InvalidIdentifier(
            "vault_ref must match OpenAPI VaultRef pattern '^vlt_[a-z0-9][a-z0-9_.-]*$'"
                .to_string(),
        ));
    }
    Ok(())
}

/// Validates that an opened file descriptor belongs to a single-link regular file
/// (no symlinks, directories, FIFOs, or hard-link aliases). When `optional` is
/// true, an unlinked file (`nlink == 0`) is treated as absent rather than an error.
fn validate_opened_single_link(
    meta: &std::fs::Metadata,
    label: &str,
    optional: bool,
) -> Result<bool, LivePortfolioStoreError> {
    if !meta.file_type().is_file() {
        return Err(LivePortfolioStoreError::Storage(sqlx::Error::Io(
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{label} must be a regular file"),
            ),
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if optional && meta.nlink() == 0 {
            return Ok(false);
        }
        if meta.nlink() != 1 {
            return Err(LivePortfolioStoreError::Storage(sqlx::Error::Io(
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("{label} must be a single-link regular file"),
                ),
            )));
        }
    }
    #[cfg(not(unix))]
    let _ = optional;
    Ok(true)
}

/// Copies `src` to a newly created `0o600` file `dst` using `O_NOFOLLOW | O_CLOEXEC`
/// on both source and destination, enforcing single-link regularity on the opened fd
/// and avoiding `exists()`/`std::fs::copy` symlink-swap TOCTOU windows.
fn copy_single_link_private(
    src: &Path,
    dst: &Path,
    label: &str,
    optional: bool,
) -> Result<bool, LivePortfolioStoreError> {
    // Pre-check metadata without following symlinks so FIFOs/symlinks/dirs are
    // rejected before open(); also pass O_NONBLOCK on Unix so a TOCTOU FIFO swap
    // cannot block while holding OPEN_GATE.
    match std::fs::symlink_metadata(src) {
        Ok(pre_meta) => {
            if !validate_opened_single_link(&pre_meta, label, optional)? {
                return Ok(false);
            }
        }
        Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(LivePortfolioStoreError::Storage(sqlx::Error::Io(error))),
    }

    let mut src_opts = std::fs::OpenOptions::new();
    src_opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        src_opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    }

    let mut src_file = match src_opts.open(src) {
        Ok(file) => file,
        Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(LivePortfolioStoreError::Storage(sqlx::Error::Io(error))),
    };

    let meta = src_file
        .metadata()
        .map_err(|error| LivePortfolioStoreError::Storage(sqlx::Error::Io(error)))?;
    if !validate_opened_single_link(&meta, label, optional)? {
        return Ok(false);
    }

    let mut dst_opts = std::fs::OpenOptions::new();
    dst_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        dst_opts
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }

    let mut dst_file = dst_opts
        .open(dst)
        .map_err(|error| LivePortfolioStoreError::Storage(sqlx::Error::Io(error)))?;
    std::io::copy(&mut src_file, &mut dst_file)
        .map_err(|error| LivePortfolioStoreError::Storage(sqlx::Error::Io(error)))?;
    Ok(true)
}

/// Isolated live-mode portfolio store backed by `terminalq-store`'s `AtomicMutationStore`.
#[derive(Debug, Clone)]
pub struct LivePortfolioStore {
    pool: SqlitePool,
    mutations: AtomicMutationStore,
    room_id: RoomId,
    owner_principal_id: PrincipalId,
}

struct DisposableDir(std::path::PathBuf);

impl DisposableDir {
    /// Creates an exclusive `0o700` temporary directory with an `AlreadyExists`
    /// retry loop so it never reuses or removes a pre-existing directory.
    fn create_private() -> Result<Self, LivePortfolioStoreError> {
        static NEXT_INSPECT_DIR: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);

        let base = std::env::temp_dir();
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);

        for _ in 0..64 {
            let seq = NEXT_INSPECT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let candidate = base.join(format!("terminalq-live-inspect-{pid}-{nanos}-{seq}"));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&candidate) {
                Ok(()) => return Ok(Self(candidate)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(LivePortfolioStoreError::Storage(sqlx::Error::Io(error))),
            }
        }

        Err(LivePortfolioStoreError::Storage(sqlx::Error::Io(
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "failed to create exclusive private inspection directory",
            ),
        )))
    }
}

impl Drop for DisposableDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Inspects an existing SQLite file (plus any `-wal`/`-journal`/`-shm` sidecars)
/// on an exclusive `0o700` disposable copy opened with `O_NOFOLLOW | O_CLOEXEC`
/// and `0o600` file modes before `open_local` touches permissions, sidecars, or
/// migrations, failing closed on synthetic stores or unsafe files without mutating
/// the original files.
async fn reject_existing_synthetic_store_readonly(
    path: &Path,
) -> Result<(), LivePortfolioStoreError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(LivePortfolioStoreError::Storage(sqlx::Error::Io(error))),
    };
    validate_opened_single_link(&meta, "live store path", false)?;
    let inspect_dir = DisposableDir::create_private()?;
    let copy_db = inspect_dir.0.join("inspect.sqlite3");
    copy_single_link_private(path, &copy_db, "live store path", false)?;

    let mut any_sidecar_copied = false;
    for suffix in ["-wal", "-journal", "-shm"] {
        let mut src = path.as_os_str().to_os_string();
        src.push(suffix);
        let mut dst = copy_db.as_os_str().to_os_string();
        dst.push(suffix);
        if copy_single_link_private(Path::new(&src), Path::new(&dst), "live store sidecar", true)? {
            any_sidecar_copied = true;
        }
    }

    if meta.len() == 0 && !any_sidecar_copied {
        return Ok(());
    }

    // Open the disposable copy read-write so SQLite can recover any uncheckpointed
    // WAL frames without ever touching the original database or its sidecars.
    let options = SqliteConnectOptions::new()
        .filename(&copy_db)
        .create_if_missing(false);
    let ro_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;

    let check_result: Result<i64, sqlx::Error> = async {
        let has_rooms_table: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'rooms'",
        )
        .fetch_one(&ro_pool)
        .await?;

        if has_rooms_table > 0 {
            sqlx::query_scalar("SELECT COUNT(*) FROM rooms WHERE id = 'room_night_wire'")
                .fetch_one(&ro_pool)
                .await
        } else {
            Ok(0)
        }
    }
    .await;

    ro_pool.close().await;
    drop(inspect_dir);

    let synthetic_room_count = check_result?;
    if synthetic_room_count > 0 {
        return Err(LivePortfolioStoreError::SyntheticStoreForbidden);
    }
    Ok(())
}

impl LivePortfolioStore {
    /// Opens or creates an isolated live SQLite store at `live_db_path` without
    /// seeding synthetic Night Wire demo data, and provisions the owner-only
    /// live portfolio scope.
    pub async fn open(live_db_path: &Path) -> Result<Self, LivePortfolioStoreError> {
        let owner = PrincipalId::parse(SEED_OWNER_PRINCIPAL_ID)
            .map_err(|e| LivePortfolioStoreError::InvalidIdentifier(e.to_string()))?;
        Self::open_for_owner(live_db_path, owner, "Local Owner").await
    }

    /// Opens or creates an isolated live SQLite store for an explicit human owner.
    pub async fn open_for_owner(
        live_db_path: &Path,
        owner_principal_id: PrincipalId,
        owner_display_name: &str,
    ) -> Result<Self, LivePortfolioStoreError> {
        Self::open_internal(live_db_path, owner_principal_id, owner_display_name, false).await
    }

    /// Opens or creates an isolated live SQLite store for any human owner,
    /// provisioning `room_live_portfolio` for the primary/first owner and a
    /// deterministic owner-scoped `room_live_portfolio_<hash>` room for
    /// additional human owners so every owner's imports live authoritatively
    /// inside `live/store.sqlite3` without mutating another owner's room.
    pub async fn open_owner_scoped(
        live_db_path: &Path,
        owner_principal_id: PrincipalId,
        owner_display_name: &str,
    ) -> Result<Self, LivePortfolioStoreError> {
        Self::open_internal(live_db_path, owner_principal_id, owner_display_name, true).await
    }

    async fn open_internal(
        live_db_path: &Path,
        owner_principal_id: PrincipalId,
        owner_display_name: &str,
        allow_secondary_owner_room: bool,
    ) -> Result<Self, LivePortfolioStoreError> {
        validate_contract_principal_id(&owner_principal_id)?;

        // Serialize concurrent in-process first-open schema initialization and
        // live-room provisioning without touching any files on disk.
        static OPEN_GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        let _open_guard = OPEN_GATE
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;

        // Inspect existing DB on an exclusive private copy before `open_local`
        // touches permissions, WAL sidecars, or seed rows.
        reject_existing_synthetic_store_readonly(live_db_path).await?;

        let default_room_id = RoomId::parse(LIVE_PORTFOLIO_ROOM_ID)
            .map_err(|e| LivePortfolioStoreError::InvalidIdentifier(e.to_string()))?;

        // Never seed synthetic Night Wire room/demo holdings (`seed_night_wire = false`).
        let pool = open_local(live_db_path, false).await?;

        let init_result: Result<(AtomicMutationStore, RoomId), LivePortfolioStoreError> = async {
            // Serialize initial owner check + provisioning in a single BEGIN IMMEDIATE
            // transaction so concurrent first-open calls cannot race on `rooms` PK.
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;

            // Double-check after open in case the DB was raced before open_local.
            let synthetic_room_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM rooms WHERE id = 'room_night_wire'")
                    .fetch_one(&mut *tx)
                    .await?;
            if synthetic_room_count > 0 {
                return Err(LivePortfolioStoreError::SyntheticStoreForbidden);
            }

            // Check whether the default live portfolio room already exists before inserting
            // any principal/room rows so an unauthorized caller never mutates state.
            let existing_owner: Option<String> =
                sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
                    .bind(default_room_id.as_str())
                    .fetch_optional(&mut *tx)
                    .await?;

            let target_room_id = match existing_owner {
                Some(persisted_owner) if persisted_owner == owner_principal_id.as_str() => {
                    default_room_id.clone()
                }
                Some(_) if !allow_secondary_owner_room => {
                    return Err(LivePortfolioStoreError::Unauthorized);
                }
                Some(_) => {
                    let derived = derive_owner_portfolio_room_id(&owner_principal_id)?;
                    let derived_owner: Option<String> =
                        sqlx::query_scalar("SELECT owner_principal_id FROM rooms WHERE id = ?")
                            .bind(derived.as_str())
                            .fetch_optional(&mut *tx)
                            .await?;
                    match derived_owner {
                        Some(persisted) => {
                            if persisted != owner_principal_id.as_str() {
                                return Err(LivePortfolioStoreError::Unauthorized);
                            }
                        }
                        None => {
                            let now_rfc3339 = "2026-01-10T09:00:00Z";
                            sqlx::query(
                                "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
                                 VALUES (?, 'human', ?, ?)",
                            )
                            .bind(owner_principal_id.as_str())
                            .bind(owner_display_name)
                            .bind(now_rfc3339)
                            .execute(&mut *tx)
                            .await?;

                            sqlx::query(
                                "INSERT INTO rooms (id, owner_principal_id, title, created_at) \
                                 VALUES (?, ?, 'Live Portfolio Store', ?)",
                            )
                            .bind(derived.as_str())
                            .bind(owner_principal_id.as_str())
                            .bind(now_rfc3339)
                            .execute(&mut *tx)
                            .await?;
                        }
                    }
                    derived
                }
                None => {
                    // Provision the human owner principal and owner-only live portfolio room
                    // (zero bot members; SQLite triggers enforce owner is human).
                    let now_rfc3339 = "2026-01-10T09:00:00Z";
                    sqlx::query(
                        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
                         VALUES (?, 'human', ?, ?)",
                    )
                    .bind(owner_principal_id.as_str())
                    .bind(owner_display_name)
                    .bind(now_rfc3339)
                    .execute(&mut *tx)
                    .await?;

                    // Replace seeded synthetic display name with the live owner display name
                    // only for the pre-seeded default owner principal.
                    if owner_principal_id.as_str() == SEED_OWNER_PRINCIPAL_ID {
                        sqlx::query(
                            "UPDATE principals SET display_name = ? \
                             WHERE id = ? AND display_name = ?",
                        )
                        .bind(owner_display_name)
                        .bind(owner_principal_id.as_str())
                        .bind(SEED_OWNER_DISPLAY_NAME)
                        .execute(&mut *tx)
                        .await?;
                    }

                    sqlx::query(
                        "INSERT INTO rooms (id, owner_principal_id, title, created_at) \
                         VALUES (?, ?, 'Live Portfolio Store', ?)",
                    )
                    .bind(default_room_id.as_str())
                    .bind(owner_principal_id.as_str())
                    .bind(now_rfc3339)
                    .execute(&mut *tx)
                    .await?;
                    default_room_id.clone()
                }
            };
            tx.commit().await?;

            let mutations = AtomicMutationStore::new(pool.clone());
            mutations.initialize().await?;
            Ok((mutations, target_room_id))
        }
        .await;

        let (mutations, room_id) = match init_result {
            Ok(pair) => pair,
            Err(error) => {
                pool.close().await;
                return Err(error);
            }
        };

        Ok(Self {
            pool,
            mutations,
            room_id,
            owner_principal_id,
        })
    }

    /// Returns the underlying SQLite connection pool for co-located metadata operations
    /// (such as `ServiceBindingStore` inside the same `live/store.sqlite3` database).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Returns the current committed revision of this owner's live portfolio room (`0` before first import).
    pub async fn current_room_revision(&self) -> Result<u64, LivePortfolioStoreError> {
        let rev: Option<i64> =
            sqlx::query_scalar("SELECT revision FROM room_mutation_heads WHERE room_id = ?")
                .bind(self.room_id.as_str())
                .fetch_optional(&self.pool)
                .await?;
        Ok(rev.and_then(|v| u64::try_from(v).ok()).unwrap_or(0))
    }

    /// Checks whether `idempotency_key` has already been committed for `owner`
    /// under `LIVE_PORTFOLIO_OPERATION`.
    ///
    /// - Returns `Ok(None)` if unused.
    /// - Returns `Ok(Some(record))` if committed with a matching `request_fingerprint`.
    /// - Returns `Err(LivePortfolioStoreError::ImportConflict)` if committed with
    ///   a different `request_fingerprint`.
    pub async fn lookup_idempotency(
        &self,
        owner_principal_id: &PrincipalId,
        idempotency_key: &IdempotencyKey,
        request_fingerprint: &RequestFingerprint,
    ) -> Result<Option<PersistedPortfolioImportRecord>, LivePortfolioStoreError> {
        let row: Option<(Vec<u8>, String)> = sqlx::query_as(
            "SELECT request_fingerprint, resource_id \
             FROM idempotency_records \
             WHERE principal_id = ? AND operation = ? AND idempotency_key = ?",
        )
        .bind(owner_principal_id.as_str())
        .bind(LIVE_PORTFOLIO_OPERATION)
        .bind(idempotency_key.as_str())
        .fetch_optional(&self.pool)
        .await?;

        let Some((stored_fp, resource_id)) = row else {
            return Ok(None);
        };
        if stored_fp.as_slice() != request_fingerprint.as_bytes().as_slice() {
            return Err(LivePortfolioStoreError::ImportConflict {
                idempotency_key: idempotency_key.as_str().to_string(),
            });
        }
        let state_json: Option<String> =
            sqlx::query_scalar("SELECT state_json FROM resource_states WHERE resource_id = ?")
                .bind(&resource_id)
                .fetch_optional(&self.pool)
                .await?;
        let Some(json_text) = state_json else {
            return Err(LivePortfolioStoreError::CorruptState(
                "idempotent portfolio import resource state is missing".to_string(),
            ));
        };
        let record: PersistedPortfolioImportRecord = serde_json::from_str(&json_text)
            .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;
        Ok(Some(record))
    }

    /// Returns a reference to the underlying `AtomicMutationStore`.
    pub const fn mutations(&self) -> &AtomicMutationStore {
        &self.mutations
    }

    /// Returns the live portfolio room identifier.
    pub const fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    /// Returns the human owner principal identifier.
    pub const fn owner_principal_id(&self) -> &PrincipalId {
        &self.owner_principal_id
    }

    /// Atomically persists a validated portfolio book via `AtomicMutationStore`,
    /// enforcing principal-scoped `idempotency_key` replay and conflict detection.
    pub async fn import_book(
        &self,
        request: ImportPortfolioRequest,
    ) -> Result<PortfolioImportReceipt, LivePortfolioStoreError> {
        let receipt = self
            .import_book_with_options(request, PortfolioImportOptions::default())
            .await?;
        Ok(PortfolioImportReceipt {
            import_id: receipt.import_id,
            room_revision: receipt.room_revision,
            entity_revision: receipt.entity_revision,
            replayed: receipt.replayed,
            record: receipt.record.import,
        })
    }

    /// Atomically persists a validated portfolio book with optional API metadata
    /// and optimistic concurrency guards in one `BEGIN IMMEDIATE` transaction
    /// inside `live/store.sqlite3` (`TQ-105`).
    pub async fn import_book_with_options(
        &self,
        mut request: ImportPortfolioRequest,
        options: PortfolioImportOptions,
    ) -> Result<PortfolioImportReceiptWithMeta, LivePortfolioStoreError> {
        if let Some(ref vault_ref) = request.vault_ref {
            validate_vault_ref(vault_ref)?;
        }
        let validated_vault_ref = request.vault_ref;

        let occurred_at = request.imported_at.format("%Y-%m-%dT%H:%M:%SZ").to_string();

        // Always refresh nested watchlist digest and recompute the canonical book
        // digest over all semantic fields instead of trusting caller-supplied hashes.
        if let Some(wl) = request.book.watchlist.as_mut() {
            wl.content_sha256 = wl.recompute_content_sha256();
        }
        let canonical_book_sha256 = request.book.recompute_content_sha256();
        let legacy_v2_book_sha256 =
            if options.request_fingerprint_override.is_some() || request.book.has_fx_provenance() {
                None
            } else {
                Some(request.book.recompute_content_sha256_v2())
            };
        request.book.content_sha256 = canonical_book_sha256.clone();

        // Semantic request fingerprint excludes wall-clock timestamps so transport
        // retries with the same key and book replay cleanly, while conflicting
        // books or options under the same key fail closed with ImportConflict (409).
        let request_fingerprint = match options.request_fingerprint_override {
            Some(fp) => fp,
            None => {
                let fingerprint_payload = serde_json::json!({
                    "operation": LIVE_PORTFOLIO_OPERATION,
                    "owner_principal_id": request.owner_principal_id.as_str(),
                    "room_id": self.room_id.as_str(),
                    "source_format": request.source_format,
                    "book_sha256": canonical_book_sha256,
                    "vault_ref": validated_vault_ref,
                });
                let fingerprint_bytes = serde_json::to_vec(&fingerprint_payload)
                    .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;
                RequestFingerprint::from_bytes(&fingerprint_bytes)
            }
        };

        // Derive deterministic contract-valid resource and event identifiers from
        // principal + idempotency key + canonical content digest.
        let mut id_hasher = Sha256::new();
        id_hasher.update(request.owner_principal_id.as_str().as_bytes());
        id_hasher.update(b"|");
        id_hasher.update(request.idempotency_key.as_str().as_bytes());
        id_hasher.update(b"|");
        id_hasher.update(canonical_book_sha256.as_bytes());
        let id_hex = hex_lower(&id_hasher.finalize());
        let short_hex = &id_hex[..16];

        let import_id = options
            .import_id_override
            .unwrap_or_else(|| format!("book_live_{short_hex}"));
        let resource_id = ResourceId::parse(&import_id)
            .map_err(|e| LivePortfolioStoreError::InvalidIdentifier(e.to_string()))?;
        let event_id_str = options
            .event_id_override
            .unwrap_or_else(|| format!("evt_live_book_{short_hex}"));
        let event_id = EventId::parse(event_id_str)
            .map_err(|e| LivePortfolioStoreError::InvalidIdentifier(e.to_string()))?;

        let binding_id = options
            .provider_binding_id
            .unwrap_or_else(|| format!("svc_live_portfolio_{short_hex}"));
        let mut record = PersistedPortfolioImportRecord {
            import: PersistedPortfolioImport {
                kind: LIVE_PORTFOLIO_RESOURCE_KIND.to_string(),
                import_id: import_id.clone(),
                // Replaced inside the serialized `BEGIN IMMEDIATE` transaction via
                // `final_room_revision_json_pointer: Some("/room_revision")`.
                room_revision: 0,
                owner_principal_id: request.owner_principal_id.as_str().to_string(),
                source_format: request.source_format,
                imported_at: occurred_at.clone(),
                service_binding: PortfolioServiceBinding {
                    binding_id,
                    owner_principal_id: request.owner_principal_id.as_str().to_string(),
                    access_mode: BindingAccessMode::ReadOnly,
                    automatic_bot_access: false,
                    automatic_room_access: false,
                    vault_ref: validated_vault_ref.clone(),
                },
                book: request.book,
            },
            account_label: options.account_label,
            single_name_cap_pct: options.single_name_cap_pct,
            warnings: options.warnings,
            holding_asset_class_overrides: options.holding_asset_class_overrides,
        };

        let state_json = serde_json::to_string(&record)
            .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;

        let event_payload = serde_json::json!({
            "artifact_id": resource_id.as_str(),
            "artifact_kind": "book",
            "revision": 1u64,
            "version": 1u64,
            "status": "current",
        })
        .to_string();
        let event = NewEvent::new(event_id, "artifact.published", event_payload, &occurred_at)?;

        let mutation = CreateResourceMutation {
            actor_principal_id: request.owner_principal_id.clone(),
            operation: LIVE_PORTFOLIO_OPERATION.to_string(),
            idempotency_key: request.idempotency_key.clone(),
            request_fingerprint,
            room_id: self.room_id.clone(),
            resource_id,
            expected_room_revision: options.expected_room_revision,
            unmatchable_expected_room_revision: options.unmatchable_expected_room_revision,
            final_room_revision_json_pointer: Some("/room_revision".to_string()),
            state_json,
            occurred_at,
            events: vec![event],
        };

        let outcome = match self.mutations.create_resource(mutation.clone()).await {
            Ok(outcome) => outcome,
            Err(MutationError::IdempotencyConflict) => {
                // Backwards-compatible historical v2 digest replay check: if an existing
                // pre-T908 record was committed under `terminalq-live-book-v2`, allow
                // an exact unchanged retry to replay cleanly while preventing any new
                // write via `unmatchable_expected_room_revision`.
                let mut replayed_legacy = None;
                if let Some(ref v2_sha256) = legacy_v2_book_sha256 {
                    let v2_payload = serde_json::json!({
                        "operation": LIVE_PORTFOLIO_OPERATION,
                        "owner_principal_id": request.owner_principal_id.as_str(),
                        "room_id": self.room_id.as_str(),
                        "source_format": request.source_format,
                        "book_sha256": v2_sha256,
                        "vault_ref": validated_vault_ref,
                    });
                    let v2_bytes = serde_json::to_vec(&v2_payload)
                        .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;
                    let mut v2_probe = mutation;
                    v2_probe.request_fingerprint = RequestFingerprint::from_bytes(&v2_bytes);
                    v2_probe.unmatchable_expected_room_revision = Some(u64::MAX);
                    if let Ok(legacy_outcome) = self.mutations.create_resource(v2_probe).await {
                        if legacy_outcome.replayed() {
                            replayed_legacy = Some(legacy_outcome);
                        }
                    }
                }
                match replayed_legacy {
                    Some(outcome) => outcome,
                    None => {
                        return Err(LivePortfolioStoreError::ImportConflict {
                            idempotency_key: request.idempotency_key.as_str().to_string(),
                        });
                    }
                }
            }
            Err(MutationError::StaleRevision { expected, actual }) => {
                return Err(LivePortfolioStoreError::StaleRevision {
                    expected: expected.get(),
                    actual: actual.get(),
                });
            }
            Err(MutationError::StaleRevisionAboveRange { expected, actual }) => {
                return Err(LivePortfolioStoreError::StaleRevision {
                    expected,
                    actual: actual.get(),
                });
            }
            Err(MutationError::ActorNotRoomMember) => {
                return Err(LivePortfolioStoreError::Unauthorized);
            }
            Err(other) => return Err(LivePortfolioStoreError::Mutation(other)),
        };

        let receipt = outcome.receipt();
        let committed_record = if outcome.replayed() {
            let state = self
                .mutations
                .resource_state(receipt.resource_id())
                .await?
                .ok_or_else(|| {
                    LivePortfolioStoreError::CorruptState(
                        "replayed import resource state is missing".to_string(),
                    )
                })?;
            serde_json::from_str::<PersistedPortfolioImportRecord>(state.state_json())
                .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?
        } else {
            record.import.room_revision = receipt.room_revision().get();
            record
        };

        Ok(PortfolioImportReceiptWithMeta {
            import_id: receipt.resource_id().as_str().to_string(),
            room_revision: receipt.room_revision().get(),
            entity_revision: receipt.entity_revision().get(),
            replayed: outcome.replayed(),
            record: committed_record,
        })
    }

    /// Queries the most recently committed live portfolio book for an authorized actor,
    /// ordered strictly by monotonic committed `room_revision`.
    ///
    /// Returns [`LiveBookQueryState::Unconfigured`] when no local book has been
    /// imported; never reads any synthetic database or substitutes demo holdings.
    pub async fn latest_import(
        &self,
        actor_principal_id: &PrincipalId,
    ) -> Result<LiveBookQueryState, LivePortfolioStoreError> {
        let snapshot = match self
            .mutations
            .authorized_room_snapshot(&self.room_id, actor_principal_id)
            .await
        {
            Ok(snapshot) => snapshot,
            Err(MutationError::ActorNotRoomMember) => {
                return Err(LivePortfolioStoreError::Unauthorized);
            }
            Err(other) => return Err(LivePortfolioStoreError::Mutation(other)),
        };

        let mut best: Option<(u64, &str)> = None;
        for resource in snapshot.resources() {
            let probe: KindProbe<'_> = serde_json::from_str(resource.state_json())
                .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;
            if probe.kind.as_deref() != Some(LIVE_PORTFOLIO_RESOURCE_KIND) {
                continue;
            }
            let room_rev = probe.room_revision.ok_or_else(|| {
                LivePortfolioStoreError::CorruptState(
                    "persisted live portfolio import is missing room_revision".to_string(),
                )
            })?;

            if best.is_none_or(|(best_rev, _)| room_rev > best_rev) {
                best = Some((room_rev, resource.state_json()));
            }
        }

        match best {
            None => Ok(LiveBookQueryState::Unconfigured {
                message: "No local portfolio book has been imported into the live store."
                    .to_string(),
            }),
            Some((_, state_json)) => {
                let latest: PersistedPortfolioImport = serde_json::from_str(state_json)
                    .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;
                Ok(LiveBookQueryState::Configured {
                    room_revision: snapshot.metadata().revision().get(),
                    latest: Box::new(latest),
                })
            }
        }
    }

    /// Returns the latest imported live portfolio book or fails closed with
    /// [`LivePortfolioStoreError::Unconfigured`].
    pub async fn require_latest_import(
        &self,
        actor_principal_id: &PrincipalId,
    ) -> Result<PersistedPortfolioImport, LivePortfolioStoreError> {
        match self.latest_import(actor_principal_id).await? {
            LiveBookQueryState::Unconfigured { .. } => Err(LivePortfolioStoreError::Unconfigured),
            LiveBookQueryState::Configured { latest, .. } => Ok(*latest),
        }
    }

    /// Closes the underlying SQLite connection pool cleanly.
    pub async fn close(self) {
        self.pool.close().await;
    }

    /// Authoritatively reads the most recently committed live portfolio import
    /// for `owner_principal_id` (optionally filtered by `provider_binding_id`)
    /// directly from `live_db_path` without creating or mutating any files.
    ///
    /// Returns `Ok(None)` when the database does not exist or contains no
    /// matching imports; fails closed with [`LivePortfolioStoreError::SyntheticStoreForbidden`]
    /// if `live_db_path` points to a synthetic Night Wire store.
    pub async fn read_latest_for_owner_readonly(
        live_db_path: &Path,
        owner_principal_id: &str,
        provider_binding_id: Option<&str>,
    ) -> Result<Option<PersistedPortfolioImportRecord>, LivePortfolioStoreError> {
        let Some(pool) = open_readonly_non_synthetic_pool(live_db_path).await? else {
            return Ok(None);
        };
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT state_json FROM resource_states \
             WHERE room_id = ? OR room_id LIKE ?",
        )
        .bind(LIVE_PORTFOLIO_ROOM_ID)
        .bind(format!("{LIVE_PORTFOLIO_ROOM_ID}_%"))
        .fetch_all(&pool)
        .await?;
        pool.close().await;

        let mut best: Option<PersistedPortfolioImportRecord> = None;
        for state_json in rows {
            let probe: KindProbe<'_> = match serde_json::from_str(&state_json) {
                Ok(p) => p,
                Err(_) => continue,
            };
            if probe.kind.as_deref() != Some(LIVE_PORTFOLIO_RESOURCE_KIND) {
                continue;
            }
            let record: PersistedPortfolioImportRecord = serde_json::from_str(&state_json)
                .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;
            if record.import.owner_principal_id != owner_principal_id {
                continue;
            }
            if let Some(binding_filter) = provider_binding_id {
                if record.import.service_binding.binding_id != binding_filter {
                    continue;
                }
            }
            let is_newer = match &best {
                None => true,
                Some(current) => {
                    record.import.room_revision > current.import.room_revision
                        || (record.import.room_revision == current.import.room_revision
                            && record.import.imported_at > current.import.imported_at)
                }
            };
            if is_newer {
                best = Some(record);
            }
        }
        Ok(best)
    }

    /// Authoritatively reads the most recently committed live portfolio import
    /// across all human owners directly from `live_db_path` without creating or
    /// mutating any files (used for unauthenticated `Health.live_providers`).
    pub async fn read_any_latest_readonly(
        live_db_path: &Path,
    ) -> Result<Option<PersistedPortfolioImportRecord>, LivePortfolioStoreError> {
        let Some(pool) = open_readonly_non_synthetic_pool(live_db_path).await? else {
            return Ok(None);
        };
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT state_json FROM resource_states \
             WHERE room_id = ? OR room_id LIKE ?",
        )
        .bind(LIVE_PORTFOLIO_ROOM_ID)
        .bind(format!("{LIVE_PORTFOLIO_ROOM_ID}_%"))
        .fetch_all(&pool)
        .await?;
        pool.close().await;

        let mut best: Option<PersistedPortfolioImportRecord> = None;
        for state_json in rows {
            let probe: KindProbe<'_> = match serde_json::from_str(&state_json) {
                Ok(p) => p,
                Err(_) => continue,
            };
            if probe.kind.as_deref() != Some(LIVE_PORTFOLIO_RESOURCE_KIND) {
                continue;
            }
            let record: PersistedPortfolioImportRecord = serde_json::from_str(&state_json)
                .map_err(|e| LivePortfolioStoreError::CorruptState(e.to_string()))?;
            let is_newer = match &best {
                None => true,
                Some(current) => {
                    record.import.imported_at > current.import.imported_at
                        || (record.import.imported_at == current.import.imported_at
                            && record.import.room_revision > current.import.room_revision)
                }
            };
            if is_newer {
                best = Some(record);
            }
        }
        Ok(best)
    }

    /// Returns `true` if `owner_principal_id` owns at least one committed live
    /// portfolio import in `live_db_path`.
    pub async fn owner_has_import_readonly(
        live_db_path: &Path,
        owner_principal_id: &str,
    ) -> Result<bool, LivePortfolioStoreError> {
        Ok(
            Self::read_latest_for_owner_readonly(live_db_path, owner_principal_id, None)
                .await?
                .is_some(),
        )
    }
}

fn derive_owner_portfolio_room_id(
    owner_principal_id: &PrincipalId,
) -> Result<RoomId, LivePortfolioStoreError> {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq-live-portfolio-room-v1|");
    hasher.update(owner_principal_id.as_str().as_bytes());
    let hex = hex_lower(&hasher.finalize());
    RoomId::parse(format!("{LIVE_PORTFOLIO_ROOM_ID}_{}", &hex[..12]))
        .map_err(|e| LivePortfolioStoreError::InvalidIdentifier(e.to_string()))
}

async fn open_readonly_non_synthetic_pool(
    live_db_path: &Path,
) -> Result<Option<SqlitePool>, LivePortfolioStoreError> {
    let meta = match std::fs::symlink_metadata(live_db_path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(LivePortfolioStoreError::Storage(sqlx::Error::Io(error))),
    };
    validate_opened_single_link(&meta, "live store path", false)?;
    if meta.len() == 0 {
        return Ok(None);
    }
    let options = SqliteConnectOptions::new()
        .filename(live_db_path)
        .create_if_missing(false)
        .read_only(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;

    let has_rooms: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'rooms'",
    )
    .fetch_one(&pool)
    .await?;
    if has_rooms > 0 {
        let synthetic_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM rooms WHERE id = 'room_night_wire'")
                .fetch_one(&pool)
                .await?;
        if synthetic_count > 0 {
            pool.close().await;
            return Err(LivePortfolioStoreError::SyntheticStoreForbidden);
        }
    }

    let has_resource_states: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'resource_states'",
    )
    .fetch_one(&pool)
    .await?;
    if has_resource_states == 0 {
        pool.close().await;
        return Ok(None);
    }

    Ok(Some(pool))
}
