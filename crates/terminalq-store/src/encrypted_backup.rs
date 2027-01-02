//! Consistent encrypted backups (`XChaCha20Poly1305` + `HKDF-SHA256`),
//! tamper verification, 14-day rolling retention pruning and fail-closed
//! journal-reconciled restoration (`terminalq-04-memory-services:T411`).
//!
//! Enforces R017, R018, R020 and D004/D005/D008/D010:
//! - Captures consistent SQLite WAL state via read-only `VACUUM INTO` without
//!   mutating the live source store.
//! - Excludes temporary rooms (`room_kind = 'temporary'`) and OS-stored
//!   credentials from backup snapshots, compacts away freed pages via `VACUUM`
//!   and asserts zero credential canary markers before encryption.
//! - Encrypts snapshots using the audited pure-Rust `chacha20poly1305`
//!   (`XChaCha20Poly1305`) AEAD cipher with per-archive 32-byte random salt,
//!   24-byte random nonce and `HKDF-SHA256` key derivation, authenticating the
//!   entire archive header as AEAD associated data (AAD).
//! - Rejects any tampered, truncated, trailing-byte, wrong-key or insecurely
//!   permissioned archive during verification.
//! - Enforces 14-day rolling retention pruning (`prune_encrypted_backups`).
//! - Restores strictly into a private `0700` staging workspace, validates
//!   schema migration compatibility (`STORE_SCHEMA_VERSION`), reconciles the
//!   staged store against the independent `0600` `privacy-journal.sqlite3`
//!   before activation, verifies zero resurrection of forgotten memories,
//!   expired temporary rooms, revoked service bindings or revoked grants, and
//!   fails closed if a present, integrity-valid current journal is absent.

#![forbid(unsafe_code)]

use crate::STORE_SCHEMA_VERSION;
use crate::deletion_journal::{
    DEFAULT_BACKUP_RETENTION_DAYS, DeletionCoordinator, DeletionJournalError,
    JournalIntegrityReport, JournalTargetKind, PRIVACY_JOURNAL_FILENAME, PRIVACY_JOURNAL_FORMAT,
    PRIVACY_JOURNAL_SCHEMA_VERSION, PrivacyJournal, ReconciliationReport, compute_grant_digest,
    compute_resource_digest,
};
use crate::migrations::{MigrationError, inspect, migrate};
use crate::provision::lock_store_path;
use crate::startup::{StoreOwnershipError, acquire_local_ownership};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use terminalq_domain::policy::PolicyMode;
use zeroize::Zeroizing;

/// File extension used for TerminalQ encrypted backup archives.
pub const ENCRYPTED_BACKUP_EXTENSION: &str = "tqbak";

/// Canonical header format identifier.
pub const ENCRYPTED_BACKUP_FORMAT: &str = "terminalq-encrypted-backup-v1";

/// Canonical AEAD algorithm identifier stored in the authenticated header.
pub const ENCRYPTED_BACKUP_AEAD: &str = "xchacha20poly1305";

/// Canonical KDF identifier stored in the authenticated header.
pub const ENCRYPTED_BACKUP_KDF: &str = "hkdf-sha256";

/// Maximum verified restore duration SLA in milliseconds (`<= 10m`, R017/D008).
pub const MAX_RESTORE_SLA_MS: u64 = 600_000;

/// Minimum allowed master key length in bytes (128 bits).
pub const MIN_MASTER_KEY_BYTES: usize = 16;

/// Maximum allowed master key length in bytes.
pub const MAX_MASTER_KEY_BYTES: usize = 4_096;

/// Maximum header JSON size in bytes (bounds allocation before authentication).
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// Maximum encrypted archive size loaded into memory (512 MiB).
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// 8-byte file magic: `TQBK` + format version `1` (u16 BE) + reserved `0` (u16 BE).
const ARCHIVE_MAGIC: [u8; 8] = *b"TQBK\x00\x01\x00\x00";

/// Length of the fixed prefix (`ARCHIVE_MAGIC` + 4-byte BE header length).
const ARCHIVE_PREFIX_LEN: usize = 12;

/// Poly1305 authentication tag length in bytes.
const AEAD_TAG_LEN: usize = 16;

/// Per-archive HKDF-SHA256 salt length in bytes.
const SALT_LEN: usize = 32;

/// `XChaCha20Poly1305` nonce length in bytes (192 bits).
const NONCE_LEN: usize = 24;

/// Domain separation label for HKDF-SHA256 key expansion.
const HKDF_INFO: &[u8] = b"terminalq:encrypted-backup:v1:xchacha20poly1305";

const EXPIRED_ROOM_TITLE_PLACEHOLDER: &str = "[expired]";
const BACKUP_EXCLUDED_ROOM_REASON: &str = "temporary_room_excluded_from_backup";
const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const SQLITE_SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Built-in credential canary markers that must never appear in backups.
const BUILTIN_CREDENTIAL_CANARY_MARKERS: [&str; 6] = [
    "synth_fictional_",
    "BEGIN PRIVATE KEY",
    "BEGIN RSA PRIVATE KEY",
    "BEGIN EC PRIVATE KEY",
    "BEGIN OPENSSH PRIVATE KEY",
    "BEGIN PGP PRIVATE KEY BLOCK",
];

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

// ============================================================================
// Master key container (zeroized on drop, never serialized or printed)
// ============================================================================

/// Zeroized master key material supplied via `CredentialBroker`, `stdin` or fd.
///
/// Never implements `Serialize`, and always renders `[REDACTED]` for `Debug`
/// and `Display`.
#[derive(Clone)]
pub struct BackupMasterKey {
    bytes: Zeroizing<Vec<u8>>,
}

impl BackupMasterKey {
    /// Constructs a master key from raw bytes (`16..=4096` bytes, non-all-zero).
    pub fn from_bytes(raw: impl Into<Vec<u8>>) -> Result<Self, EncryptedBackupError> {
        let bytes = Zeroizing::new(raw.into());
        validate_key_bytes(&bytes)?;
        Ok(Self { bytes })
    }

    /// Constructs a master key from UTF-8 key material read from stdin, fd or
    /// the credential broker (strips trailing `\r`/`\n`, rejects NUL bytes).
    pub fn from_utf8_material(raw: impl Into<String>) -> Result<Self, EncryptedBackupError> {
        let mut raw = Zeroizing::new(raw.into());
        while raw.ends_with('\n') || raw.ends_with('\r') {
            raw.pop();
        }
        let bytes = Zeroizing::new(raw.as_bytes().to_vec());
        if bytes.contains(&0) {
            return Err(EncryptedBackupError::InvalidKeyMaterial(
                "backup key material must not contain NUL bytes",
            ));
        }
        validate_key_bytes(&bytes)?;
        Ok(Self { bytes })
    }

    /// Exposes the raw key slice strictly at the HKDF boundary.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns the byte length of the master key material.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Always false for a validated [`BackupMasterKey`].
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

fn validate_key_bytes(bytes: &[u8]) -> Result<(), EncryptedBackupError> {
    if bytes.len() < MIN_MASTER_KEY_BYTES {
        return Err(EncryptedBackupError::InvalidKeyMaterial(
            "backup master key must be at least 16 bytes",
        ));
    }
    if bytes.len() > MAX_MASTER_KEY_BYTES {
        return Err(EncryptedBackupError::InvalidKeyMaterial(
            "backup master key exceeds maximum 4096 bytes",
        ));
    }
    if bytes.iter().all(|&b| b == 0) {
        return Err(EncryptedBackupError::InvalidKeyMaterial(
            "backup master key must not be all zeros",
        ));
    }
    Ok(())
}

impl fmt::Debug for BackupMasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for BackupMasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

// ============================================================================
// Errors
// ============================================================================

/// Structured fail-closed error type for encrypted backup and restore.
#[derive(Debug)]
pub enum EncryptedBackupError {
    InvalidKeyMaterial(&'static str),
    InvalidRetentionDays(u32),
    UnsafePath(String),
    InsecurePermissions(String),
    MalformedArchive(String),
    AuthenticationFailed,
    IntegrityMismatch(String),
    ModeMismatch { expected: String, found: String },
    CredentialLeakDetected(String),
    TemporaryRoomLeakDetected(String),
    MissingPrivacyJournal(PathBuf),
    UntrustworthyPrivacyJournal(String),
    ResurrectionDetected(String),
    StoreLocked(String),
    Schema(MigrationError),
    Journal(DeletionJournalError),
    Sqlite(sqlx::Error),
    Io(io::Error),
}

impl fmt::Display for EncryptedBackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKeyMaterial(detail) => write!(f, "invalid backup key material: {detail}"),
            Self::InvalidRetentionDays(days) => write!(
                f,
                "invalid backup retention window {days} days; must be between 1 and {DEFAULT_BACKUP_RETENTION_DAYS} days"
            ),
            Self::UnsafePath(detail) => write!(f, "unsafe backup path: {detail}"),
            Self::InsecurePermissions(detail) => {
                write!(f, "insecure file permissions: {detail}")
            }
            Self::MalformedArchive(detail) => write!(f, "malformed encrypted backup: {detail}"),
            Self::AuthenticationFailed => f.write_str(
                "encrypted backup authentication failed: archive was tampered with or key is incorrect",
            ),
            Self::IntegrityMismatch(detail) => {
                write!(f, "encrypted backup integrity check failed: {detail}")
            }
            Self::ModeMismatch { expected, found } => write!(
                f,
                "backup mode mismatch: expected {expected:?} but archive belongs to {found:?}"
            ),
            Self::CredentialLeakDetected(detail) => {
                write!(f, "credential isolation check failed: {detail}")
            }
            Self::TemporaryRoomLeakDetected(detail) => {
                write!(f, "temporary-room exclusion check failed: {detail}")
            }
            Self::MissingPrivacyJournal(path) => write!(
                f,
                "restore refused fail-closed: required independent privacy journal is missing at {}",
                path.display()
            ),
            Self::UntrustworthyPrivacyJournal(detail) => write!(
                f,
                "restore refused fail-closed: independent privacy journal failed verification: {detail}"
            ),
            Self::ResurrectionDetected(detail) => write!(
                f,
                "restore aborted fail-closed: tombstoned or revoked state attempted to resurrect: {detail}"
            ),
            Self::StoreLocked(detail) => write!(f, "target store is locked: {detail}"),
            Self::Schema(err) => write!(f, "store schema compatibility error: {err}"),
            Self::Journal(err) => write!(f, "privacy journal error: {err}"),
            Self::Sqlite(err) => write!(f, "SQLite operation failed: {err}"),
            Self::Io(err) => write!(f, "filesystem I/O error: {err}"),
        }
    }
}

impl std::error::Error for EncryptedBackupError {}

impl From<io::Error> for EncryptedBackupError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<sqlx::Error> for EncryptedBackupError {
    fn from(value: sqlx::Error) -> Self {
        Self::Sqlite(value)
    }
}

impl From<MigrationError> for EncryptedBackupError {
    fn from(value: MigrationError) -> Self {
        Self::Schema(value)
    }
}

impl From<DeletionJournalError> for EncryptedBackupError {
    fn from(value: DeletionJournalError) -> Self {
        Self::Journal(value)
    }
}

// ============================================================================
// Wire / receipt types (strictly credential-free)
// ============================================================================

/// Authenticated metadata header stored in every `.tqbak` archive and bound as
/// AEAD associated data (AAD).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedBackupHeader {
    pub format: String,
    pub aead: String,
    pub kdf: String,
    pub backup_id: String,
    pub mode: String,
    pub schema_version: u32,
    pub created_at: String,
    pub retention_days: u32,
    pub expires_at: String,
    pub salt_hex: String,
    pub nonce_hex: String,
    pub plaintext_bytes: u64,
    pub plaintext_sha256: String,
    pub excluded_temporary_rooms: u64,
}

/// Request parameters for creating an encrypted backup.
#[derive(Debug, Clone)]
pub struct CreateEncryptedBackupRequest {
    pub source_store: PathBuf,
    pub destination: PathBuf,
    pub mode: PolicyMode,
    pub retention_days: u32,
    pub created_at: DateTime<Utc>,
    pub canary_markers: Vec<String>,
}

/// Redacted receipt returned by [`create_encrypted_backup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedBackupReceipt {
    pub backup_id: String,
    pub path: PathBuf,
    pub mode: String,
    pub aead: String,
    pub kdf: String,
    pub schema_version: u32,
    pub created_at: String,
    pub retention_days: u32,
    pub expires_at: String,
    pub archive_bytes: u64,
    pub archive_sha256: String,
    pub plaintext_bytes: u64,
    pub plaintext_sha256: String,
    pub excluded_temporary_rooms: u64,
    pub verified: bool,
}

/// Redacted receipt returned by [`verify_encrypted_backup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedBackupVerificationReceipt {
    pub backup_id: String,
    pub path: PathBuf,
    pub mode: String,
    pub aead: String,
    pub kdf: String,
    pub schema_version: u32,
    pub created_at: String,
    pub retention_days: u32,
    pub expires_at: String,
    pub archive_bytes: u64,
    pub archive_sha256: String,
    pub plaintext_bytes: u64,
    pub plaintext_sha256: String,
    pub excluded_temporary_rooms: u64,
    pub sqlite_integrity_ok: bool,
    pub temporary_rooms_excluded_ok: bool,
    pub credential_canary_free: bool,
}

/// One archive entry reported by [`prune_encrypted_backups`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrunedArchiveRecord {
    pub backup_id: String,
    pub path: PathBuf,
    pub created_at: String,
    pub expires_at: String,
}

/// Result of enforcing rolling retention pruning on a backup directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupPruneReport {
    pub directory: PathBuf,
    pub retention_days: u32,
    pub evaluated_at: String,
    pub pruned_count: u64,
    pub retained_count: u64,
    pub pruned: Vec<PrunedArchiveRecord>,
    pub retained: Vec<PrunedArchiveRecord>,
}

/// Request parameters for journal-reconciled encrypted backup restoration.
#[derive(Debug, Clone)]
pub struct RestoreEncryptedBackupRequest {
    pub backup_path: PathBuf,
    pub target_store_path: PathBuf,
    pub journal_path: PathBuf,
    pub mode: PolicyMode,
    pub now: DateTime<Utc>,
    pub canary_markers: Vec<String>,
}

/// Summary of reconciliation work performed before activating a restored store.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReconciliationSummary {
    pub journal_entries_checked: u64,
    pub journal_head_seq: u64,
    pub journal_head_hash: String,
    pub memories_scrubbed: u64,
    pub temporary_rooms_purged: u64,
    pub service_bindings_revoked: u64,
    pub bot_grants_revoked: u64,
    pub room_grants_revoked: u64,
    pub disclosures_invalidated: u64,
    pub brief_citations_redacted: u64,
    pub replay_events_scrubbed: u64,
    pub owner_epochs_advanced: u64,
}

/// Redacted receipt returned by [`restore_encrypted_backup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedRestoreReceipt {
    pub backup_id: String,
    pub mode: String,
    pub target_store_path: PathBuf,
    pub journal_path: PathBuf,
    pub source_schema_version: u32,
    pub restored_schema_version: u32,
    pub applied_migrations: Vec<u32>,
    pub preserved_owner_principals: Vec<String>,
    pub preserved_room_count: u64,
    pub restored_sha256: String,
    pub restored_bytes: u64,
    pub recovery_backup_path: Option<PathBuf>,
    pub reconciliation: RestoreReconciliationSummary,
    pub elapsed_ms: u64,
    pub within_restore_sla: bool,
}

// ============================================================================
// Public API
// ============================================================================

/// Generates a deterministic, collision-resistant filename for a new backup
/// archive inside `backup_dir`.
pub fn default_backup_filename(mode: PolicyMode, created_at: DateTime<Utc>) -> String {
    let mut nonce = [0u8; 4];
    let _ = getrandom::getrandom(&mut nonce);
    let stamp = created_at.format("%Y%m%dT%H%M%SZ");
    format!(
        "tq-backup-{}-{}-{}.{}",
        mode_str(mode),
        stamp,
        encode_hex(&nonce),
        ENCRYPTED_BACKUP_EXTENSION
    )
}

/// Reads and validates the authenticated header of an encrypted archive
/// without decrypting its payload (used by retention pruning and metadata inspection).
pub fn inspect_encrypted_backup_header(
    archive_path: &Path,
) -> Result<EncryptedBackupHeader, EncryptedBackupError> {
    let raw = read_private_archive_file(archive_path)?;
    let (header, _, _) = parse_archive_envelope(&raw)?;
    Ok(header)
}

/// Captures a consistent SQLite WAL snapshot of `req.source_store`, excludes
/// temporary rooms and verifies zero credential canary markers, encrypts the
/// snapshot with `XChaCha20Poly1305` + `HKDF-SHA256`, writes atomically with
/// `0600` permissions, and re-verifies the published archive before returning.
pub async fn create_encrypted_backup(
    req: &CreateEncryptedBackupRequest,
    master_key: &BackupMasterKey,
) -> Result<EncryptedBackupReceipt, EncryptedBackupError> {
    validate_retention_days(req.retention_days)?;
    validate_source_store_path(&req.source_store)?;
    validate_new_archive_destination(&req.source_store, &req.destination)?;

    let staging = PrivateStagingDir::create(&req.destination, "enc-backup")?;
    let snapshot_path = staging.file("snapshot.sqlite3");
    let snapshot_str = snapshot_path.to_str().ok_or_else(|| {
        EncryptedBackupError::UnsafePath("staging snapshot path must be valid UTF-8".to_owned())
    })?;

    // Acquire a cross-process store lock briefly during consistent WAL capture
    // without blocking the Tokio runtime thread.
    let lock_target = req.source_store.clone();
    let _store_lock = tokio::task::spawn_blocking(move || lock_store_path(&lock_target))
        .await
        .map_err(|err| EncryptedBackupError::StoreLocked(format!("store lock task failed: {err}")))?
        .map_err(|err| EncryptedBackupError::StoreLocked(err.to_string()))?;

    // Open source read-only so backup never alters source bytes or journal mode.
    let source_options = SqliteConnectOptions::new()
        .filename(&req.source_store)
        .read_only(true)
        .foreign_keys(true);
    let source_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(source_options)
        .await?;

    let source_schema = match inspect(&source_pool).await {
        Ok(schema) => schema,
        Err(err) => {
            source_pool.close().await;
            return Err(EncryptedBackupError::Schema(err));
        }
    };
    if source_schema.version == 0 {
        source_pool.close().await;
        return Err(EncryptedBackupError::IntegrityMismatch(
            "source store is uninitialized (schema version 0)".to_owned(),
        ));
    }

    let vacuum_result = sqlx::query("VACUUM INTO ?")
        .bind(snapshot_str)
        .execute(&source_pool)
        .await;
    source_pool.close().await;
    drop(_store_lock);
    vacuum_result?;

    tighten_file_0600(&snapshot_path)?;

    // Scrub temporary rooms & compact freed SQLite pages inside the private
    // staging copy (source store is never modified).
    let created_iso = format_utc(req.created_at);
    let expires_at = req.created_at + Duration::days(i64::from(req.retention_days));
    let expires_iso = format_utc(expires_at);

    let excluded_temporary_rooms =
        scrub_temporary_rooms_in_snapshot(&snapshot_path, source_schema.version, &created_iso)
            .await?;

    // Re-inspect the scrubbed snapshot to guarantee schema, foreign keys,
    // retention floors and quick_check all pass cleanly.
    let verify_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&snapshot_path)
                .read_only(true)
                .foreign_keys(true),
        )
        .await?;
    let verified_schema = match inspect(&verify_pool).await {
        Ok(schema) => schema,
        Err(err) => {
            verify_pool.close().await;
            return Err(EncryptedBackupError::Schema(err));
        }
    };
    let temp_check = assert_no_temporary_room_content(&verify_pool, verified_schema.version).await;
    verify_pool.close().await;
    temp_check?;
    if verified_schema.version != source_schema.version {
        return Err(EncryptedBackupError::IntegrityMismatch(
            "scrubbed snapshot schema version diverged from source".to_owned(),
        ));
    }

    // Read scrubbed SQLite snapshot bytes into a zeroized buffer and assert
    // zero credential canary markers before encryption.
    let plaintext = Zeroizing::new(fs::read(&snapshot_path)?);
    if plaintext.len() < SQLITE_HEADER_MAGIC.len() || &plaintext[..16] != SQLITE_HEADER_MAGIC {
        return Err(EncryptedBackupError::IntegrityMismatch(
            "captured snapshot does not have a valid SQLite header".to_owned(),
        ));
    }
    assert_no_credential_canaries(&plaintext, &req.canary_markers)?;

    let plaintext_sha256 = sha256_hex(&plaintext);
    let plaintext_bytes = plaintext.len() as u64;

    let mut salt = [0u8; SALT_LEN];
    getrandom::getrandom(&mut salt)
        .map_err(|err| EncryptedBackupError::Io(io::Error::other(err.to_string())))?;
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::getrandom(&mut nonce)
        .map_err(|err| EncryptedBackupError::Io(io::Error::other(err.to_string())))?;

    let backup_id = derive_backup_id(&plaintext_sha256, &salt, &created_iso);
    let header = EncryptedBackupHeader {
        format: ENCRYPTED_BACKUP_FORMAT.to_owned(),
        aead: ENCRYPTED_BACKUP_AEAD.to_owned(),
        kdf: ENCRYPTED_BACKUP_KDF.to_owned(),
        backup_id: backup_id.clone(),
        mode: mode_str(req.mode).to_owned(),
        schema_version: verified_schema.version,
        created_at: created_iso.clone(),
        retention_days: req.retention_days,
        expires_at: expires_iso.clone(),
        salt_hex: encode_hex(&salt),
        nonce_hex: encode_hex(&nonce),
        plaintext_bytes,
        plaintext_sha256: plaintext_sha256.clone(),
        excluded_temporary_rooms,
    };

    let archive_bytes_buf = seal_archive(&header, &plaintext, master_key, &salt, &nonce)?;
    drop(plaintext);

    // Double-check the encrypted archive itself carries zero canary markers.
    assert_no_credential_canaries(&archive_bytes_buf, &req.canary_markers)?;

    let archive_sha256 = sha256_hex(&archive_bytes_buf);
    let archive_len = archive_bytes_buf.len() as u64;

    // Write privately, fsync, and publish without replacing any existing file.
    let staged_archive = staging.file("archive.tqbak");
    write_private_file_durable(&staged_archive, &archive_bytes_buf)?;
    publish_no_replace(&staged_archive, &req.destination)?;
    sync_parent_dir(&req.destination)?;
    drop(staging);

    // Immediately verify the published archive end-to-end before returning.
    let verification =
        verify_encrypted_backup(&req.destination, master_key, &req.canary_markers).await?;
    if verification.archive_sha256 != archive_sha256
        || verification.plaintext_sha256 != plaintext_sha256
        || verification.backup_id != backup_id
    {
        return Err(EncryptedBackupError::IntegrityMismatch(
            "published encrypted backup failed post-write verification".to_owned(),
        ));
    }

    Ok(EncryptedBackupReceipt {
        backup_id,
        path: req.destination.clone(),
        mode: header.mode,
        aead: header.aead,
        kdf: header.kdf,
        schema_version: header.schema_version,
        created_at: header.created_at,
        retention_days: header.retention_days,
        expires_at: header.expires_at,
        archive_bytes: archive_len,
        archive_sha256,
        plaintext_bytes,
        plaintext_sha256,
        excluded_temporary_rooms,
        verified: true,
    })
}

/// Verifies an encrypted backup archive's permissions, authenticated header,
/// `XChaCha20Poly1305` AEAD tag, SHA-256 digest, SQLite schema/integrity,
/// temporary-room exclusion and absence of credential canary markers.
pub async fn verify_encrypted_backup(
    archive_path: &Path,
    master_key: &BackupMasterKey,
    extra_canary_markers: &[String],
) -> Result<EncryptedBackupVerificationReceipt, EncryptedBackupError> {
    let raw = read_private_archive_file(archive_path)?;
    assert_no_credential_canaries(&raw, extra_canary_markers)?;

    let archive_bytes = raw.len() as u64;
    let archive_sha256 = sha256_hex(&raw);

    let (header, plaintext) = open_archive(&raw, master_key)?;
    assert_no_credential_canaries(&plaintext, extra_canary_markers)?;

    let temp_hint = std::env::temp_dir().join(
        archive_path
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("verify.tqbak")),
    );
    let staging = PrivateStagingDir::create(&temp_hint, "enc-verify")?;
    let staged_db = staging.file("verify.sqlite3");
    write_private_file_durable(&staged_db, &plaintext)?;
    drop(plaintext);

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&staged_db)
                .read_only(true)
                .foreign_keys(true),
        )
        .await?;
    let inspected = inspect(&pool).await;
    let temp_check = match &inspected {
        Ok(schema) => assert_no_temporary_room_content(&pool, schema.version).await,
        Err(_) => Ok(()),
    };
    pool.close().await;
    drop(staging);

    let schema = inspected?;
    temp_check?;

    if schema.version != header.schema_version {
        return Err(EncryptedBackupError::IntegrityMismatch(format!(
            "archive header declares schema version {} but decrypted SQLite database is version {}",
            header.schema_version, schema.version
        )));
    }

    Ok(EncryptedBackupVerificationReceipt {
        backup_id: header.backup_id,
        path: archive_path.to_path_buf(),
        mode: header.mode,
        aead: header.aead,
        kdf: header.kdf,
        schema_version: header.schema_version,
        created_at: header.created_at,
        retention_days: header.retention_days,
        expires_at: header.expires_at,
        archive_bytes,
        archive_sha256,
        plaintext_bytes: header.plaintext_bytes,
        plaintext_sha256: header.plaintext_sha256,
        excluded_temporary_rooms: header.excluded_temporary_rooms,
        sqlite_integrity_ok: true,
        temporary_rooms_excluded_ok: true,
        credential_canary_free: true,
    })
}

/// Prunes expired `.tqbak` archives in `backup_dir` according to the rolling
/// retention policy (default 14 days, maximum 14 days).
pub fn prune_encrypted_backups(
    backup_dir: &Path,
    now: DateTime<Utc>,
    retention_days: u32,
) -> Result<BackupPruneReport, EncryptedBackupError> {
    validate_retention_days(retention_days)?;
    validate_real_directory(backup_dir, "backup directory")?;

    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(backup_dir)? {
        let entry = entry?;
        let path = entry.path();
        let is_backup_ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case(ENCRYPTED_BACKUP_EXTENSION));
        if !is_backup_ext {
            continue;
        }
        entries.push(path);
    }
    entries.sort();

    let mut pruned = Vec::new();
    let mut retained = Vec::new();

    for path in entries {
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(EncryptedBackupError::UnsafePath(format!(
                "refusing to prune non-regular or symlinked backup entry {}",
                path.display()
            )));
        }
        let header = inspect_encrypted_backup_header(&path)?;
        let created_dt = parse_utc_rfc3339(&header.created_at)?;
        let header_expires_dt = parse_utc_rfc3339(&header.expires_at)?;
        let policy_expires_dt = created_dt + Duration::days(i64::from(retention_days));
        let effective_expires = header_expires_dt.min(policy_expires_dt);

        let record = PrunedArchiveRecord {
            backup_id: header.backup_id,
            path: path.clone(),
            created_at: header.created_at,
            expires_at: format_utc(effective_expires),
        };

        if effective_expires <= now {
            fs::remove_file(&path)?;
            pruned.push(record);
        } else {
            retained.push(record);
        }
    }

    sync_dir(backup_dir)?;

    Ok(BackupPruneReport {
        directory: backup_dir.to_path_buf(),
        retention_days,
        evaluated_at: format_utc(now),
        pruned_count: pruned.len() as u64,
        retained_count: retained.len() as u64,
        pruned,
        retained,
    })
}

/// Restores an encrypted backup into `req.target_store_path` with fail-closed
/// verification, schema migration compatibility check, ownership preservation
/// and pre-activation reconciliation against the current independent
/// `privacy-journal.sqlite3`.
///
/// Fails closed without exposing or activating the snapshot if:
/// - `req.journal_path` is missing, unreadable, symlinked, insecurely
///   permissioned, empty, non-SQLite, missing append-only triggers or fails
///   SHA-256 hash-chain verification;
/// - the archive fails `XChaCha20Poly1305` authentication, key check or mode
///   matching;
/// - schema compatibility / migration fails; or
/// - any post-reconciliation zero-resurrection invariant fails.
pub async fn restore_encrypted_backup(
    req: &RestoreEncryptedBackupRequest,
    master_key: &BackupMasterKey,
) -> Result<EncryptedRestoreReceipt, EncryptedBackupError> {
    let started = Instant::now();

    // 1. Fail closed IMMEDIATELY if the current independent privacy journal is
    // absent or fails strict permission/schema/hash-chain verification.
    let (journal, initial_journal_report) =
        open_existing_verified_journal(&req.journal_path).await?;

    let restore_result =
        restore_with_verified_journal(req, master_key, &journal, initial_journal_report, started)
            .await;

    journal.close().await;
    restore_result
}

async fn restore_with_verified_journal(
    req: &RestoreEncryptedBackupRequest,
    master_key: &BackupMasterKey,
    journal: &PrivacyJournal,
    initial_journal_report: JournalIntegrityReport,
    started: Instant,
) -> Result<EncryptedRestoreReceipt, EncryptedBackupError> {
    validate_restore_paths(&req.backup_path, &req.target_store_path, &req.journal_path)?;

    // 2. Authenticate and decrypt the backup archive before acquiring store locks.
    let raw_archive = read_private_archive_file(&req.backup_path)?;
    assert_no_credential_canaries(&raw_archive, &req.canary_markers)?;

    let (header, plaintext) = open_archive(&raw_archive, master_key)?;
    let expected_mode = mode_str(req.mode);
    if header.mode != expected_mode {
        return Err(EncryptedBackupError::ModeMismatch {
            expected: expected_mode.to_owned(),
            found: header.mode,
        });
    }
    assert_no_credential_canaries(&plaintext, &req.canary_markers)?;

    // 3. Acquire exclusive store locks so no live server is accessing the target.
    let lock_target = req.target_store_path.clone();
    let _provision_lock = tokio::task::spawn_blocking(move || lock_store_path(&lock_target))
        .await
        .map_err(|err| EncryptedBackupError::StoreLocked(format!("store lock task failed: {err}")))?
        .map_err(|err| EncryptedBackupError::StoreLocked(err.to_string()))?;

    let _ownership_lock =
        acquire_local_ownership(&req.target_store_path).map_err(|err| match err {
            StoreOwnershipError::AlreadyOwned => EncryptedBackupError::StoreLocked(
                "target store is currently owned by another running TerminalQ process".to_owned(),
            ),
            StoreOwnershipError::Io(io_err) => {
                EncryptedBackupError::StoreLocked(io_err.to_string())
            }
        })?;

    // 4. Stage decrypted SQLite database inside a private 0700 directory beside
    // the target store so the target path is NEVER exposed before migration,
    // reconciliation and zero-resurrection verification succeed.
    let staging = PrivateStagingDir::create(&req.target_store_path, "enc-restore")?;
    let staged_db = staging.file("staged.sqlite3");
    write_private_file_durable(&staged_db, &plaintext)?;
    drop(plaintext);

    // 5. Validate schema compatibility and migrate staged DB to STORE_SCHEMA_VERSION.
    let staged_pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&staged_db)
                .create_if_missing(false)
                .foreign_keys(true),
        )
        .await?;

    let outcome = reconcile_and_verify_staged_store(
        &staged_pool,
        &staged_db,
        journal,
        &initial_journal_report,
        req.mode,
        req.now,
        header.schema_version,
        &req.canary_markers,
    )
    .await;

    staged_pool.close().await;
    let staged_summary = outcome?;

    // Remove any temporary SQLite sidecars on the staged DB after close.
    remove_sqlite_sidecars(&staged_db)?;

    // Verify staged SQLite bytes on disk contain zero credential canary markers
    // and compute the final reconciled digest before atomic activation.
    let final_staged_bytes = Zeroizing::new(fs::read(&staged_db)?);
    assert_no_credential_canaries(&final_staged_bytes, &req.canary_markers)?;
    let restored_sha256 = sha256_hex(&final_staged_bytes);
    let restored_bytes = final_staged_bytes.len() as u64;
    drop(final_staged_bytes);

    // Re-verify the independent privacy journal one last time right before
    // atomic activation.
    let final_journal_report = journal.verify_integrity().await.map_err(|err| {
        EncryptedBackupError::UntrustworthyPrivacyJournal(format!(
            "privacy journal failed pre-activation re-check: {err}"
        ))
    })?;
    if final_journal_report.head_hash != initial_journal_report.head_hash
        || final_journal_report.head_seq != initial_journal_report.head_seq
    {
        return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(
            "privacy journal advanced concurrently during restore; retry restore to reconcile new entries"
                .to_owned(),
        ));
    }

    // 6. Retain a private 0600 pre-restore recovery copy if target store exists,
    // then atomically activate the reconciled staged store.
    let recovery_backup_path = match fs::symlink_metadata(&req.target_store_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(EncryptedBackupError::UnsafePath(
                    "target store must be a regular file, not a symlink or directory".to_owned(),
                ));
            }
            let recovery = retain_pre_restore_recovery(&req.target_store_path, req.now).await?;
            Some(recovery)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(EncryptedBackupError::Io(err)),
    };

    // Clear stale sidecars of the replaced store while holding exclusive locks.
    remove_sqlite_sidecars(&req.target_store_path)?;

    tighten_file_0600(&staged_db)?;
    fs::rename(&staged_db, &req.target_store_path)?;
    sync_file(&req.target_store_path)?;
    sync_parent_dir(&req.target_store_path)?;
    drop(staging);

    // 7. Durably re-verify the activated target store read-only.
    let active_bytes = Zeroizing::new(fs::read(&req.target_store_path)?);
    if sha256_hex(&active_bytes) != restored_sha256 {
        return Err(EncryptedBackupError::IntegrityMismatch(
            "activated store digest differs from verified staged store".to_owned(),
        ));
    }
    drop(active_bytes);

    let post_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&req.target_store_path)
                .read_only(true)
                .foreign_keys(true),
        )
        .await?;
    let post_schema = inspect(&post_pool).await;
    post_pool.close().await;
    let post_schema = post_schema?;
    if post_schema.version != STORE_SCHEMA_VERSION {
        return Err(EncryptedBackupError::IntegrityMismatch(format!(
            "activated store schema version {} does not match expected {}",
            post_schema.version, STORE_SCHEMA_VERSION
        )));
    }

    let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    let within_restore_sla = elapsed_ms <= MAX_RESTORE_SLA_MS;

    Ok(EncryptedRestoreReceipt {
        backup_id: header.backup_id,
        mode: header.mode,
        target_store_path: req.target_store_path.clone(),
        journal_path: req.journal_path.clone(),
        source_schema_version: staged_summary.source_schema_version,
        restored_schema_version: STORE_SCHEMA_VERSION,
        applied_migrations: staged_summary.applied_migrations,
        preserved_owner_principals: staged_summary.preserved_owner_principals,
        preserved_room_count: staged_summary.preserved_room_count,
        restored_sha256,
        restored_bytes,
        recovery_backup_path,
        reconciliation: staged_summary.reconciliation,
        elapsed_ms,
        within_restore_sla,
    })
}

// ============================================================================
// Staged migration, reconciliation & anti-resurrection verification
// ============================================================================

struct StagedRestoreSummary {
    source_schema_version: u32,
    applied_migrations: Vec<u32>,
    preserved_owner_principals: Vec<String>,
    preserved_room_count: u64,
    reconciliation: RestoreReconciliationSummary,
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_and_verify_staged_store(
    pool: &SqlitePool,
    _staged_path: &Path,
    journal: &PrivacyJournal,
    journal_report: &JournalIntegrityReport,
    mode: PolicyMode,
    now: DateTime<Utc>,
    header_schema_version: u32,
    _canary_markers: &[String],
) -> Result<StagedRestoreSummary, EncryptedBackupError> {
    let inspected = inspect(pool).await?;
    if inspected.version == 0 || inspected.version != header_schema_version {
        return Err(EncryptedBackupError::IntegrityMismatch(format!(
            "staged backup schema version {} does not match authenticated header version {}",
            inspected.version, header_schema_version
        )));
    }
    let source_schema_version = inspected.version;

    // Validate/apply schema migrations inside staging so older compatible
    // backups upgrade cleanly to STORE_SCHEMA_VERSION before reconciliation.
    let migration_report = migrate(pool).await?;
    if migration_report.to_version != STORE_SCHEMA_VERSION {
        return Err(EncryptedBackupError::IntegrityMismatch(format!(
            "staged migration ended at version {} instead of {STORE_SCHEMA_VERSION}",
            migration_report.to_version
        )));
    }
    sync_sqlx_migration_ledger(pool).await?;

    // Capture ownership before reconciliation so we can assert ownership
    // preservation after reconciliation.
    let owners_before = load_human_owners(pool).await?;
    let room_owners_before = load_room_ownership_map(pool).await?;

    // Reconcile the staged store against the independent privacy journal.
    let now_iso = format_utc(now);
    let coordinator = DeletionCoordinator::new(pool.clone(), journal.clone(), mode);
    let base_report: ReconciliationReport = coordinator.reconcile_against_journal(&now_iso).await?;

    // Supplementary restore-time hardening:
    // - scrub durable_events/idempotency payloads referencing tombstoned memories,
    // - scrub remaining temporary-room metadata/grants/disclosures/suggestions,
    // - invalidate pending disclosures tied to revoked bot/room grants,
    // - advance owner policy_version/revocation_epoch to >= journal high-water marks.
    let (extra_disclosures_invalidated, replay_events_scrubbed, owner_epochs_advanced) =
        apply_supplementary_restore_reconciliation(pool, journal, &now_iso).await?;

    // Compact freed SQLite pages so scrubbed content cannot persist in free
    // pages of the activated store file.
    sqlx::query("VACUUM").execute(pool).await?;

    // Verify zero resurrection of every tombstoned or revoked entry in journal.
    assert_zero_resurrection(pool, journal).await?;

    // Verify ownership preservation: human owner principals and room owners
    // must remain intact.
    let owners_after = load_human_owners(pool).await?;
    let room_owners_after = load_room_ownership_map(pool).await?;
    if owners_after != owners_before || room_owners_after != room_owners_before {
        return Err(EncryptedBackupError::IntegrityMismatch(
            "restore reconciliation altered principal or room ownership".to_owned(),
        ));
    }

    // Re-run full SQLite schema, foreign-key and retention-floor integrity checks.
    let final_inspect = inspect(pool).await?;
    if final_inspect.version != STORE_SCHEMA_VERSION {
        return Err(EncryptedBackupError::IntegrityMismatch(
            "post-reconciliation store schema verification failed".to_owned(),
        ));
    }

    Ok(StagedRestoreSummary {
        source_schema_version,
        applied_migrations: migration_report.applied_versions,
        preserved_owner_principals: owners_after,
        preserved_room_count: room_owners_after.len() as u64,
        reconciliation: RestoreReconciliationSummary {
            journal_entries_checked: journal_report.entry_count,
            journal_head_seq: journal_report.head_seq,
            journal_head_hash: journal_report.head_hash.clone(),
            memories_scrubbed: base_report.memories_scrubbed,
            temporary_rooms_purged: base_report.temporary_rooms_purged,
            service_bindings_revoked: base_report.service_bindings_revoked,
            bot_grants_revoked: base_report.bot_grants_revoked,
            room_grants_revoked: base_report.room_grants_revoked,
            disclosures_invalidated: base_report
                .disclosures_invalidated
                .saturating_add(extra_disclosures_invalidated),
            brief_citations_redacted: base_report.brief_citations_redacted,
            replay_events_scrubbed,
            owner_epochs_advanced,
        },
    })
}

async fn apply_supplementary_restore_reconciliation(
    pool: &SqlitePool,
    journal: &PrivacyJournal,
    now_iso: &str,
) -> Result<(u64, u64, u64), EncryptedBackupError> {
    let entries = journal.list_entries().await?;
    let tombstones = journal.all_tombstoned_digests().await?;
    let revocations = journal.all_revoked_digests().await?;

    let memory_tombstones: HashSet<String> = tombstones
        .iter()
        .filter(|(k, _)| *k == JournalTargetKind::SavedMemory)
        .map(|(_, d)| d.clone())
        .collect();
    let room_tombstones: HashSet<String> = tombstones
        .iter()
        .filter(|(k, _)| *k == JournalTargetKind::TemporaryRoom)
        .map(|(_, d)| d.clone())
        .collect();
    let bot_grant_revocations: HashSet<String> = revocations
        .iter()
        .filter(|(k, _)| *k == JournalTargetKind::BotGrant)
        .map(|(_, d)| d.clone())
        .collect();
    let room_grant_revocations: HashSet<String> = revocations
        .iter()
        .filter(|(k, _)| *k == JournalTargetKind::RoomGrant)
        .map(|(_, d)| d.clone())
        .collect();

    // Compute per-owner high-water policy_version & revocation_epoch from journal.
    let mut journal_epochs: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for entry in &entries {
        let slot = journal_epochs
            .entry(entry.owner_principal_digest.clone())
            .or_insert((1, 1));
        slot.0 = slot.0.max(entry.policy_version.max(1));
        slot.1 = slot.1.max(entry.revocation_epoch.max(1));
    }

    let mut conn = pool.acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;

    let result = async {
        let mut extra_disclosures_invalidated = 0_u64;
        let mut replay_events_scrubbed = 0_u64;
        let mut owner_epochs_advanced = 0_u64;

        // A. Scrub replay payloads & idempotency records referencing tombstoned memories.
        if !memory_tombstones.is_empty() {
            let mem_ids: Vec<String> = sqlx::query_scalar("SELECT memory_id FROM memories")
                .fetch_all(&mut *conn)
                .await?;
            let tombstoned_mem_ids: HashSet<String> = mem_ids
                .into_iter()
                .filter(|id| memory_tombstones.contains(&compute_resource_digest(id)))
                .collect();

            if !tombstoned_mem_ids.is_empty() {
                let events = sqlx::query(
                    "SELECT event_id, entity_id, event_type, payload_json FROM durable_events",
                )
                .fetch_all(&mut *conn)
                .await?;
                for row in events {
                    let event_id: String = row.try_get("event_id")?;
                    let entity_id: String = row.try_get("entity_id")?;
                    let event_type: String = row.try_get("event_type")?;
                    let payload_json: String = row.try_get("payload_json")?;
                    if event_type == "deletion.progressed" {
                        continue;
                    }
                    let referenced = tombstoned_mem_ids.contains(&entity_id)
                        || tombstoned_mem_ids.iter().any(|id| payload_json.contains(id));
                    if !referenced {
                        continue;
                    }
                    if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&payload_json) {
                        let changed = val
                            .as_object_mut()
                            .map(crate::events::redact_replay_payload_object_in_place)
                            .unwrap_or(false);
                        if changed {
                            let updated = serde_json::to_string(&val).map_err(|err| {
                                EncryptedBackupError::IntegrityMismatch(err.to_string())
                            })?;
                            sqlx::query(
                                "UPDATE durable_events SET payload_json = ? WHERE event_id = ?",
                            )
                            .bind(&updated)
                            .bind(&event_id)
                            .execute(&mut *conn)
                            .await?;
                            replay_events_scrubbed = replay_events_scrubbed.saturating_add(1);
                        }
                    }
                }
                for mem_id in &tombstoned_mem_ids {
                    sqlx::query("DELETE FROM idempotency_records WHERE resource_id = ?")
                        .bind(mem_id)
                        .execute(&mut *conn)
                        .await?;
                }
            }
        }

        // B. Finish scrubbing any residual temporary-room metadata/grants/suggestions.
        if !room_tombstones.is_empty() {
            let room_ids: Vec<String> = sqlx::query_scalar("SELECT id FROM rooms")
                .fetch_all(&mut *conn)
                .await?;
            for room_id in room_ids {
                if !room_tombstones.contains(&compute_resource_digest(&room_id)) {
                    continue;
                }
                sqlx::query("UPDATE room_settings SET purpose = NULL WHERE room_id = ?")
                    .bind(&room_id)
                    .execute(&mut *conn)
                    .await?;
                sqlx::query(
                    "UPDATE user_preferences SET last_selected_room_id = NULL WHERE last_selected_room_id = ?",
                )
                .bind(&room_id)
                .execute(&mut *conn)
                .await?;
                sqlx::query("DELETE FROM service_binding_room_grants WHERE room_id = ?")
                    .bind(&room_id)
                    .execute(&mut *conn)
                    .await?;
                sqlx::query("DELETE FROM memory_suggestions WHERE room_id = ?")
                    .bind(&room_id)
                    .execute(&mut *conn)
                    .await?;
                let inv = sqlx::query(
                    "UPDATE disclosure_proposals
                     SET status = 'invalidated',
                         invalidation_reason = COALESCE(invalidation_reason, 'temporary_room_expired'),
                         revision = revision + 1,
                         updated_at = ?
                     WHERE destination_room_id = ? AND status = 'pending'",
                )
                .bind(now_iso)
                .bind(&room_id)
                .execute(&mut *conn)
                .await?
                .rows_affected();
                extra_disclosures_invalidated = extra_disclosures_invalidated.saturating_add(inv);
            }
        }

        // C. Invalidate pending disclosures tied to individually revoked bot or room grants.
        if !bot_grant_revocations.is_empty() || !room_grant_revocations.is_empty() {
            let pending = sqlx::query(
                "SELECT disclosure_id, source_binding_id, requester_bot_id, destination_room_id
                 FROM disclosure_proposals
                 WHERE status = 'pending' AND source_binding_id IS NOT NULL",
            )
            .fetch_all(&mut *conn)
            .await?;
            for row in pending {
                let disclosure_id: String = row.try_get("disclosure_id")?;
                let binding_id: String = row.try_get("source_binding_id")?;
                let bot_id: String = row.try_get("requester_bot_id")?;
                let room_id: String = row.try_get("destination_room_id")?;
                let bot_revoked =
                    bot_grant_revocations.contains(&compute_grant_digest(&binding_id, &bot_id));
                let room_revoked =
                    room_grant_revocations.contains(&compute_grant_digest(&binding_id, &room_id));
                if bot_revoked || room_revoked {
                    let reason = if bot_revoked {
                        "bot_grant_revoked"
                    } else {
                        "room_grant_revoked"
                    };
                    let inv = sqlx::query(
                        "UPDATE disclosure_proposals
                         SET status = 'invalidated',
                             invalidation_reason = ?,
                             revision = revision + 1,
                             updated_at = ?
                         WHERE disclosure_id = ? AND status = 'pending'",
                    )
                    .bind(reason)
                    .bind(now_iso)
                    .bind(&disclosure_id)
                    .execute(&mut *conn)
                    .await?
                    .rows_affected();
                    extra_disclosures_invalidated =
                        extra_disclosures_invalidated.saturating_add(inv);
                }
            }
        }

        // D. Ensure owner privacy_policy_epochs are at least as high as journal epochs.
        if !journal_epochs.is_empty() {
            let humans: Vec<String> =
                sqlx::query_scalar("SELECT id FROM principals WHERE kind = 'human'")
                    .fetch_all(&mut *conn)
                    .await?;
            for owner_id in humans {
                let digest = compute_resource_digest(&owner_id);
                let Some(&(j_pv, j_re)) = journal_epochs.get(&digest) else {
                    continue;
                };
                let existing = sqlx::query(
                    "SELECT policy_version, revocation_epoch
                     FROM privacy_policy_epochs
                     WHERE owner_principal_id = ?",
                )
                .bind(&owner_id)
                .fetch_optional(&mut *conn)
                .await?;
                match existing {
                    Some(row) => {
                        let cur_pv = u64::try_from(row.try_get::<i64, _>("policy_version")?)
                            .unwrap_or(1);
                        let cur_re = u64::try_from(row.try_get::<i64, _>("revocation_epoch")?)
                            .unwrap_or(1);
                        let next_pv = cur_pv.max(j_pv);
                        let next_re = cur_re.max(j_re);
                        if next_pv > cur_pv || next_re > cur_re {
                            sqlx::query(
                                "UPDATE privacy_policy_epochs
                                 SET policy_version = ?, revocation_epoch = ?, updated_at = ?
                                 WHERE owner_principal_id = ?",
                            )
                            .bind(i64::try_from(next_pv).unwrap_or(i64::MAX))
                            .bind(i64::try_from(next_re).unwrap_or(i64::MAX))
                            .bind(now_iso)
                            .bind(&owner_id)
                            .execute(&mut *conn)
                            .await?;
                            owner_epochs_advanced = owner_epochs_advanced.saturating_add(1);
                        }
                    }
                    None => {
                        sqlx::query(
                            "INSERT INTO privacy_policy_epochs (
                                 owner_principal_id, policy_version, revocation_epoch, updated_at
                             ) VALUES (?, ?, ?, ?)",
                        )
                        .bind(&owner_id)
                        .bind(i64::try_from(j_pv).unwrap_or(i64::MAX))
                        .bind(i64::try_from(j_re).unwrap_or(i64::MAX))
                        .bind(now_iso)
                        .execute(&mut *conn)
                        .await?;
                        owner_epochs_advanced = owner_epochs_advanced.saturating_add(1);
                    }
                }
            }
        }

        Ok::<_, EncryptedBackupError>((
            extra_disclosures_invalidated,
            replay_events_scrubbed,
            owner_epochs_advanced,
        ))
    }
    .await;

    match result {
        Ok(counts) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            Ok(counts)
        }
        Err(err) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(err)
        }
    }
}

async fn assert_zero_resurrection(
    pool: &SqlitePool,
    journal: &PrivacyJournal,
) -> Result<(), EncryptedBackupError> {
    let tombstones = journal.all_tombstoned_digests().await?;
    let revocations = journal.all_revoked_digests().await?;

    let memory_tombstones: HashSet<String> = tombstones
        .iter()
        .filter(|(k, _)| *k == JournalTargetKind::SavedMemory)
        .map(|(_, d)| d.clone())
        .collect();
    let room_tombstones: HashSet<String> = tombstones
        .iter()
        .filter(|(k, _)| *k == JournalTargetKind::TemporaryRoom)
        .map(|(_, d)| d.clone())
        .collect();
    let binding_revocations: HashSet<String> = revocations
        .iter()
        .filter(|(k, _)| *k == JournalTargetKind::ServiceBinding)
        .map(|(_, d)| d.clone())
        .collect();
    let bot_grant_revocations: HashSet<String> = revocations
        .iter()
        .filter(|(k, _)| *k == JournalTargetKind::BotGrant)
        .map(|(_, d)| d.clone())
        .collect();
    let room_grant_revocations: HashSet<String> = revocations
        .iter()
        .filter(|(k, _)| *k == JournalTargetKind::RoomGrant)
        .map(|(_, d)| d.clone())
        .collect();

    // 1. Zero active or non-forgotten tombstoned memories (or FTS5 hits).
    if !memory_tombstones.is_empty() {
        let rows =
            sqlx::query("SELECT memory_rowid, memory_id, status, subject, content FROM memories")
                .fetch_all(pool)
                .await?;
        for row in rows {
            let rowid: i64 = row.try_get("memory_rowid")?;
            let memory_id: String = row.try_get("memory_id")?;
            if !memory_tombstones.contains(&compute_resource_digest(&memory_id)) {
                continue;
            }
            let status: String = row.try_get("status")?;
            let subject: String = row.try_get("subject")?;
            let content: String = row.try_get("content")?;
            if status != "forgotten" || subject != "[forgotten]" || content != "[forgotten]" {
                return Err(EncryptedBackupError::ResurrectionDetected(format!(
                    "forgotten memory {memory_id} remained active/unscrubbed after reconciliation"
                )));
            }
            let fts_hits: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM memories_fts_docsize WHERE id = ?")
                    .bind(rowid)
                    .fetch_one(pool)
                    .await?;
            if fts_hits > 0 {
                return Err(EncryptedBackupError::ResurrectionDetected(format!(
                    "forgotten memory {memory_id} remained indexed in memories_fts"
                )));
            }
        }
    }

    // 2. Zero active/unpurged tombstoned temporary rooms.
    if !room_tombstones.is_empty() {
        let rooms = sqlx::query(
            "SELECT r.id, r.title, rs.room_status
             FROM rooms r
             LEFT JOIN room_settings rs ON rs.room_id = r.id",
        )
        .fetch_all(pool)
        .await?;
        for row in rooms {
            let room_id: String = row.try_get("id")?;
            if !room_tombstones.contains(&compute_resource_digest(&room_id)) {
                continue;
            }
            let title: String = row.try_get("title")?;
            let status: Option<String> = row.try_get("room_status")?;
            if title != EXPIRED_ROOM_TITLE_PLACEHOLDER || status.as_deref() != Some("expired") {
                return Err(EncryptedBackupError::ResurrectionDetected(format!(
                    "expired temporary room {room_id} remained active after reconciliation"
                )));
            }
            let msg_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?")
                    .bind(&room_id)
                    .fetch_one(pool)
                    .await?;
            if msg_count > 0 {
                return Err(EncryptedBackupError::ResurrectionDetected(format!(
                    "expired temporary room {room_id} still has {msg_count} messages"
                )));
            }
        }
    }

    // 3. Zero non-revoked revoked service bindings.
    if !binding_revocations.is_empty() {
        let bindings = sqlx::query("SELECT binding_id, status, vault_status FROM service_bindings")
            .fetch_all(pool)
            .await?;
        for row in bindings {
            let binding_id: String = row.try_get("binding_id")?;
            if !binding_revocations.contains(&compute_resource_digest(&binding_id)) {
                continue;
            }
            let status: String = row.try_get("status")?;
            let vault_status: String = row.try_get("vault_status")?;
            if status != "revoked" || vault_status != "revoked" {
                return Err(EncryptedBackupError::ResurrectionDetected(format!(
                    "revoked service binding {binding_id} remained {status}/{vault_status}"
                )));
            }
        }
    }

    // 4. Zero resurrected bot or room grants.
    if !bot_grant_revocations.is_empty() || !binding_revocations.is_empty() {
        let grants = sqlx::query("SELECT binding_id, bot_id FROM service_binding_bot_grants")
            .fetch_all(pool)
            .await?;
        for row in grants {
            let binding_id: String = row.try_get("binding_id")?;
            let bot_id: String = row.try_get("bot_id")?;
            if binding_revocations.contains(&compute_resource_digest(&binding_id))
                || bot_grant_revocations.contains(&compute_grant_digest(&binding_id, &bot_id))
            {
                return Err(EncryptedBackupError::ResurrectionDetected(format!(
                    "revoked bot grant ({binding_id}, {bot_id}) resurrected"
                )));
            }
        }
    }

    if !room_grant_revocations.is_empty() || !binding_revocations.is_empty() {
        let grants = sqlx::query("SELECT binding_id, room_id FROM service_binding_room_grants")
            .fetch_all(pool)
            .await?;
        for row in grants {
            let binding_id: String = row.try_get("binding_id")?;
            let room_id: String = row.try_get("room_id")?;
            if binding_revocations.contains(&compute_resource_digest(&binding_id))
                || room_grant_revocations.contains(&compute_grant_digest(&binding_id, &room_id))
            {
                return Err(EncryptedBackupError::ResurrectionDetected(format!(
                    "revoked room grant ({binding_id}, {room_id}) resurrected"
                )));
            }
        }
    }

    Ok(())
}

async fn load_human_owners(pool: &SqlitePool) -> Result<Vec<String>, EncryptedBackupError> {
    let owners: Vec<String> =
        sqlx::query_scalar("SELECT id FROM principals WHERE kind = 'human' ORDER BY id ASC")
            .fetch_all(pool)
            .await?;
    Ok(owners)
}

async fn load_room_ownership_map(
    pool: &SqlitePool,
) -> Result<BTreeMap<String, String>, EncryptedBackupError> {
    let rows = sqlx::query("SELECT id, owner_principal_id FROM rooms ORDER BY id ASC")
        .fetch_all(pool)
        .await?;
    let mut map = BTreeMap::new();
    for row in rows {
        let id: String = row.try_get("id")?;
        let owner: String = row.try_get("owner_principal_id")?;
        map.insert(id, owner);
    }
    Ok(map)
}

/// Ensures `_sqlx_migrations` ledger is created and populated when a store was
/// migrated from an earlier schema version via `migrations::migrate`, without
/// injecting synthetic seed principals.
pub async fn sync_sqlx_migration_ledger(pool: &SqlitePool) -> Result<(), EncryptedBackupError> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS _sqlx_migrations (
             version BIGINT PRIMARY KEY,
             description TEXT NOT NULL,
             installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
             success BOOLEAN NOT NULL,
             checksum BLOB NOT NULL,
             execution_time BIGINT NOT NULL
         );",
    )
    .execute(pool)
    .await?;
    let raw_migrator = sqlx::migrate!();
    for migration in raw_migrator.iter() {
        let version = if migration.version == 40 {
            6_i64
        } else if migration.version == 41 {
            7_i64
        } else if migration.version == 42 {
            8_i64
        } else if migration.version == 43 {
            9_i64
        } else if migration.version == 44 {
            10_i64
        } else if migration.version == 45 {
            11_i64
        } else if migration.version == 46 {
            12_i64
        } else {
            migration.version
        };
        if version > i64::from(STORE_SCHEMA_VERSION) {
            continue;
        }
        sqlx::query(
            "INSERT OR IGNORE INTO _sqlx_migrations \
             (version, description, success, checksum, execution_time) \
             VALUES (?, ?, TRUE, ?, 0)",
        )
        .bind(version)
        .bind(migration.description.as_ref())
        .bind(migration.checksum.as_ref())
        .execute(pool)
        .await?;
    }
    Ok(())
}

// ============================================================================
// Temporary-room exclusion from backup snapshots
// ============================================================================

async fn scrub_temporary_rooms_in_snapshot(
    snapshot_path: &Path,
    schema_version: u32,
    created_iso: &str,
) -> Result<u64, EncryptedBackupError> {
    if schema_version < 4 {
        return Ok(0);
    }

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(snapshot_path)
                .create_if_missing(false)
                .foreign_keys(true),
        )
        .await?;

    let scrub_result = scrub_temporary_rooms_on_pool(&pool, schema_version, created_iso).await;
    pool.close().await;
    remove_sqlite_sidecars(snapshot_path)?;
    scrub_result
}

async fn scrub_temporary_rooms_on_pool(
    pool: &SqlitePool,
    schema_version: u32,
    created_iso: &str,
) -> Result<u64, EncryptedBackupError> {
    let mut conn = pool.acquire().await?;
    let temp_rooms = sqlx::query(
        "SELECT room_id, expires_at, policy_revision
         FROM room_settings
         WHERE room_kind = 'temporary'
         ORDER BY room_id ASC",
    )
    .fetch_all(&mut *conn)
    .await?;

    if temp_rooms.is_empty() {
        return Ok(0);
    }

    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;

    let outcome = async {
        let mut scrubbed_count = 0_u64;
        for row in &temp_rooms {
            let room_id: String = row.try_get("room_id")?;
            let expires_at: Option<String> = row.try_get("expires_at")?;
            let policy_revision =
                u64::try_from(row.try_get::<i64, _>("policy_revision")?).unwrap_or(0);

            scrub_one_temporary_room_tx(
                &mut conn,
                schema_version,
                &room_id,
                expires_at.as_deref().unwrap_or(created_iso),
                policy_revision,
                created_iso,
            )
            .await?;
            scrubbed_count = scrubbed_count.saturating_add(1);
        }

        // Rebuild FTS5 indexes cleanly so zero temporary-room or forgotten terms remain.
        sqlx::query("INSERT INTO room_search_fts(room_search_fts) VALUES ('rebuild')")
            .execute(&mut *conn)
            .await?;
        if schema_version >= 6 {
            rebuild_memories_fts_live_only(&mut conn).await?;
        }
        Ok::<_, EncryptedBackupError>(scrubbed_count)
    }
    .await;

    match outcome {
        Ok(count) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            // Compact the database so SQLite eliminates deleted pages from disk.
            sqlx::query("VACUUM").execute(&mut *conn).await?;
            Ok(count)
        }
        Err(err) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(err)
        }
    }
}

async fn scrub_one_temporary_room_tx(
    conn: &mut SqliteConnection,
    schema_version: u32,
    room_id: &str,
    expires_at: &str,
    policy_revision: u64,
    now_iso: &str,
) -> Result<(), EncryptedBackupError> {
    // 1. Mark temporary room expired & scrub title/purpose.
    sqlx::query(
        "UPDATE room_settings
         SET room_status = 'expired',
             purpose = NULL,
             policy_revision = ?,
             updated_at = ?
         WHERE room_id = ?",
    )
    .bind(i64::try_from(policy_revision.saturating_add(1)).unwrap_or(i64::MAX))
    .bind(now_iso)
    .bind(room_id)
    .execute(&mut *conn)
    .await?;

    sqlx::query("UPDATE rooms SET title = ? WHERE id = ?")
        .bind(EXPIRED_ROOM_TITLE_PLACEHOLDER)
        .bind(room_id)
        .execute(&mut *conn)
        .await?;

    sqlx::query(
        "UPDATE user_preferences SET last_selected_room_id = NULL WHERE last_selected_room_id = ?",
    )
    .bind(room_id)
    .execute(&mut *conn)
    .await?;

    // 2. Delete all temporary-room content rows across v1..v4 tables.
    for sql in [
        "DELETE FROM room_drafts WHERE room_id = ?",
        "DELETE FROM room_read_states WHERE room_id = ?",
        "DELETE FROM room_pins WHERE room_id = ?",
        "DELETE FROM room_handoffs WHERE room_id = ?",
    ] {
        sqlx::query(sql).bind(room_id).execute(&mut *conn).await?;
    }

    loop {
        let affected = sqlx::query(
            "DELETE FROM room_bot_runs
             WHERE room_id = ?
               AND run_id NOT IN (
                   SELECT parent_run_id FROM room_bot_runs
                   WHERE room_id = ? AND parent_run_id IS NOT NULL
               )",
        )
        .bind(room_id)
        .bind(room_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if affected == 0 {
            break;
        }
    }

    sqlx::query("DELETE FROM room_turns WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;

    loop {
        let affected = sqlx::query(
            "DELETE FROM room_messages
             WHERE room_id = ?
               AND contribution_id NOT IN (
                   SELECT parent_contribution_id FROM room_messages
                   WHERE room_id = ? AND parent_contribution_id IS NOT NULL
               )
               AND contribution_id NOT IN (
                   SELECT root_contribution_id FROM room_messages
                   WHERE room_id = ? AND root_contribution_id IS NOT NULL
               )",
        )
        .bind(room_id)
        .bind(room_id)
        .bind(room_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if affected == 0 {
            break;
        }
    }

    sqlx::query("DELETE FROM room_invitations WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM room_search_documents WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM room_rebrief_links WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;

    loop {
        let affected = sqlx::query(
            "DELETE FROM room_mandate_versions
             WHERE room_id = ?
               AND artifact_id NOT IN (
                   SELECT supersedes_artifact_id FROM room_mandate_versions
                   WHERE room_id = ? AND supersedes_artifact_id IS NOT NULL
               )",
        )
        .bind(room_id)
        .bind(room_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if affected == 0 {
            break;
        }
    }

    sqlx::query("DELETE FROM room_snapshots WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM resource_states WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM idempotency_records WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;

    // Delete durable_events for the temporary room and advance its retention
    // floor to `last_event_sequence + 1` so retention-floor invariants hold.
    sqlx::query("DELETE FROM durable_events WHERE room_id = ?")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "UPDATE durable_event_retention_floors
         SET first_retained_sequence = (
             SELECT last_event_sequence + 1
             FROM room_mutation_heads
             WHERE room_mutation_heads.room_id = durable_event_retention_floors.room_id
         )
         WHERE room_id = ?
           AND EXISTS (SELECT 1 FROM room_mutation_heads WHERE room_id = ?)",
    )
    .bind(room_id)
    .bind(room_id)
    .execute(&mut *conn)
    .await?;

    // 3. Scrub v6 privacy/memory tables associated with the temporary room.
    if schema_version >= 6 {
        sqlx::query("DELETE FROM service_binding_room_grants WHERE room_id = ?")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM disclosure_proposals WHERE destination_room_id = ?")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM memory_suggestions WHERE room_id = ?")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;

        let mem_rows = sqlx::query(
            "SELECT memory_id, owner_principal_id, revision, policy_version
             FROM memories
             WHERE room_id = ? AND status NOT IN ('forgetting', 'forgotten')",
        )
        .bind(room_id)
        .fetch_all(&mut *conn)
        .await?;
        for row in mem_rows {
            let mem_id: String = row.try_get("memory_id")?;
            let owner_id: String = row.try_get("owner_principal_id")?;
            let rev = u64::try_from(row.try_get::<i64, _>("revision")?).unwrap_or(1);
            let pv = u64::try_from(row.try_get::<i64, _>("policy_version")?).unwrap_or(1);
            sqlx::query(
                "UPDATE memories
                 SET subject = '[forgotten]',
                     content = '[forgotten]',
                     visibility = 'deleted',
                     status = 'forgotten',
                     excluded_from_recall = 1,
                     revision = ?,
                     policy_version = ?,
                     updated_at = ?,
                     updated_by_principal_id = ?
                 WHERE memory_id = ?",
            )
            .bind(i64::try_from(rev.saturating_add(1)).unwrap_or(i64::MAX))
            .bind(i64::try_from(pv.saturating_add(1)).unwrap_or(i64::MAX))
            .bind(now_iso)
            .bind(&owner_id)
            .bind(&mem_id)
            .execute(&mut *conn)
            .await?;
        }
    }

    if schema_version >= 7 {
        sqlx::query("DELETE FROM room_chart_snapshots WHERE room_id = ?")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM room_chart_snapshot_idempotency WHERE room_id = ?")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;
    }
    if schema_version >= 8 {
        let _ = crate::documents::purge_room_document_rows_tx(conn, room_id).await?;
    }
    if schema_version >= 9 {
        sqlx::query("DELETE FROM document_blob_gc_queue")
            .execute(&mut *conn)
            .await?;
    }
    if schema_version >= 10 {
        let _ = crate::thesis_journal::purge_room_theses_tx(conn, room_id).await?;
    }
    if schema_version >= 11 {
        sqlx::query("DELETE FROM compiled_brief_idempotency WHERE room_id = ?1")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM compiled_briefs WHERE room_id = ?1")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;
    }
    if schema_version >= 12 {
        sqlx::query("DELETE FROM room_catalyst_heartbeat_idempotency WHERE room_id = ?1")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM catalyst_heartbeat_runs WHERE room_id = ?1")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM room_catalyst_heartbeats WHERE room_id = ?1")
            .bind(room_id)
            .execute(&mut *conn)
            .await?;
    }

    // 4. Retain only a minimal non-content tombstone for the excluded temp room.
    sqlx::query(
        "INSERT OR IGNORE INTO room_tombstones (room_id, expired_at, purged_at, policy_reason)
         VALUES (?, ?, ?, ?)",
    )
    .bind(room_id)
    .bind(expires_at)
    .bind(now_iso)
    .bind(BACKUP_EXCLUDED_ROOM_REASON)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE room_tombstones SET purged_at = COALESCE(purged_at, ?) WHERE room_id = ?")
        .bind(now_iso)
        .bind(room_id)
        .execute(&mut *conn)
        .await?;

    Ok(())
}

async fn rebuild_memories_fts_live_only(
    conn: &mut SqliteConnection,
) -> Result<(), EncryptedBackupError> {
    sqlx::query("INSERT INTO memories_fts(memories_fts) VALUES ('delete-all')")
        .execute(&mut *conn)
        .await?;
    let rows = sqlx::query(
        "SELECT memory_rowid, subject, content
         FROM memories
         WHERE status NOT IN ('forgetting', 'forgotten')
         ORDER BY memory_rowid ASC",
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in rows {
        let rowid: i64 = row.try_get("memory_rowid")?;
        let subject: String = row.try_get("subject")?;
        let content: String = row.try_get("content")?;
        sqlx::query("INSERT INTO memories_fts (rowid, subject, content) VALUES (?, ?, ?)")
            .bind(rowid)
            .bind(&subject)
            .bind(&content)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

async fn assert_no_temporary_room_content(
    pool: &SqlitePool,
    schema_version: u32,
) -> Result<(), EncryptedBackupError> {
    if schema_version < 4 {
        return Ok(());
    }
    let active_temp: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_settings
         WHERE room_kind = 'temporary' AND room_status <> 'expired'",
    )
    .fetch_one(pool)
    .await?;
    if active_temp > 0 {
        return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
            "backup snapshot contains {active_temp} non-expired temporary room(s)"
        )));
    }
    let temp_messages: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_messages rm
         JOIN room_settings rs ON rs.room_id = rm.room_id
         WHERE rs.room_kind = 'temporary'",
    )
    .fetch_one(pool)
    .await?;
    if temp_messages > 0 {
        return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
            "backup snapshot contains {temp_messages} temporary-room message(s)"
        )));
    }
    let temp_docs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_search_documents d
         JOIN room_settings rs ON rs.room_id = d.room_id
         WHERE rs.room_kind = 'temporary'",
    )
    .fetch_one(pool)
    .await?;
    if temp_docs > 0 {
        return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
            "backup snapshot contains {temp_docs} temporary-room search document(s)"
        )));
    }
    let temp_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM durable_events e
         JOIN room_settings rs ON rs.room_id = e.room_id
         WHERE rs.room_kind = 'temporary'",
    )
    .fetch_one(pool)
    .await?;
    if temp_events > 0 {
        return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
            "backup snapshot contains {temp_events} temporary-room durable event(s)"
        )));
    }
    if schema_version >= 7 {
        let temp_snapshots: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_chart_snapshots s
             JOIN room_settings rs ON rs.room_id = s.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_snapshots > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_snapshots} temporary-room chart snapshot(s)"
            )));
        }
        let temp_snapshot_idem: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_chart_snapshot_idempotency i
             JOIN room_settings rs ON rs.room_id = i.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_snapshot_idem > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_snapshot_idem} temporary-room chart snapshot idempotency row(s)"
            )));
        }
    }
    if schema_version >= 8 {
        let temp_docs_vault: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM documents d
             JOIN room_settings rs ON rs.room_id = d.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_docs_vault > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_docs_vault} temporary-room vault document(s)"
            )));
        }
    }
    if schema_version >= 9 {
        let temp_doc_chunks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM document_chunks c
             JOIN room_settings rs ON rs.room_id = c.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_doc_chunks > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_doc_chunks} temporary-room document chunk(s)"
            )));
        }
    }
    if schema_version >= 10 {
        let temp_theses: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thesis_entries t
             JOIN room_settings rs ON rs.room_id = t.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_theses > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_theses} temporary-room thesis journal entr(y/ies)"
            )));
        }
        let temp_thesis_idem: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thesis_idempotency i
             JOIN room_settings rs ON rs.room_id = i.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_thesis_idem > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_thesis_idem} temporary-room thesis idempotency row(s)"
            )));
        }
    }
    if schema_version >= 11 {
        let temp_briefs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM compiled_briefs b
             JOIN room_settings rs ON rs.room_id = b.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_briefs > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_briefs} temporary-room compiled brief(s)"
            )));
        }
        let temp_brief_idem: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM compiled_brief_idempotency i
             JOIN room_settings rs ON rs.room_id = i.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_brief_idem > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_brief_idem} temporary-room compiled brief idempotency row(s)"
            )));
        }
    }
    if schema_version >= 12 {
        let temp_hb_cfg: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_catalyst_heartbeats h
             JOIN room_settings rs ON rs.room_id = h.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_hb_cfg > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_hb_cfg} temporary-room catalyst heartbeat config row(s)"
            )));
        }
        let temp_hb_runs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM catalyst_heartbeat_runs r
             JOIN room_settings rs ON rs.room_id = r.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_hb_runs > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_hb_runs} temporary-room catalyst heartbeat run row(s)"
            )));
        }
        let temp_hb_idem: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_catalyst_heartbeat_idempotency i
             JOIN room_settings rs ON rs.room_id = i.room_id
             WHERE rs.room_kind = 'temporary'",
        )
        .fetch_one(pool)
        .await?;
        if temp_hb_idem > 0 {
            return Err(EncryptedBackupError::TemporaryRoomLeakDetected(format!(
                "backup snapshot contains {temp_hb_idem} temporary-room catalyst heartbeat idempotency row(s)"
            )));
        }
    }
    Ok(())
}

// ============================================================================
// Fail-closed existing privacy-journal pre-check
// ============================================================================

async fn open_existing_verified_journal(
    journal_path: &Path,
) -> Result<(PrivacyJournal, JournalIntegrityReport), EncryptedBackupError> {
    let meta = match fs::symlink_metadata(journal_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(EncryptedBackupError::MissingPrivacyJournal(
                journal_path.to_path_buf(),
            ));
        }
        Err(err) => return Err(EncryptedBackupError::Io(err)),
    };

    if meta.file_type().is_symlink() {
        return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(
            "privacy journal path must not be a symlink".to_owned(),
        ));
    }
    if !meta.is_file() {
        return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(
            "privacy journal path must be a regular file".to_owned(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.nlink() != 1 {
            return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(
                "privacy journal must have exactly one hard link".to_owned(),
            ));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(format!(
                "privacy journal mode {mode:04o} violates required 0600"
            )));
        }
    }

    // Validate SQLite header BEFORE opening via PrivacyJournal::open so a
    // zero-byte or garbage file can never be silently initialized into an empty journal.
    if meta.len() < 100 {
        return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(
            "privacy journal file is empty or truncated".to_owned(),
        ));
    }
    {
        let mut file = open_nofollow_readonly(journal_path)?;
        let mut hdr = [0u8; 16];
        file.read_exact(&mut hdr).map_err(|_| {
            EncryptedBackupError::UntrustworthyPrivacyJournal(
                "unable to read privacy journal SQLite header".to_owned(),
            )
        })?;
        if &hdr != SQLITE_HEADER_MAGIC {
            return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(
                "privacy journal file is not a valid SQLite database".to_owned(),
            ));
        }
    }

    // Read-only structural & trigger verification before PrivacyJournal::open.
    let ro_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(journal_path)
                .read_only(true),
        )
        .await
        .map_err(|err| {
            EncryptedBackupError::UntrustworthyPrivacyJournal(format!(
                "cannot open privacy journal read-only: {err}"
            ))
        })?;

    let precheck = async {
        let qc: String = sqlx::query_scalar("PRAGMA quick_check")
            .fetch_one(&ro_pool)
            .await?;
        if qc != "ok" {
            return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(format!(
                "SQLite quick_check failed: {qc}"
            )));
        }
        let has_meta: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'journal_meta'",
        )
        .fetch_one(&ro_pool)
        .await?;
        let has_entries: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'journal_entries'",
        )
        .fetch_one(&ro_pool)
        .await?;
        if has_meta != 1 || has_entries != 1 {
            return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(
                "privacy journal schema tables are missing".to_owned(),
            ));
        }
        let format_val: Option<String> =
            sqlx::query_scalar("SELECT value FROM journal_meta WHERE key = 'journal_format'")
                .fetch_optional(&ro_pool)
                .await?;
        if format_val.as_deref() != Some(PRIVACY_JOURNAL_FORMAT) {
            return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(
                "privacy journal format marker is missing or invalid".to_owned(),
            ));
        }
        let version_val: Option<String> =
            sqlx::query_scalar("SELECT value FROM journal_meta WHERE key = 'schema_version'")
                .fetch_optional(&ro_pool)
                .await?;
        if version_val.as_deref() != Some(&PRIVACY_JOURNAL_SCHEMA_VERSION.to_string()) {
            return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(
                "privacy journal schema version is missing or unsupported".to_owned(),
            ));
        }
        for trigger in [
            "journal_entries_append_only_update",
            "journal_entries_append_only_delete",
            "journal_entries_no_replace_insert",
        ] {
            let exists: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'trigger' AND name = ?",
            )
            .bind(trigger)
            .fetch_one(&ro_pool)
            .await?;
            if exists != 1 {
                return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(format!(
                    "required append-only journal trigger {trigger} is missing"
                )));
            }
        }
        Ok(())
    }
    .await;

    ro_pool.close().await;
    precheck?;

    let journal = PrivacyJournal::open(journal_path)
        .await
        .map_err(|err| EncryptedBackupError::UntrustworthyPrivacyJournal(err.to_string()))?;
    let report = match journal.verify_integrity().await {
        Ok(report) => report,
        Err(err) => {
            journal.close().await;
            return Err(EncryptedBackupError::UntrustworthyPrivacyJournal(
                err.to_string(),
            ));
        }
    };

    Ok((journal, report))
}

// ============================================================================
// Cryptography (HKDF-SHA256 + XChaCha20Poly1305)
// ============================================================================

fn derive_archive_key(
    master_key: &BackupMasterKey,
    salt: &[u8; SALT_LEN],
) -> Result<Zeroizing<[u8; 32]>, EncryptedBackupError> {
    let hk = Hkdf::<Sha256>::new(Some(salt), master_key.as_bytes());
    let mut derived = Zeroizing::new([0u8; 32]);
    hk.expand(HKDF_INFO, &mut *derived).map_err(|_| {
        EncryptedBackupError::InvalidKeyMaterial("HKDF-SHA256 key expansion failed")
    })?;
    Ok(derived)
}

fn seal_archive(
    header: &EncryptedBackupHeader,
    plaintext: &[u8],
    master_key: &BackupMasterKey,
    salt: &[u8; SALT_LEN],
    nonce: &[u8; NONCE_LEN],
) -> Result<Vec<u8>, EncryptedBackupError> {
    let header_json = serde_json::to_vec(header)
        .map_err(|err| EncryptedBackupError::MalformedArchive(err.to_string()))?;
    if header_json.len() > MAX_HEADER_BYTES {
        return Err(EncryptedBackupError::MalformedArchive(
            "serialized archive header exceeds maximum allowed size".to_owned(),
        ));
    }
    let header_len = u32::try_from(header_json.len())
        .map_err(|_| EncryptedBackupError::MalformedArchive("header length overflow".to_owned()))?;

    let mut aad = Vec::with_capacity(ARCHIVE_PREFIX_LEN + header_json.len());
    aad.extend_from_slice(&ARCHIVE_MAGIC);
    aad.extend_from_slice(&header_len.to_be_bytes());
    aad.extend_from_slice(&header_json);

    let derived = derive_archive_key(master_key, salt)?;
    let cipher = XChaCha20Poly1305::new(Key::from_slice(&*derived));
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| EncryptedBackupError::AuthenticationFailed)?;

    let mut out = Vec::with_capacity(aad.len() + ciphertext.len());
    out.extend_from_slice(&aad);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn parse_archive_envelope(
    raw: &[u8],
) -> Result<(EncryptedBackupHeader, &[u8], &[u8]), EncryptedBackupError> {
    if raw.len() < ARCHIVE_PREFIX_LEN + AEAD_TAG_LEN {
        return Err(EncryptedBackupError::MalformedArchive(
            "archive is truncated below minimum envelope size".to_owned(),
        ));
    }
    if raw[..8] != ARCHIVE_MAGIC {
        return Err(EncryptedBackupError::MalformedArchive(
            "archive magic or format version is unrecognized".to_owned(),
        ));
    }
    let header_len = u32::from_be_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
    if header_len == 0 || header_len > MAX_HEADER_BYTES {
        return Err(EncryptedBackupError::MalformedArchive(
            "archive header length is out of bounds".to_owned(),
        ));
    }
    let header_end = ARCHIVE_PREFIX_LEN.checked_add(header_len).ok_or_else(|| {
        EncryptedBackupError::MalformedArchive("header bounds overflow".to_owned())
    })?;
    if raw.len() < header_end + AEAD_TAG_LEN {
        return Err(EncryptedBackupError::MalformedArchive(
            "archive ciphertext is truncated".to_owned(),
        ));
    }

    let aad = &raw[..header_end];
    let header_slice = &raw[ARCHIVE_PREFIX_LEN..header_end];
    let ciphertext = &raw[header_end..];

    let header: EncryptedBackupHeader = serde_json::from_slice(header_slice).map_err(|err| {
        EncryptedBackupError::MalformedArchive(format!("invalid archive header JSON: {err}"))
    })?;
    validate_header_fields(&header, ciphertext.len())?;

    Ok((header, aad, ciphertext))
}

fn validate_header_fields(
    header: &EncryptedBackupHeader,
    ciphertext_len: usize,
) -> Result<(), EncryptedBackupError> {
    if header.format != ENCRYPTED_BACKUP_FORMAT {
        return Err(EncryptedBackupError::MalformedArchive(format!(
            "unsupported backup format {:?}",
            header.format
        )));
    }
    if header.aead != ENCRYPTED_BACKUP_AEAD {
        return Err(EncryptedBackupError::MalformedArchive(format!(
            "unsupported backup AEAD {:?}",
            header.aead
        )));
    }
    if header.kdf != ENCRYPTED_BACKUP_KDF {
        return Err(EncryptedBackupError::MalformedArchive(format!(
            "unsupported backup KDF {:?}",
            header.kdf
        )));
    }
    if !matches!(header.mode.as_str(), "synthetic" | "live") {
        return Err(EncryptedBackupError::MalformedArchive(format!(
            "invalid backup mode {:?}",
            header.mode
        )));
    }
    if header.schema_version == 0 || header.schema_version > STORE_SCHEMA_VERSION {
        return Err(EncryptedBackupError::MalformedArchive(format!(
            "unsupported backup schema version {}",
            header.schema_version
        )));
    }
    validate_retention_days(header.retention_days)?;
    let _ = parse_utc_rfc3339(&header.created_at)?;
    let _ = parse_utc_rfc3339(&header.expires_at)?;
    if decode_hex_exact::<SALT_LEN>(&header.salt_hex).is_err() {
        return Err(EncryptedBackupError::MalformedArchive(
            "invalid salt_hex in archive header".to_owned(),
        ));
    }
    if decode_hex_exact::<NONCE_LEN>(&header.nonce_hex).is_err() {
        return Err(EncryptedBackupError::MalformedArchive(
            "invalid nonce_hex in archive header".to_owned(),
        ));
    }
    if decode_hex_exact::<32>(&header.plaintext_sha256).is_err() {
        return Err(EncryptedBackupError::MalformedArchive(
            "invalid plaintext_sha256 in archive header".to_owned(),
        ));
    }
    let expected_ct_len = usize::try_from(header.plaintext_bytes)
        .ok()
        .and_then(|n| n.checked_add(AEAD_TAG_LEN));
    if expected_ct_len != Some(ciphertext_len) {
        return Err(EncryptedBackupError::MalformedArchive(
            "ciphertext length does not match authenticated header plaintext_bytes + AEAD tag"
                .to_owned(),
        ));
    }
    Ok(())
}

fn open_archive(
    raw: &[u8],
    master_key: &BackupMasterKey,
) -> Result<(EncryptedBackupHeader, Zeroizing<Vec<u8>>), EncryptedBackupError> {
    let (header, aad, ciphertext) = parse_archive_envelope(raw)?;
    let salt = decode_hex_exact::<SALT_LEN>(&header.salt_hex)
        .map_err(|_| EncryptedBackupError::MalformedArchive("invalid salt_hex".to_owned()))?;
    let nonce = decode_hex_exact::<NONCE_LEN>(&header.nonce_hex)
        .map_err(|_| EncryptedBackupError::MalformedArchive("invalid nonce_hex".to_owned()))?;

    let derived = derive_archive_key(master_key, &salt)?;
    let cipher = XChaCha20Poly1305::new(Key::from_slice(&*derived));
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| EncryptedBackupError::AuthenticationFailed)?,
    );

    if plaintext.len() as u64 != header.plaintext_bytes {
        return Err(EncryptedBackupError::IntegrityMismatch(
            "decrypted plaintext byte count does not match header".to_owned(),
        ));
    }
    let computed_sha = sha256_hex(&plaintext);
    if computed_sha != header.plaintext_sha256 {
        return Err(EncryptedBackupError::IntegrityMismatch(
            "decrypted plaintext SHA-256 does not match header".to_owned(),
        ));
    }

    Ok((header, plaintext))
}

// ============================================================================
// Credential canary scanner
// ============================================================================

fn assert_no_credential_canaries(
    bytes: &[u8],
    extra_markers: &[String],
) -> Result<(), EncryptedBackupError> {
    for marker in BUILTIN_CREDENTIAL_CANARY_MARKERS {
        if contains_subslice(bytes, marker.as_bytes()) {
            return Err(EncryptedBackupError::CredentialLeakDetected(
                "detected forbidden credential marker in backup payload".to_owned(),
            ));
        }
    }
    for marker in extra_markers {
        if marker.is_empty() {
            continue;
        }
        if contains_subslice(bytes, marker.as_bytes()) {
            return Err(EncryptedBackupError::CredentialLeakDetected(
                "detected supplied credential canary marker in backup payload".to_owned(),
            ));
        }
    }
    Ok(())
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

// ============================================================================
// Filesystem safety, permissions & staging helpers
// ============================================================================

struct PrivateStagingDir {
    path: PathBuf,
}

impl PrivateStagingDir {
    fn create(anchor: &Path, purpose: &str) -> Result<Self, EncryptedBackupError> {
        let parent = match anchor.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        validate_real_directory(parent, "staging parent directory")?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for attempt in 0..32_u8 {
            let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir_path = parent.join(format!(
                ".tq-{purpose}-{}-{nonce}-{seq}-{attempt}",
                std::process::id()
            ));
            #[cfg(unix)]
            let res = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700).create(&dir_path)
            };
            #[cfg(not(unix))]
            let res = fs::create_dir(&dir_path);
            match res {
                Ok(()) => return Ok(Self { path: dir_path }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(EncryptedBackupError::Io(err)),
            }
        }
        Err(EncryptedBackupError::UnsafePath(format!(
            "cannot create private {purpose} staging directory"
        )))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for PrivateStagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn validate_retention_days(days: u32) -> Result<(), EncryptedBackupError> {
    if days == 0 || days > DEFAULT_BACKUP_RETENTION_DAYS {
        return Err(EncryptedBackupError::InvalidRetentionDays(days));
    }
    Ok(())
}

fn validate_real_directory(path: &Path, label: &str) -> Result<(), EncryptedBackupError> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        EncryptedBackupError::UnsafePath(format!("{label} is missing or inaccessible: {err}"))
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(EncryptedBackupError::UnsafePath(format!(
            "{label} must be a real directory, not a symlink or file"
        )));
    }
    Ok(())
}

fn validate_source_store_path(path: &Path) -> Result<(), EncryptedBackupError> {
    if path.file_name().and_then(|n| n.to_str()) == Some(PRIVACY_JOURNAL_FILENAME) {
        return Err(EncryptedBackupError::UnsafePath(
            "privacy-journal.sqlite3 must remain independent and cannot be backed up as a store"
                .to_owned(),
        ));
    }
    let meta = fs::symlink_metadata(path).map_err(|err| {
        EncryptedBackupError::UnsafePath(format!("source store is missing or inaccessible: {err}"))
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(EncryptedBackupError::UnsafePath(
            "source store must be a regular file, not a symlink or directory".to_owned(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(EncryptedBackupError::UnsafePath(
                "source store must have exactly one hard link".to_owned(),
            ));
        }
    }
    validate_store_sidecars_safe(path)?;
    Ok(())
}

fn validate_store_sidecars_safe(path: &Path) -> Result<(), EncryptedBackupError> {
    for suffix in SQLITE_SIDECARS {
        let sidecar = append_suffix(path, suffix);
        match fs::symlink_metadata(&sidecar) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(EncryptedBackupError::Io(err)),
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(EncryptedBackupError::UnsafePath(format!(
                        "SQLite sidecar {suffix} must be a regular file, not a symlink"
                    )));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() != 1 {
                        return Err(EncryptedBackupError::UnsafePath(format!(
                            "SQLite sidecar {suffix} must have exactly one hard link"
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_new_archive_destination(
    source_store: &Path,
    destination: &Path,
) -> Result<(), EncryptedBackupError> {
    if destination.file_name().and_then(|n| n.to_str()) == Some(PRIVACY_JOURNAL_FILENAME) {
        return Err(EncryptedBackupError::UnsafePath(
            "backup destination cannot overwrite privacy-journal.sqlite3".to_owned(),
        ));
    }
    if let Some(parent) = destination.parent() {
        if !parent.as_os_str().is_empty() {
            validate_real_directory(parent, "backup destination directory")?;
        }
    }
    match fs::symlink_metadata(destination) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Ok(_) => {
            return Err(EncryptedBackupError::UnsafePath(format!(
                "backup destination {} already exists; refusing to overwrite",
                destination.display()
            )));
        }
        Err(err) => return Err(EncryptedBackupError::Io(err)),
    }
    if let (Ok(src_canon), Some(dst_parent)) =
        (fs::canonicalize(source_store), destination.parent())
    {
        if let Ok(dst_parent_canon) = fs::canonicalize(dst_parent) {
            if let Some(name) = destination.file_name() {
                if dst_parent_canon.join(name) == src_canon {
                    return Err(EncryptedBackupError::UnsafePath(
                        "backup destination cannot equal the source store path".to_owned(),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_restore_paths(
    backup_path: &Path,
    target_store_path: &Path,
    journal_path: &Path,
) -> Result<(), EncryptedBackupError> {
    if target_store_path.file_name().and_then(|n| n.to_str()) == Some(PRIVACY_JOURNAL_FILENAME) {
        return Err(EncryptedBackupError::UnsafePath(
            "restore target cannot overwrite privacy-journal.sqlite3".to_owned(),
        ));
    }
    if let Some(parent) = target_store_path.parent() {
        if !parent.as_os_str().is_empty() {
            validate_real_directory(parent, "restore target directory")?;
        }
    }
    let backup_canon = fs::canonicalize(backup_path)?;
    let journal_canon = fs::canonicalize(journal_path)?;
    if backup_canon == journal_canon {
        return Err(EncryptedBackupError::UnsafePath(
            "backup archive and privacy journal cannot be the same file".to_owned(),
        ));
    }
    if let Some(parent) = target_store_path.parent() {
        if let Ok(parent_canon) = fs::canonicalize(parent) {
            if let Some(name) = target_store_path.file_name() {
                let target_resolved = parent_canon.join(name);
                if target_resolved == backup_canon {
                    return Err(EncryptedBackupError::UnsafePath(
                        "restore target cannot equal the encrypted backup archive".to_owned(),
                    ));
                }
                if target_resolved == journal_canon {
                    return Err(EncryptedBackupError::UnsafePath(
                        "restore target cannot equal the independent privacy journal".to_owned(),
                    ));
                }
            }
        }
    }
    if let Ok(meta) = fs::symlink_metadata(target_store_path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(EncryptedBackupError::UnsafePath(
                "restore target must be a regular file, not a symlink or directory".to_owned(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return Err(EncryptedBackupError::UnsafePath(
                    "restore target must have exactly one hard link".to_owned(),
                ));
            }
        }
    }
    validate_store_sidecars_safe(target_store_path)?;
    Ok(())
}

fn open_nofollow_readonly(path: &Path) -> Result<File, EncryptedBackupError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    options.open(path).map_err(|err| {
        #[cfg(unix)]
        if err.raw_os_error() == Some(libc::ELOOP) {
            return EncryptedBackupError::UnsafePath(format!(
                "refusing to follow symlink at {}",
                path.display()
            ));
        }
        EncryptedBackupError::Io(err)
    })
}

fn read_private_archive_file(path: &Path) -> Result<Vec<u8>, EncryptedBackupError> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(EncryptedBackupError::UnsafePath(
            "encrypted backup archive must be a regular file, not a symlink".to_owned(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.nlink() != 1 {
            return Err(EncryptedBackupError::UnsafePath(
                "encrypted backup archive must have exactly one hard link".to_owned(),
            ));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(EncryptedBackupError::InsecurePermissions(format!(
                "encrypted backup mode {mode:04o} violates required 0600"
            )));
        }
    }
    if meta.len() > MAX_ARCHIVE_BYTES {
        return Err(EncryptedBackupError::MalformedArchive(
            "encrypted backup exceeds maximum supported archive size".to_owned(),
        ));
    }

    let mut file = open_nofollow_readonly(path)?;
    let fd_meta = file.metadata()?;
    if !fd_meta.is_file() || fd_meta.len() > MAX_ARCHIVE_BYTES {
        return Err(EncryptedBackupError::UnsafePath(
            "encrypted backup changed while opening".to_owned(),
        ));
    }
    let mut buf = Vec::with_capacity(fd_meta.len() as usize);
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

fn write_private_file_durable(path: &Path, data: &[u8]) -> Result<(), EncryptedBackupError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = options.open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn tighten_file_0600(path: &Path) -> Result<(), EncryptedBackupError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = open_nofollow_readonly(path)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn publish_no_replace(staged: &Path, destination: &Path) -> Result<(), EncryptedBackupError> {
    fs::hard_link(staged, destination).map_err(|err| {
        if err.kind() == io::ErrorKind::AlreadyExists {
            EncryptedBackupError::UnsafePath(format!(
                "backup destination {} was created concurrently",
                destination.display()
            ))
        } else {
            EncryptedBackupError::Io(err)
        }
    })?;
    fs::remove_file(staged)?;
    Ok(())
}

async fn retain_pre_restore_recovery(
    target_store: &Path,
    now: DateTime<Utc>,
) -> Result<PathBuf, EncryptedBackupError> {
    let parent = target_store
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = target_store
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("store.sqlite3");
    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let recovery_name = format!(
        "{stem}.pre-restore-{}-{}-{seq}.sqlite3",
        now.format("%Y%m%dT%H%M%SZ"),
        std::process::id()
    );
    let recovery_path = parent.join(recovery_name);

    // If the existing store is a healthy WAL SQLite database, capture a
    // consistent single-file recovery snapshot via VACUUM INTO; otherwise fall
    // back to copying the raw bytes so damaged stores are still preserved.
    let mut captured_via_vacuum = false;
    if let Some(recovery_str) = recovery_path.to_str() {
        if let Ok(pool) = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(target_store)
                    .read_only(true),
            )
            .await
        {
            if sqlx::query("VACUUM INTO ?")
                .bind(recovery_str)
                .execute(&pool)
                .await
                .is_ok()
            {
                captured_via_vacuum = true;
            }
            pool.close().await;
        }
    }

    if captured_via_vacuum {
        tighten_file_0600(&recovery_path)?;
    } else {
        let mut src = open_nofollow_readonly(target_store)?;
        let mut bytes = Vec::new();
        src.read_to_end(&mut bytes)?;
        write_private_file_durable(&recovery_path, &bytes)?;
    }
    sync_parent_dir(&recovery_path)?;
    Ok(recovery_path)
}

fn remove_sqlite_sidecars(db_path: &Path) -> Result<(), EncryptedBackupError> {
    for suffix in SQLITE_SIDECARS {
        let sidecar = append_suffix(db_path, suffix);
        match fs::symlink_metadata(&sidecar) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(EncryptedBackupError::Io(err)),
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(EncryptedBackupError::UnsafePath(format!(
                        "refusing to remove unsafe SQLite sidecar {}",
                        sidecar.display()
                    )));
                }
                fs::remove_file(&sidecar)?;
            }
        }
    }
    Ok(())
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn sync_file(path: &Path) -> Result<(), EncryptedBackupError> {
    let file = open_nofollow_readonly(path)?;
    file.sync_all()?;
    Ok(())
}

fn sync_parent_dir(path: &Path) -> Result<(), EncryptedBackupError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    sync_dir(parent)
}

fn sync_dir(dir: &Path) -> Result<(), EncryptedBackupError> {
    #[cfg(unix)]
    {
        let file = File::open(dir)?;
        let _ = file.sync_all();
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

// ============================================================================
// Encoding & time utilities
// ============================================================================

fn mode_str(mode: PolicyMode) -> &'static str {
    match mode {
        PolicyMode::Synthetic => "synthetic",
        PolicyMode::Live => "live",
    }
}

fn format_utc(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse_utc_rfc3339(raw: &str) -> Result<DateTime<Utc>, EncryptedBackupError> {
    if !raw.ends_with('Z') {
        return Err(EncryptedBackupError::MalformedArchive(
            "archive timestamp must be RFC 3339 UTC ending in Z".to_owned(),
        ));
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| {
            EncryptedBackupError::MalformedArchive("archive timestamp is invalid".to_owned())
        })
}

fn sha256_hex(bytes: &[u8]) -> String {
    encode_hex(&Sha256::digest(bytes))
}

fn derive_backup_id(plaintext_sha256: &str, salt: &[u8; SALT_LEN], created_iso: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:encrypted-backup-id:v1\0");
    hasher.update(plaintext_sha256.as_bytes());
    hasher.update(b"\0");
    hasher.update(salt);
    hasher.update(b"\0");
    hasher.update(created_iso.as_bytes());
    format!("bkp_{}", &encode_hex(&hasher.finalize())[..20])
}

fn encode_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_exact<const N: usize>(hex: &str) -> Result<[u8; N], ()> {
    if hex.len() != N * 2 {
        return Err(());
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; N];
    for i in 0..N {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Result<u8, ()> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(()),
    }
}

// ============================================================================
// Unit tests (`cargo test --locked --offline -p terminalq-store --lib encrypted_backup`)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deletion_journal::{
        AppendJournalEntryRequest, DeletionCoordinator, JournalReasonCode,
        default_journal_path_for_store,
    };
    use crate::startup::{SEED_OWNER_PRINCIPAL_ID, open_local};

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "tq-enc-backup-test-{label}-{}-{nonce}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create test dir");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                    .expect("chmod test dir");
            }
            Self { path }
        }

        fn join(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn test_master_key() -> BackupMasterKey {
        BackupMasterKey::from_bytes(b"unit-test-master-key-material-32bytes!".to_vec())
            .expect("valid test master key")
    }

    fn ts(raw: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(raw)
            .expect("valid RFC3339")
            .with_timezone(&Utc)
    }

    async fn seed_store_with_temp_room_and_memory(store_path: &Path) {
        let pool = open_local(store_path, true)
            .await
            .expect("open seeded local store");

        // Insert a temporary room with sensitive ephemeral message + search doc + memory.
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_temp_secret_01', ?, 'Confidential Temporary Room', '2026-06-01T10:00:00Z')",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert temp room");

        sqlx::query(
            "UPDATE room_settings
             SET room_kind = 'temporary',
                 room_status = 'active',
                 purpose = 'ephemeral private tax discussion',
                 backup_excluded = 1,
                 durable_memory_enabled = 0,
                 temporary_ttl_hours = 24,
                 purge_within_minutes = 60,
                 expires_at = '2026-06-02T10:00:00Z',
                 policy_revision = 1,
                 updated_at = '2026-06-01T10:00:00Z'
             WHERE room_id = 'room_temp_secret_01'",
        )
        .execute(&pool)
        .await
        .expect("configure temporary room settings");

        sqlx::query(
            "INSERT INTO room_messages (
                 contribution_id, room_id, room_seq, message_order, author_principal_id,
                 contribution_kind, body, created_at
             ) VALUES (
                 'msg_temp_001', 'room_temp_secret_01', 1, 1, ?,
                 'message', 'EPHEMERAL_TEMP_CANARY_998877', '2026-06-01T10:01:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert temp room message");

        sqlx::query(
            "INSERT INTO room_search_documents (
                 hit_id, room_id, kind, entity_id, room_seq,
                 author_principal_id, author_display_name, title, body, created_at
             ) VALUES (
                 'hit_temp_001', 'room_temp_secret_01', 'message', 'msg_temp_001', 1,
                 ?, 'Demo Owner', 'Temp Note', 'EPHEMERAL_TEMP_CANARY_998877', '2026-06-01T10:01:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert temp search doc");

        // Insert a persistent memory + a service binding with bot & room grants.
        sqlx::query(
            "INSERT INTO memories (
                 memory_id, owner_principal_id, subject, content, scope, visibility,
                 author_principal_id, capture_method, confidence, confirmation_status,
                 status, excluded_from_recall, version, revision, policy_version,
                 created_at, updated_at, updated_by_principal_id
             ) VALUES (
                 'mem_keep_001', ?, 'Risk Cap', 'Keep single-position weight below 8%',
                 'user_private', 'owner_private', ?, 'explicit_user_save', 1.0, 'confirmed',
                 'active', 0, 1, 1, 1,
                 '2026-06-01T10:00:00Z', '2026-06-01T10:00:00Z', ?
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert persistent memory");

        sqlx::query(
            "INSERT INTO memories (
                 memory_id, owner_principal_id, subject, content, scope, visibility,
                 author_principal_id, capture_method, confidence, confirmation_status,
                 status, excluded_from_recall, version, revision, policy_version,
                 created_at, updated_at, updated_by_principal_id
             ) VALUES (
                 'mem_forget_002', ?, 'Sensitive Tax Note', 'FORGOTTEN_SECRET_MEM_445566',
                 'user_private', 'owner_private', ?, 'explicit_user_save', 1.0, 'confirmed',
                 'active', 0, 1, 1, 1,
                 '2026-06-01T10:02:00Z', '2026-06-01T10:02:00Z', ?
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert memory to be forgotten later");

        sqlx::query(
            "INSERT INTO service_bindings (
                 binding_id, owner_principal_id, provider, account_ref, account_label,
                 granted_scopes_json, read_only, status, vault_ref, vault_status,
                 processing_policy_json, created_at, updated_at
             ) VALUES (
                 'bnd_port_001', ?, 'portfolio', 'synth-acct-core-01',
                 'Synthetic Core Portfolio (Read-Only)',
                 '[\"portfolio:read\"]', 1, 'connected', 'vlt_synth_portfolio_001', 'available',
                 '{\"local_only\":true}', '2026-06-01T10:00:00Z', '2026-06-01T10:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert service binding");

        sqlx::query(
            "INSERT INTO service_binding_bot_grants (
                 binding_id, bot_id, granted_scopes_json, granted_by_principal_id,
                 policy_version, created_at, updated_at
             ) VALUES (
                 'bnd_port_001', 'bot_analyst', '[\"portfolio:read\"]', ?,
                 1, '2026-06-01T10:00:00Z', '2026-06-01T10:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert bot grant");

        sqlx::query(
            "INSERT INTO service_binding_room_grants (
                 binding_id, room_id, granted_by_principal_id, policy_version, created_at
             ) VALUES (
                 'bnd_port_001', 'room_night_wire', ?, 1, '2026-06-01T10:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("insert room grant");

        pool.close().await;
    }

    #[test]
    fn master_key_redacts_debug_display_and_rejects_weak_inputs() {
        let key = test_master_key();
        assert_eq!(format!("{key:?}"), "[REDACTED]");
        assert_eq!(format!("{key}"), "[REDACTED]");
        assert!(BackupMasterKey::from_bytes(vec![1; 15]).is_err());
        assert!(BackupMasterKey::from_bytes(vec![0; 32]).is_err());
        assert!(BackupMasterKey::from_utf8_material("short").is_err());
        assert!(BackupMasterKey::from_utf8_material("valid-key-with-\0-nul-byte").is_err());
        let trimmed = BackupMasterKey::from_utf8_material("0123456789abcdef\r\n")
            .expect("trailing newline stripped");
        assert_eq!(trimmed.len(), 16);
    }

    #[tokio::test]
    async fn backup_encrypts_with_xchacha20poly1305_excludes_temp_rooms_and_rejects_tampering() {
        let dir = TestDir::new("create-verify");
        let store_path = dir.join("store.sqlite3");
        seed_store_with_temp_room_and_memory(&store_path).await;

        let backup_path = dir.join("backup-01.tqbak");
        let key = test_master_key();

        let receipt = create_encrypted_backup(
            &CreateEncryptedBackupRequest {
                source_store: store_path.clone(),
                destination: backup_path.clone(),
                mode: PolicyMode::Synthetic,
                retention_days: DEFAULT_BACKUP_RETENTION_DAYS,
                created_at: ts("2026-06-01T12:00:00Z"),
                canary_markers: vec!["synth_fictional_portfolio_001".to_owned()],
            },
            &key,
        )
        .await
        .expect("create encrypted backup");

        assert!(receipt.verified);
        assert_eq!(receipt.aead, ENCRYPTED_BACKUP_AEAD);
        assert_eq!(receipt.kdf, ENCRYPTED_BACKUP_KDF);
        assert_eq!(receipt.schema_version, STORE_SCHEMA_VERSION);
        assert_eq!(receipt.excluded_temporary_rooms, 1);
        assert_eq!(receipt.retention_days, 14);
        assert_eq!(receipt.expires_at, "2026-06-15T12:00:00Z");

        // Verify raw ciphertext archive contains zero plaintext SQLite header or temp room canary.
        let archive_raw = fs::read(&backup_path).expect("read archive");
        assert!(!contains_subslice(&archive_raw, SQLITE_HEADER_MAGIC));
        assert!(!contains_subslice(
            &archive_raw,
            b"EPHEMERAL_TEMP_CANARY_998877"
        ));
        assert!(!contains_subslice(
            &archive_raw,
            b"Keep single-position weight"
        ));

        // Verify decrypted SQLite bytes ALSO contain zero temporary room content.
        let (_, decrypted) = open_archive(&archive_raw, &key).expect("open archive");
        assert!(!contains_subslice(
            &decrypted,
            b"EPHEMERAL_TEMP_CANARY_998877"
        ));
        assert!(!contains_subslice(
            &decrypted,
            b"Confidential Temporary Room"
        ));
        assert!(!contains_subslice(
            &decrypted,
            b"ephemeral private tax discussion"
        ));
        assert!(contains_subslice(
            &decrypted,
            b"Keep single-position weight below 8%"
        ));

        // Wrong key must fail authentication.
        let wrong_key = BackupMasterKey::from_bytes(b"different-master-key-material-32b!".to_vec())
            .expect("wrong key");
        assert!(matches!(
            verify_encrypted_backup(&backup_path, &wrong_key, &[]).await,
            Err(EncryptedBackupError::AuthenticationFailed)
        ));

        // Flip a ciphertext byte -> must fail AEAD authentication.
        let tampered_ct = dir.join("tampered-ct.tqbak");
        let mut ct_bytes = archive_raw.clone();
        let last_idx = ct_bytes.len() - 1;
        ct_bytes[last_idx] ^= 0x01;
        write_private_file_durable(&tampered_ct, &ct_bytes).expect("write tampered ct");
        assert!(matches!(
            verify_encrypted_backup(&tampered_ct, &key, &[]).await,
            Err(EncryptedBackupError::AuthenticationFailed)
        ));

        // Tamper authenticated header metadata (e.g. retention_days) -> must fail AEAD authentication.
        let tampered_hdr = dir.join("tampered-hdr.tqbak");
        let mut hdr_bytes = archive_raw.clone();
        let needle = b"\"excluded_temporary_rooms\":1";
        let pos = hdr_bytes
            .windows(needle.len())
            .position(|w| w == needle)
            .expect("header field present");
        hdr_bytes[pos + needle.len() - 1] = b'0';
        write_private_file_durable(&tampered_hdr, &hdr_bytes).expect("write tampered hdr");
        assert!(matches!(
            verify_encrypted_backup(&tampered_hdr, &key, &[]).await,
            Err(EncryptedBackupError::AuthenticationFailed)
        ));
    }

    #[tokio::test]
    async fn prune_enforces_14_day_rolling_retention() {
        let dir = TestDir::new("prune");
        let store_path = dir.join("store.sqlite3");
        seed_store_with_temp_room_and_memory(&store_path).await;
        let backups_dir = dir.join("backups");
        fs::create_dir_all(&backups_dir).expect("backups dir");

        let key = test_master_key();
        let old_path = backups_dir.join("old.tqbak");
        let fresh_path = backups_dir.join("fresh.tqbak");

        create_encrypted_backup(
            &CreateEncryptedBackupRequest {
                source_store: store_path.clone(),
                destination: old_path.clone(),
                mode: PolicyMode::Synthetic,
                retention_days: 14,
                created_at: ts("2026-06-01T00:00:00Z"),
                canary_markers: Vec::new(),
            },
            &key,
        )
        .await
        .expect("create old backup");

        create_encrypted_backup(
            &CreateEncryptedBackupRequest {
                source_store: store_path.clone(),
                destination: fresh_path.clone(),
                mode: PolicyMode::Synthetic,
                retention_days: 14,
                created_at: ts("2026-06-10T00:00:00Z"),
                canary_markers: Vec::new(),
            },
            &key,
        )
        .await
        .expect("create fresh backup");

        let report =
            prune_encrypted_backups(&backups_dir, ts("2026-06-16T00:00:00Z"), 14).expect("prune");
        assert_eq!(report.pruned_count, 1);
        assert_eq!(report.retained_count, 1);
        assert!(!old_path.exists());
        assert!(fresh_path.exists());
    }

    #[tokio::test]
    async fn restore_reconciles_journal_before_activation_and_fails_closed_without_valid_journal() {
        let dir = TestDir::new("restore");
        let store_path = dir.join("store.sqlite3");
        let journal_path = default_journal_path_for_store(&store_path);
        seed_store_with_temp_room_and_memory(&store_path).await;

        let backup_path = dir.join("pre-deletion.tqbak");
        let key = test_master_key();

        create_encrypted_backup(
            &CreateEncryptedBackupRequest {
                source_store: store_path.clone(),
                destination: backup_path.clone(),
                mode: PolicyMode::Synthetic,
                retention_days: 14,
                created_at: ts("2026-06-01T12:00:00Z"),
                canary_markers: Vec::new(),
            },
            &key,
        )
        .await
        .expect("create pre-deletion backup");

        // Attempting restore when privacy-journal.sqlite3 is missing MUST fail closed
        // without creating or exposing a restored target store.
        let target_missing_journal = dir.join("restored-no-journal.sqlite3");
        let err = restore_encrypted_backup(
            &RestoreEncryptedBackupRequest {
                backup_path: backup_path.clone(),
                target_store_path: target_missing_journal.clone(),
                journal_path: journal_path.clone(),
                mode: PolicyMode::Synthetic,
                now: ts("2026-06-02T12:00:00Z"),
                canary_markers: Vec::new(),
            },
            &key,
        )
        .await
        .expect_err("restore without journal must fail closed");
        assert!(matches!(
            err,
            EncryptedBackupError::MissingPrivacyJournal(_)
        ));
        assert!(!target_missing_journal.exists());
        assert!(!journal_path.exists());

        // Now create an independent privacy journal recording deletions & revocations
        // that occurred AFTER the backup was taken.
        let journal = PrivacyJournal::open(&journal_path)
            .await
            .expect("open journal");
        let pool = open_local(&store_path, true).await.expect("reopen store");
        let coordinator =
            DeletionCoordinator::new(pool.clone(), journal.clone(), PolicyMode::Synthetic);
        coordinator
            .record_memory_forget_tombstone(
                SEED_OWNER_PRINCIPAL_ID,
                "mem_forget_002",
                "del_mem_forget_002",
                2,
                2,
                "2026-06-02T09:00:00Z",
            )
            .await
            .expect("record memory tombstone");
        coordinator
            .record_service_revocation(
                SEED_OWNER_PRINCIPAL_ID,
                "bnd_port_001",
                3,
                3,
                "2026-06-02T09:05:00Z",
            )
            .await
            .expect("record service revocation");
        journal
            .append_tombstone(AppendJournalEntryRequest {
                target_kind: JournalTargetKind::TemporaryRoom,
                target_id_digest: compute_resource_digest("room_temp_secret_01"),
                owner_principal_digest: compute_resource_digest(SEED_OWNER_PRINCIPAL_ID),
                deletion_id: Some("del_temp_room_01".to_owned()),
                policy_version: 4,
                revocation_epoch: 4,
                reason_code: JournalReasonCode::TemporaryRoomExpired,
                recorded_at: "2026-06-02T09:10:00Z".to_owned(),
            })
            .await
            .expect("record temp room tombstone");
        pool.close().await;
        journal.close().await;

        // Restore into a fresh target path using the valid current journal.
        let restored_path = dir.join("restored-store.sqlite3");
        let receipt = restore_encrypted_backup(
            &RestoreEncryptedBackupRequest {
                backup_path: backup_path.clone(),
                target_store_path: restored_path.clone(),
                journal_path: journal_path.clone(),
                mode: PolicyMode::Synthetic,
                now: ts("2026-06-02T12:00:00Z"),
                canary_markers: vec!["synth_fictional_portfolio_001".to_owned()],
            },
            &key,
        )
        .await
        .expect("reconciled restore succeeds");

        assert!(receipt.within_restore_sla);
        assert_eq!(receipt.restored_schema_version, STORE_SCHEMA_VERSION);
        assert_eq!(receipt.reconciliation.memories_scrubbed, 1);
        assert_eq!(receipt.reconciliation.service_bindings_revoked, 1);
        assert_eq!(receipt.reconciliation.bot_grants_revoked, 1);
        assert_eq!(receipt.reconciliation.room_grants_revoked, 1);
        assert!(
            receipt
                .preserved_owner_principals
                .contains(&SEED_OWNER_PRINCIPAL_ID.to_owned())
        );

        // Verify restored SQLite bytes contain zero forgotten memory content and
        // zero temporary-room content, while preserved persistent memory survived.
        let restored_raw = fs::read(&restored_path).expect("read restored db");
        assert!(!contains_subslice(
            &restored_raw,
            b"FORGOTTEN_SECRET_MEM_445566"
        ));
        assert!(!contains_subslice(
            &restored_raw,
            b"EPHEMERAL_TEMP_CANARY_998877"
        ));
        assert!(contains_subslice(
            &restored_raw,
            b"Keep single-position weight below 8%"
        ));

        // Tamper the journal (overwrite with truncated bytes) -> restore MUST fail closed.
        let bad_journal_path = dir.join("tampered-journal.sqlite3");
        write_private_file_durable(&bad_journal_path, b"not-a-valid-sqlite-journal")
            .expect("write bad journal");
        let target_bad = dir.join("restored-bad-journal.sqlite3");
        let bad_err = restore_encrypted_backup(
            &RestoreEncryptedBackupRequest {
                backup_path,
                target_store_path: target_bad.clone(),
                journal_path: bad_journal_path,
                mode: PolicyMode::Synthetic,
                now: ts("2026-06-02T12:05:00Z"),
                canary_markers: Vec::new(),
            },
            &key,
        )
        .await
        .expect_err("corrupt journal must fail closed");
        assert!(matches!(
            bad_err,
            EncryptedBackupError::UntrustworthyPrivacyJournal(_)
        ));
        assert!(!target_bad.exists());
    }

    #[tokio::test]
    async fn scrubs_and_detects_temporary_room_chart_snapshots() {
        let dir = TestDir::new("temp-chart-snapshot-scrub");
        let db_path = dir.join("store.sqlite3");
        let pool = open_local(&db_path, true).await.expect("open local v7");

        // Insert a temporary room with a pinned chart snapshot and idempotency record.
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_temp_snap1', ?1, 'Temp Snap Room', '2026-06-01T12:00:00Z')",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE room_settings
             SET room_kind = 'temporary', room_status = 'active',
                 expires_at = '2026-06-02T12:00:00Z',
                 backup_excluded = 1, durable_memory_enabled = 0,
                 updated_at = '2026-06-01T12:00:00Z'
             WHERE room_id = 'room_temp_snap1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO room_chart_snapshots (
                 snapshot_id, room_id, contribution_id, author_principal_id, view,
                 card_json, content_sha256, disclosure_id, created_at
             ) VALUES (
                 'snap_tmp1', 'room_temp_snap1', 'ctb_snap_tmp1', ?1, 'book_vs_caps',
                 '{\"secret\":\"TEMP_BOOK_LEAK_777\"}', '00', NULL, '2026-06-01T12:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO room_chart_snapshot_idempotency (
                 room_id, principal_id, idempotency_key, request_sha256, response_json, created_at
             ) VALUES (
                 'room_temp_snap1', ?1, 'tmp-idem-0001', '00',
                 '{\"secret\":\"TEMP_IDEM_LEAK_888\"}', '2026-06-01T12:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();

        // Leak detector catches surviving temporary-room snapshots before scrub.
        let leak = assert_no_temporary_room_content(&pool, STORE_SCHEMA_VERSION)
            .await
            .expect_err("active temp room snapshot must fail check");
        assert!(matches!(
            leak,
            EncryptedBackupError::TemporaryRoomLeakDetected(_)
        ));

        // Scrub removes both v7 chart snapshot tables cleanly.
        let mut conn = pool.acquire().await.unwrap();
        scrub_one_temporary_room_tx(
            &mut conn,
            STORE_SCHEMA_VERSION,
            "room_temp_snap1",
            "2026-06-02T12:00:00Z",
            1,
            "2026-06-02T12:00:00Z",
        )
        .await
        .unwrap();
        drop(conn);

        assert_no_temporary_room_content(&pool, STORE_SCHEMA_VERSION)
            .await
            .expect("temp room snapshots must be absent after scrub");
        let snap_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_chart_snapshots WHERE room_id = 'room_temp_snap1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let idem_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_chart_snapshot_idempotency WHERE room_id = 'room_temp_snap1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(snap_count, 0);
        assert_eq!(idem_count, 0);

        // Also confirm room_lifecycle::purge_room_content removes both v7 tables.
        sqlx::query(
            "INSERT INTO room_chart_snapshots (
                 snapshot_id, room_id, contribution_id, author_principal_id, view,
                 card_json, content_sha256, disclosure_id, created_at
             ) VALUES (
                 'snap_tmp2', 'room_temp_snap1', 'ctb_snap_tmp2', ?1, 'compare',
                 '{}', '00', NULL, '2026-06-01T12:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO room_chart_snapshot_idempotency (
                 room_id, principal_id, idempotency_key, request_sha256, response_json, created_at
             ) VALUES (
                 'room_temp_snap1', ?1, 'tmp-idem-0002', '00', '{}', '2026-06-01T12:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        crate::room_lifecycle::purge_room_content(
            &mut conn,
            &terminalq_domain::room::RoomId::parse("room_temp_snap1").unwrap(),
        )
        .await
        .unwrap();
        drop(conn);
        let snap_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_chart_snapshots WHERE room_id = 'room_temp_snap1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let idem_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_chart_snapshot_idempotency WHERE room_id = 'room_temp_snap1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(snap_after, 0);
        assert_eq!(idem_after, 0);
        pool.close().await;
    }

    #[tokio::test]
    async fn scrubs_and_detects_temporary_room_thesis_entries() {
        let dir = TestDir::new("temp-thesis-scrub");
        let db_path = dir.join("store.sqlite3");
        let pool = open_local(&db_path, true).await.unwrap();

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_temp_ths1', ?1, 'Temp Thesis Room', '2026-06-01T12:00:00Z')",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE room_settings
             SET room_kind = 'temporary',
                 room_status = 'active',
                 expires_at = '2026-06-02T12:00:00Z',
                 backup_excluded = 1,
                 durable_memory_enabled = 0,
                 updated_at = '2026-06-01T12:00:00Z'
             WHERE room_id = 'room_temp_ths1'",
        )
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO thesis_entries (
                 thesis_id, room_id, author_principal_id, ticker, topic, stance,
                 thesis_summary, invalidation_trigger, target_review_at,
                 review_status, revision, created_at, updated_at
             ) VALUES (
                 'ths_temp_0001', 'room_temp_ths1', ?1, 'NVDA', 'Temporary Thesis',
                 'hold', 'Temp summary', 'Temp trigger', '2026-07-01T12:00:00Z',
                 'upcoming', 1, '2026-06-01T12:00:00Z', '2026-06-01T12:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO thesis_idempotency (
                 room_id, principal_id, operation, idempotency_key,
                 request_sha256, response_json, created_at
             ) VALUES (
                 'room_temp_ths1', ?1, 'create', 'tmp-ths-idem-01',
                 '0000000000000000000000000000000000000000000000000000000000000000',
                 '{\"thesis_id\":\"ths_temp_0001\"}', '2026-06-01T12:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();

        // Mark room expired without scrubbing content yet so assert_no_temporary_room_content
        // specifically exercises the v10 thesis_entries check.
        sqlx::query(
            "UPDATE room_settings SET room_status = 'expired' WHERE room_id = 'room_temp_ths1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let leak = assert_no_temporary_room_content(&pool, STORE_SCHEMA_VERSION)
            .await
            .expect_err("surviving temp room thesis entry must trigger leak detector");
        assert!(matches!(
            leak,
            EncryptedBackupError::TemporaryRoomLeakDetected(_)
        ));

        let mut conn = pool.acquire().await.unwrap();
        scrub_one_temporary_room_tx(
            &mut conn,
            STORE_SCHEMA_VERSION,
            "room_temp_ths1",
            "2026-06-02T12:00:00Z",
            1,
            "2026-06-02T12:00:00Z",
        )
        .await
        .unwrap();
        drop(conn);

        assert_no_temporary_room_content(&pool, STORE_SCHEMA_VERSION)
            .await
            .expect("temp room thesis rows must be absent after scrub");
        let entries_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thesis_entries WHERE room_id = 'room_temp_ths1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let idem_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thesis_idempotency WHERE room_id = 'room_temp_ths1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(entries_after, 0);
        assert_eq!(idem_after, 0);
        pool.close().await;
    }

    #[tokio::test]
    async fn scrubs_and_detects_temporary_room_compiled_briefs() {
        let dir = TestDir::new("temp-compiled-brief-scrub");
        let db_path = dir.join("store.sqlite3");
        let pool = open_local(&db_path, true).await.unwrap();

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_temp_brf1', ?1, 'Temp Brief Room', '2026-06-01T12:00:00Z')",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE room_settings
             SET room_kind = 'temporary',
                 room_status = 'active',
                 expires_at = '2026-06-02T12:00:00Z',
                 backup_excluded = 1,
                 durable_memory_enabled = 0,
                 updated_at = '2026-06-01T12:00:00Z'
             WHERE room_id = 'room_temp_brf1'",
        )
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO compiled_briefs (
                 brief_id, room_id, version, supersedes_brief_id, title,
                 subject_tickers_json, compiled_by_principal_id, room_visibility,
                 redaction_mode, verdict, stance_label, bull_case_json,
                 dissent_bear_case_json, key_numbers_json, cited_sources_json,
                 open_risks_json, disclaimers_json, source_watermark_seq, compiled_at
             ) VALUES (
                 'brief_tmp_0001', 'room_temp_brf1', 1, NULL, 'Temp Brief',
                 '[\"NVDA\"]', ?1, 'owner_private',
                 'owner_room_unredacted', 'Hold pending data.', 'HOLD', '[]',
                 '[]', '[]', '[]',
                 '[]', '[\"Informational only.\"]', 1, '2026-06-01T12:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO compiled_brief_idempotency (
                 room_id, principal_id, idempotency_key,
                 request_sha256, response_json, created_at
             ) VALUES (
                 'room_temp_brf1', ?1, 'tmp-brf-idem-01',
                 '0000000000000000000000000000000000000000000000000000000000000000',
                 '{\"brief_id\":\"brief_tmp_0001\"}', '2026-06-01T12:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "UPDATE room_settings SET room_status = 'expired' WHERE room_id = 'room_temp_brf1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let leak = assert_no_temporary_room_content(&pool, STORE_SCHEMA_VERSION)
            .await
            .expect_err("surviving temp room compiled brief must trigger leak detector");
        assert!(matches!(
            leak,
            EncryptedBackupError::TemporaryRoomLeakDetected(_)
        ));

        let mut conn = pool.acquire().await.unwrap();
        scrub_one_temporary_room_tx(
            &mut conn,
            STORE_SCHEMA_VERSION,
            "room_temp_brf1",
            "2026-06-02T12:00:00Z",
            1,
            "2026-06-02T12:00:00Z",
        )
        .await
        .unwrap();
        drop(conn);

        assert_no_temporary_room_content(&pool, STORE_SCHEMA_VERSION)
            .await
            .expect("temp room compiled brief rows must be absent after scrub");
        let briefs_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM compiled_briefs WHERE room_id = 'room_temp_brf1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let idem_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM compiled_brief_idempotency WHERE room_id = 'room_temp_brf1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(briefs_after, 0);
        assert_eq!(idem_after, 0);
        pool.close().await;
    }

    #[tokio::test]
    async fn scrubs_and_detects_temporary_room_catalyst_heartbeats() {
        let dir = TestDir::new("temp-catalyst-heartbeat-scrub");
        let db_path = dir.join("store.sqlite3");
        let pool = open_local(&db_path, true).await.unwrap();

        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_temp_cat1', ?1, 'Temp Catalyst Room', '2026-06-01T12:00:00Z')",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE room_settings
             SET room_kind = 'temporary',
                 room_status = 'active',
                 expires_at = '2026-06-02T12:00:00Z',
                 backup_excluded = 1,
                 durable_memory_enabled = 0,
                 updated_at = '2026-06-01T12:00:00Z'
             WHERE room_id = 'room_temp_cat1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO catalyst_heartbeat_runs (
                 room_id, bot_id, catalyst_id, dedupe_key, status,
                 defer_reason, published_contribution_id, attempt_count,
                 first_seen_at, last_evaluated_at, completed_at
             ) VALUES (
                 'room_temp_cat1', 'bot_mara', 'cat_fomc_20260617', 'fomc:2026-06-17',
                 'deferred_quiet_hours', 'Deferred during quiet hours', NULL, 1,
                 '2026-06-01T12:00:00Z', '2026-06-01T12:00:00Z', NULL
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO room_catalyst_heartbeat_idempotency (
                 room_id, principal_id, idempotency_key,
                 request_sha256, response_json, created_at
             ) VALUES (
                 'room_temp_cat1', ?1, 'tmp-cat-idem-01',
                 '0000000000000000000000000000000000000000000000000000000000000000',
                 '{\"room_id\":\"room_temp_cat1\"}', '2026-06-01T12:00:00Z'
             )",
        )
        .bind(SEED_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "UPDATE room_settings SET room_status = 'expired' WHERE room_id = 'room_temp_cat1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let leak = assert_no_temporary_room_content(&pool, STORE_SCHEMA_VERSION)
            .await
            .expect_err("surviving temp room catalyst heartbeat rows must trigger leak detector");
        assert!(matches!(
            leak,
            EncryptedBackupError::TemporaryRoomLeakDetected(_)
        ));

        let mut conn = pool.acquire().await.unwrap();
        scrub_one_temporary_room_tx(
            &mut conn,
            STORE_SCHEMA_VERSION,
            "room_temp_cat1",
            "2026-06-02T12:00:00Z",
            1,
            "2026-06-02T12:00:00Z",
        )
        .await
        .unwrap();
        drop(conn);

        assert_no_temporary_room_content(&pool, STORE_SCHEMA_VERSION)
            .await
            .expect("temp room catalyst heartbeat rows must be absent after scrub");
        let cfg_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_catalyst_heartbeats WHERE room_id = 'room_temp_cat1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let runs_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM catalyst_heartbeat_runs WHERE room_id = 'room_temp_cat1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let idem_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM room_catalyst_heartbeat_idempotency WHERE room_id = 'room_temp_cat1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(cfg_after, 0);
        assert_eq!(runs_after, 0);
        assert_eq!(idem_after, 0);
        pool.close().await;
    }
}
