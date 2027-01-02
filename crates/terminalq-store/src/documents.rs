//! Content-addressed local document vault store (PRD-14 `T1401`).
//!
//! Stores uploaded bytes under `workspace/{mode}/data/documents/blobs/<hh>/<sha256>`
//! using SHA-256 reference counting inside SQLite (`document_blobs` + `documents`).
//! Enforces:
//! - Magic-byte validation (`%PDF-` for PDFs) and executable-signature rejection.
//! - Strict UTF-8, NUL-byte rejection, and RFC 4180 quote validation for CSV/Markdown/text.
//! - `25 MiB` per-file cap and `2 GiB` default configurable workspace vault quota.
//! - Symlink-safe (`O_NOFOLLOW | O_CLOEXEC`) atomic writes, reads, and unlinks.
//! - Path-traversal rejection on filenames and blob paths.

#![forbid(unsafe_code)]

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};

/// Maximum permitted size for a single document (`25 MiB`).
pub const MAX_DOCUMENT_BYTES: u64 = 25 * 1024 * 1024;
/// Default workspace-level document vault quota (`2 GiB`).
pub const DEFAULT_VAULT_CAP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Canonical license classification for user-uploaded vault documents.
pub const USER_SUPPLIED_LICENSE: &str = "user_supplied";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    Pdf,
    Csv,
    Markdown,
    PlainText,
}

impl DocumentKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Csv => "csv",
            Self::Markdown => "markdown",
            Self::PlainText => "plain_text",
        }
    }

    pub fn from_mime(mime_type: &str) -> Option<Self> {
        match mime_type {
            "application/pdf" => Some(Self::Pdf),
            "text/csv" => Some(Self::Csv),
            "text/markdown" => Some(Self::Markdown),
            "text/plain" => Some(Self::PlainText),
            _ => None,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pdf" => Some(Self::Pdf),
            "csv" => Some(Self::Csv),
            "markdown" => Some(Self::Markdown),
            "plain_text" => Some(Self::PlainText),
            _ => None,
        }
    }

    /// Canonical citation locator prefix shared across REST excerpts and bot tools
    /// (`p` for PDF pages; `r` for CSV rows and text/Markdown sections).
    pub const fn locator_prefix(self) -> char {
        match self {
            Self::Pdf => 'p',
            Self::Csv | Self::Markdown | Self::PlainText => 'r',
        }
    }

    /// Human-readable locator label matching `locator_prefix` (`p.<N>` / `r.<N>`).
    pub fn locator_label(self, page_or_row: u32) -> String {
        format!("{}.{page_or_row}", self.locator_prefix())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentScope {
    OwnerPrivate,
    RoomShared,
}

impl DocumentScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwnerPrivate => "owner_private",
            Self::RoomShared => "room_shared",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "owner_private" => Some(Self::OwnerPrivate),
            "room_shared" => Some(Self::RoomShared),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentExtractionStatus {
    Pending,
    Extracted,
    ImageOnlyNoText,
    Failed,
}

impl DocumentExtractionStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Extracted => "extracted",
            Self::ImageOnlyNoText => "image_only_no_text",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "extracted" => Some(Self::Extracted),
            "image_only_no_text" => Some(Self::ImageOnlyNoText),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredDocument {
    pub document_id: String,
    pub room_id: String,
    pub owner_principal_id: String,
    pub filename: String,
    pub mime_type: String,
    pub kind: DocumentKind,
    pub scope: DocumentScope,
    pub sha256: String,
    pub byte_size: u64,
    pub extraction_status: DocumentExtractionStatus,
    pub unit_count: u64,
    pub chunk_count: u64,
    pub license_class: String,
    pub warnings: Vec<String>,
    pub room_seq: u64,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct StoreDocumentRequest {
    pub document_id: String,
    pub room_id: String,
    pub owner_principal_id: String,
    pub filename: String,
    pub mime_type: String,
    pub scope: DocumentScope,
    pub bytes: Vec<u8>,
    pub room_seq: u64,
    pub created_at: String,
    pub extraction_status: DocumentExtractionStatus,
    pub unit_count: u64,
    pub chunk_count: u64,
    pub warnings: Vec<String>,
}

#[derive(Debug)]
pub enum DocumentVaultError {
    InvalidDocumentId,
    InvalidFilename,
    UnsupportedMimeType,
    EmptyFile,
    FileTooLarge { byte_size: u64, max_bytes: u64 },
    VaultQuotaExceeded { used_bytes: u64, cap_bytes: u64 },
    InvalidPdfHeader,
    ExecutableContentRejected,
    InvalidUtf8,
    ContainsNulByte,
    MalformedCsv(String),
    UnsafePath(String),
    NotFound,
    IntegrityMismatch,
    Database(sqlx::Error),
    Io(io::Error),
}

impl fmt::Display for DocumentVaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDocumentId => write!(f, "invalid document identifier"),
            Self::InvalidFilename => write!(f, "invalid or unsafe document filename"),
            Self::UnsupportedMimeType => write!(f, "unsupported document MIME type"),
            Self::EmptyFile => write!(f, "document content must not be empty"),
            Self::FileTooLarge {
                byte_size,
                max_bytes,
            } => write!(
                f,
                "document exceeds per-file limit ({byte_size} bytes > {max_bytes} bytes)"
            ),
            Self::VaultQuotaExceeded {
                used_bytes,
                cap_bytes,
            } => write!(
                f,
                "document vault quota exceeded ({used_bytes} bytes / {cap_bytes} bytes)"
            ),
            Self::InvalidPdfHeader => write!(f, "PDF content must start with %PDF- magic bytes"),
            Self::ExecutableContentRejected => {
                write!(f, "executable binary content is rejected")
            }
            Self::InvalidUtf8 => write!(f, "text document must be valid UTF-8"),
            Self::ContainsNulByte => write!(f, "text document must not contain NUL bytes"),
            Self::MalformedCsv(msg) => write!(f, "malformed CSV: {msg}"),
            Self::UnsafePath(msg) => write!(f, "unsafe vault path rejected: {msg}"),
            Self::NotFound => write!(f, "document not found"),
            Self::IntegrityMismatch => write!(f, "stored document SHA-256 mismatch"),
            Self::Database(err) => write!(f, "document store database error: {err}"),
            Self::Io(err) => write!(f, "document store I/O error: {err}"),
        }
    }
}

impl std::error::Error for DocumentVaultError {}

impl From<sqlx::Error> for DocumentVaultError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(value)
    }
}

impl From<io::Error> for DocumentVaultError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentDeleteOutcome {
    pub deleted: bool,
    pub blob_unlinked: bool,
}

#[derive(Debug, Clone)]
pub struct DocumentVault {
    pool: SqlitePool,
    root_dir: PathBuf,
    vault_cap_bytes: u64,
}

impl DocumentVault {
    pub fn new(pool: SqlitePool, root_dir: PathBuf) -> Self {
        Self {
            pool,
            root_dir,
            vault_cap_bytes: DEFAULT_VAULT_CAP_BYTES,
        }
    }

    pub fn with_cap(pool: SqlitePool, root_dir: PathBuf, vault_cap_bytes: u64) -> Self {
        Self {
            pool,
            root_dir,
            vault_cap_bytes,
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn vault_cap_bytes(&self) -> u64 {
        self.vault_cap_bytes
    }

    pub async fn vault_usage_bytes(&self) -> Result<u64, DocumentVaultError> {
        let used: i64 =
            sqlx::query_scalar("SELECT COALESCE(SUM(byte_size), 0) FROM document_blobs")
                .fetch_one(&self.pool)
                .await?;
        Ok(u64::try_from(used).unwrap_or(0))
    }

    pub async fn blob_ref_count(&self, sha256: &str) -> Result<Option<i64>, DocumentVaultError> {
        if !is_valid_sha256_hex(sha256) {
            return Err(DocumentVaultError::UnsafePath(
                "invalid sha256 digest".to_owned(),
            ));
        }
        let count: Option<i64> =
            sqlx::query_scalar("SELECT ref_count FROM document_blobs WHERE sha256 = ?1")
                .bind(sha256)
                .fetch_optional(&self.pool)
                .await?;
        Ok(count)
    }

    /// Validate, deduplicate, atomically persist the blob on local disk, and
    /// insert metadata inside a caller-managed `BEGIN IMMEDIATE` transaction.
    ///
    /// Returns `(stored_document, newly_written_blob_sha256)`. If the caller
    /// rolls back or fails to commit the transaction, it must invoke
    /// [`Self::cleanup_uncommitted_blob`] with the returned digest.
    pub async fn store_document_tx(
        &self,
        conn: &mut SqliteConnection,
        req: StoreDocumentRequest,
    ) -> Result<(StoredDocument, Option<String>), DocumentVaultError> {
        if req.room_seq < 1 {
            return Err(DocumentVaultError::UnsafePath(
                "room_seq must be >= 1".to_owned(),
            ));
        }
        let unit_count_i64 = i64::try_from(req.unit_count).map_err(|_| {
            DocumentVaultError::UnsafePath("unit_count exceeds i64::MAX".to_owned())
        })?;
        let chunk_count_i64 = i64::try_from(req.chunk_count).map_err(|_| {
            DocumentVaultError::UnsafePath("chunk_count exceeds i64::MAX".to_owned())
        })?;
        let room_seq_i64 = i64::try_from(req.room_seq)
            .map_err(|_| DocumentVaultError::UnsafePath("room_seq exceeds i64::MAX".to_owned()))?;
        validate_document_id(&req.document_id)?;
        validate_filename(&req.filename)?;
        let kind = validate_content(&req.mime_type, &req.bytes)?;
        let byte_size = req.bytes.len() as u64;
        let byte_size_i64 =
            i64::try_from(byte_size).map_err(|_| DocumentVaultError::FileTooLarge {
                byte_size,
                max_bytes: MAX_DOCUMENT_BYTES,
            })?;
        let sha256 = sha256_hex(&req.bytes);
        let rel_path = blob_relative_path(&sha256)?;
        let warnings_json =
            serde_json::to_string(&req.warnings).unwrap_or_else(|_| "[]".to_owned());

        ensure_dir_nofollow(&self.root_dir)?;
        let blobs_dir = self.root_dir.join("blobs");
        ensure_dir_nofollow(&blobs_dir)?;
        let prefix_dir = blobs_dir.join(&sha256[..2]);
        ensure_dir_nofollow(&prefix_dir)?;

        let existing_ref: Option<i64> =
            sqlx::query_scalar("SELECT ref_count FROM document_blobs WHERE sha256 = ?1")
                .bind(&sha256)
                .fetch_optional(&mut *conn)
                .await?;

        let mut wrote_new_blob = false;
        let res: Result<(), DocumentVaultError> = async {
            if existing_ref.is_some() {
                sqlx::query("UPDATE document_blobs SET ref_count = ref_count + 1 WHERE sha256 = ?1")
                    .bind(&sha256)
                    .execute(&mut *conn)
                    .await?;
            } else {
                let used: i64 =
                    sqlx::query_scalar("SELECT COALESCE(SUM(byte_size), 0) FROM document_blobs")
                        .fetch_one(&mut *conn)
                        .await?;
                let used_u64 = u64::try_from(used).unwrap_or(u64::MAX);
                let next_total = used_u64.saturating_add(byte_size);
                if next_total > self.vault_cap_bytes {
                    return Err(DocumentVaultError::VaultQuotaExceeded {
                        used_bytes: used_u64,
                        cap_bytes: self.vault_cap_bytes,
                    });
                }
                let final_path = prefix_dir.join(&sha256);
                wrote_new_blob = write_blob_atomic_nofollow(&prefix_dir, &final_path, &req.bytes)?;
                sqlx::query(
                    "INSERT INTO document_blobs (sha256, byte_size, ref_count, relative_path, created_at)
                     VALUES (?1, ?2, 1, ?3, ?4)",
                )
                .bind(&sha256)
                .bind(i64::try_from(byte_size).unwrap_or(i64::MAX))
                .bind(&rel_path)
                .bind(&req.created_at)
                .execute(&mut *conn)
                .await?;
            }

            let has_gc_queue: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'document_blob_gc_queue'",
            )
            .fetch_one(&mut *conn)
            .await?;
            if has_gc_queue > 0 {
                sqlx::query("DELETE FROM document_blob_gc_queue WHERE sha256 = ?1")
                    .bind(&sha256)
                    .execute(&mut *conn)
                    .await?;
            }

            sqlx::query(
                "INSERT INTO documents (
                     document_id, room_id, owner_principal_id, filename, mime_type, kind,
                     scope, sha256, byte_size, extraction_status, unit_count, chunk_count,
                     license_class, warnings_json, room_seq, created_at
                 ) VALUES (
                     ?1, ?2, ?3, ?4, ?5, ?6,
                     ?7, ?8, ?9, ?10, ?11, ?12,
                     ?13, ?14, ?15, ?16
                 )",
            )
            .bind(&req.document_id)
            .bind(&req.room_id)
            .bind(&req.owner_principal_id)
            .bind(&req.filename)
            .bind(&req.mime_type)
            .bind(kind.as_str())
            .bind(req.scope.as_str())
            .bind(&sha256)
            .bind(byte_size_i64)
            .bind(req.extraction_status.as_str())
            .bind(unit_count_i64)
            .bind(chunk_count_i64)
            .bind(USER_SUPPLIED_LICENSE)
            .bind(&warnings_json)
            .bind(room_seq_i64)
            .bind(&req.created_at)
            .execute(&mut *conn)
            .await?;
            Ok(())
        }
        .await;

        if let Err(err) = res {
            if wrote_new_blob {
                let _ = unlink_blob_nofollow(&self.root_dir, &sha256);
            }
            return Err(err);
        }

        let written_sha = if wrote_new_blob {
            Some(sha256.clone())
        } else {
            None
        };
        Ok((
            StoredDocument {
                document_id: req.document_id,
                room_id: req.room_id,
                owner_principal_id: req.owner_principal_id,
                filename: req.filename,
                mime_type: req.mime_type,
                kind,
                scope: req.scope,
                sha256,
                byte_size,
                extraction_status: req.extraction_status,
                unit_count: req.unit_count,
                chunk_count: req.chunk_count,
                license_class: USER_SUPPLIED_LICENSE.to_owned(),
                warnings: req.warnings,
                room_seq: req.room_seq,
                created_at: req.created_at,
            },
            written_sha,
        ))
    }

    /// Best-effort cleanup of a newly written blob when a surrounding
    /// transaction rolls back prior to commit.
    pub fn cleanup_uncommitted_blob(&self, sha256: Option<&str>) {
        if let Some(sha) = sha256 {
            let _ = unlink_blob_nofollow(&self.root_dir, sha);
        }
    }

    /// Validate, deduplicate, atomically persist the blob on local disk, and
    /// record document metadata in a single `BEGIN IMMEDIATE` transaction.
    pub async fn store_document(
        &self,
        req: StoreDocumentRequest,
    ) -> Result<StoredDocument, DocumentVaultError> {
        let mut conn = self.pool.acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;

        match self.store_document_tx(&mut conn, req).await {
            Ok((doc, written_sha)) => {
                if let Err(err) = sqlx::query("COMMIT").execute(&mut *conn).await {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                    self.cleanup_uncommitted_blob(written_sha.as_deref());
                    return Err(DocumentVaultError::Database(err));
                }
                Ok(doc)
            }
            Err(err) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                Err(err)
            }
        }
    }

    pub async fn get_document(
        &self,
        room_id: &str,
        document_id: &str,
    ) -> Result<Option<StoredDocument>, DocumentVaultError> {
        let row = sqlx::query(
            "SELECT document_id, room_id, owner_principal_id, filename, mime_type, kind,
                    scope, sha256, byte_size, extraction_status, unit_count, chunk_count,
                    license_class, warnings_json, room_seq, created_at
             FROM documents
             WHERE room_id = ?1 AND document_id = ?2",
        )
        .bind(room_id)
        .bind(document_id)
        .fetch_optional(&self.pool)
        .await?;
        match row {
            Some(row) => Ok(Some(row_to_stored_document(&row)?)),
            None => Ok(None),
        }
    }

    /// Read raw blob bytes with symlink protection and SHA-256 verification.
    pub async fn read_document_bytes(
        &self,
        room_id: &str,
        document_id: &str,
    ) -> Result<Vec<u8>, DocumentVaultError> {
        let Some(doc) = self.get_document(room_id, document_id).await? else {
            return Err(DocumentVaultError::NotFound);
        };
        let bytes = read_blob_nofollow(&self.root_dir, &doc.sha256)?;
        if sha256_hex(&bytes) != doc.sha256 {
            return Err(DocumentVaultError::IntegrityMismatch);
        }
        Ok(bytes)
    }

    /// Atomically delete one document row, decrement its blob refcount, and
    /// unlink the underlying blob file only when refcount reaches zero.
    pub async fn delete_document(
        &self,
        room_id: &str,
        document_id: &str,
    ) -> Result<bool, DocumentVaultError> {
        Ok(self
            .delete_document_detailed(room_id, document_id)
            .await?
            .deleted)
    }

    /// Variant of [`Self::delete_document`] that also reports atomically whether
    /// the underlying content-addressed blob reached refcount zero and was unlinked.
    pub async fn delete_document_detailed(
        &self,
        room_id: &str,
        document_id: &str,
    ) -> Result<DocumentDeleteOutcome, DocumentVaultError> {
        let mut conn = self.pool.acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;

        let result = async {
            let sha256: Option<String> = sqlx::query_scalar(
                "SELECT sha256 FROM documents WHERE room_id = ?1 AND document_id = ?2",
            )
            .bind(room_id)
            .bind(document_id)
            .fetch_optional(&mut *conn)
            .await?;
            let Some(sha256) = sha256 else {
                return Ok::<Option<String>, DocumentVaultError>(None);
            };
            // Explicitly delete chunks before documents so `document_chunks_fts_delete`
            // fires regardless of `PRAGMA recursive_triggers`.
            let has_chunks_table: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'document_chunks'",
            )
            .fetch_one(&mut *conn)
            .await?;
            if has_chunks_table > 0 {
                crate::document_search::delete_document_chunks_tx(&mut conn, room_id, document_id)
                    .await?;
            }
            sqlx::query("DELETE FROM documents WHERE room_id = ?1 AND document_id = ?2")
                .bind(room_id)
                .bind(document_id)
                .execute(&mut *conn)
                .await?;
            let gc_sha = decrement_blob_ref_rows_tx(&mut conn, &sha256).await?;
            Ok(Some(gc_sha.unwrap_or_default()))
        }
        .await;

        match result {
            Ok(None) => {
                let _ = sqlx::query("COMMIT").execute(&mut *conn).await;
                Ok(DocumentDeleteOutcome {
                    deleted: false,
                    blob_unlinked: false,
                })
            }
            Ok(Some(gc_sha)) => {
                sqlx::query("COMMIT").execute(&mut *conn).await?;
                let blob_unlinked = if !gc_sha.is_empty() {
                    unlink_blob_nofollow(&self.root_dir, &gc_sha)?;
                    true
                } else {
                    false
                };
                Ok(DocumentDeleteOutcome {
                    deleted: true,
                    blob_unlinked,
                })
            }
            Err(err) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                Err(err)
            }
        }
    }

    /// Unlink unreferenced blob SHA-256 files returned by [`purge_room_documents_tx`].
    pub fn unlink_blobs(&self, sha256_list: &[String]) -> Result<(), DocumentVaultError> {
        for sha256 in sha256_list {
            unlink_blob_nofollow(&self.root_dir, sha256)?;
        }
        Ok(())
    }
}

/// Delete all document metadata rows for `room_id` inside an active SQLite
/// transaction, decrementing `document_blobs.ref_count` and returning the list
/// of zero-refcount SHA-256 digests to unlink post-commit.
pub async fn purge_room_documents_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
) -> Result<Vec<String>, DocumentVaultError> {
    purge_room_document_rows_tx(conn, room_id)
        .await
        .map_err(DocumentVaultError::Database)
}

/// Pure `sqlx::Error` variant of [`purge_room_documents_tx`] for store-internal
/// callers (`encrypted_backup`, `room_lifecycle`) executing inside SQLite txns.
pub(crate) async fn purge_room_document_rows_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let has_chunks_table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'document_chunks'",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_chunks_table > 0 {
        crate::document_search::delete_room_document_chunks_tx(conn, room_id).await?;
    }
    let shas: Vec<String> = sqlx::query_scalar("SELECT sha256 FROM documents WHERE room_id = ?1")
        .bind(room_id)
        .fetch_all(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM documents WHERE room_id = ?1")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    let mut gc_shas = Vec::new();
    for sha in shas {
        if let Some(unreferenced) = decrement_blob_ref_rows_tx(conn, &sha).await? {
            gc_shas.push(unreferenced);
        }
    }
    Ok(gc_shas)
}

async fn decrement_blob_ref_rows_tx(
    conn: &mut SqliteConnection,
    sha256: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query(
        "UPDATE document_blobs SET ref_count = CASE WHEN ref_count > 0 THEN ref_count - 1 ELSE 0 END
         WHERE sha256 = ?1",
    )
    .bind(sha256)
    .execute(&mut *conn)
    .await?;
    let remaining: Option<i64> =
        sqlx::query_scalar("SELECT ref_count FROM document_blobs WHERE sha256 = ?1")
            .bind(sha256)
            .fetch_optional(&mut *conn)
            .await?;
    if remaining == Some(0) {
        sqlx::query("DELETE FROM document_blobs WHERE sha256 = ?1 AND ref_count = 0")
            .bind(sha256)
            .execute(&mut *conn)
            .await?;
        Ok(Some(sha256.to_owned()))
    } else {
        Ok(None)
    }
}

fn row_to_stored_document(
    row: &sqlx::sqlite::SqliteRow,
) -> Result<StoredDocument, DocumentVaultError> {
    let kind_raw: String = row.try_get("kind")?;
    let scope_raw: String = row.try_get("scope")?;
    let status_raw: String = row.try_get("extraction_status")?;
    let warnings_json: String = row.try_get("warnings_json")?;
    let warnings: Vec<String> = serde_json::from_str(&warnings_json).unwrap_or_default();
    Ok(StoredDocument {
        document_id: row.try_get("document_id")?,
        room_id: row.try_get("room_id")?,
        owner_principal_id: row.try_get("owner_principal_id")?,
        filename: row.try_get("filename")?,
        mime_type: row.try_get("mime_type")?,
        kind: DocumentKind::parse(&kind_raw).ok_or(DocumentVaultError::UnsupportedMimeType)?,
        scope: DocumentScope::parse(&scope_raw)
            .ok_or_else(|| DocumentVaultError::UnsafePath("invalid scope".to_owned()))?,
        sha256: row.try_get("sha256")?,
        byte_size: u64::try_from(row.try_get::<i64, _>("byte_size")?).unwrap_or(0),
        extraction_status: DocumentExtractionStatus::parse(&status_raw)
            .unwrap_or(DocumentExtractionStatus::Failed),
        unit_count: u64::try_from(row.try_get::<i64, _>("unit_count")?).unwrap_or(0),
        chunk_count: u64::try_from(row.try_get::<i64, _>("chunk_count")?).unwrap_or(0),
        license_class: row.try_get("license_class")?,
        warnings,
        room_seq: u64::try_from(row.try_get::<i64, _>("room_seq")?).unwrap_or(1),
        created_at: row.try_get("created_at")?,
    })
}

pub fn validate_document_id(id: &str) -> Result<(), DocumentVaultError> {
    if id.len() < 5 || id.len() > 128 || !id.starts_with("doc_") {
        return Err(DocumentVaultError::InvalidDocumentId);
    }
    let first_suffix = id.as_bytes()[4];
    if !first_suffix.is_ascii_lowercase() && !first_suffix.is_ascii_digit() {
        return Err(DocumentVaultError::InvalidDocumentId);
    }
    if !id.bytes().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.' || b == b'-'
    }) {
        return Err(DocumentVaultError::InvalidDocumentId);
    }
    Ok(())
}

pub fn validate_filename(name: &str) -> Result<(), DocumentVaultError> {
    if name.is_empty() || name.len() > 160 || name.trim().is_empty() {
        return Err(DocumentVaultError::InvalidFilename);
    }
    if name.contains('\0')
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.chars().any(|c| c.is_control())
    {
        return Err(DocumentVaultError::InvalidFilename);
    }
    let path = Path::new(name);
    let mut comps = path.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(DocumentVaultError::InvalidFilename),
    }
}

pub fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn blob_relative_path(sha256: &str) -> Result<String, DocumentVaultError> {
    if !is_valid_sha256_hex(sha256) {
        return Err(DocumentVaultError::UnsafePath(
            "invalid sha256 digest".to_owned(),
        ));
    }
    Ok(format!("blobs/{}/{sha256}", &sha256[..2]))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn has_executable_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"MZ")
        || bytes.starts_with(b"\x7fELF")
        || bytes.starts_with(b"\xfe\xed\xfa\xce")
        || bytes.starts_with(b"\xfe\xed\xfa\xcf")
        || bytes.starts_with(b"\xce\xfa\xed\xfe")
        || bytes.starts_with(b"\xcf\xfa\xed\xfe")
        || bytes.starts_with(b"\xca\xfe\xba\xbe")
        || bytes.starts_with(b"#!")
        || bytes.starts_with(b"PK\x03\x04")
}

pub fn validate_content(mime_type: &str, bytes: &[u8]) -> Result<DocumentKind, DocumentVaultError> {
    let Some(kind) = DocumentKind::from_mime(mime_type) else {
        return Err(DocumentVaultError::UnsupportedMimeType);
    };
    if bytes.is_empty() {
        return Err(DocumentVaultError::EmptyFile);
    }
    let byte_size = bytes.len() as u64;
    if byte_size > MAX_DOCUMENT_BYTES {
        return Err(DocumentVaultError::FileTooLarge {
            byte_size,
            max_bytes: MAX_DOCUMENT_BYTES,
        });
    }
    if has_executable_magic(bytes) {
        return Err(DocumentVaultError::ExecutableContentRejected);
    }
    match kind {
        DocumentKind::Pdf => {
            if !bytes.starts_with(b"%PDF-") {
                return Err(DocumentVaultError::InvalidPdfHeader);
            }
        }
        DocumentKind::Csv | DocumentKind::Markdown | DocumentKind::PlainText => {
            if bytes.contains(&0) {
                return Err(DocumentVaultError::ContainsNulByte);
            }
            let text = std::str::from_utf8(bytes).map_err(|_| DocumentVaultError::InvalidUtf8)?;
            if kind == DocumentKind::Csv {
                validate_rfc4180_structure(text)?;
            }
        }
    }
    Ok(kind)
}

fn validate_rfc4180_structure(input: &str) -> Result<(), DocumentVaultError> {
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                } else {
                    in_quotes = false;
                    if let Some(&next) = chars.peek() {
                        if next != ',' && next != '\r' && next != '\n' {
                            return Err(DocumentVaultError::MalformedCsv(
                                "unexpected character after closing quote".to_owned(),
                            ));
                        }
                    }
                }
            }
        } else {
            match ch {
                '"' => {
                    if !at_field_start {
                        return Err(DocumentVaultError::MalformedCsv(
                            "unescaped quote inside unquoted field".to_owned(),
                        ));
                    }
                    in_quotes = true;
                    at_field_start = false;
                }
                ',' => {
                    at_field_start = true;
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        let _ = chars.next();
                    }
                    at_field_start = true;
                }
                '\n' => {
                    at_field_start = true;
                }
                _ => {
                    at_field_start = false;
                }
            }
        }
    }
    if in_quotes {
        return Err(DocumentVaultError::MalformedCsv(
            "unterminated quoted field".to_owned(),
        ));
    }
    Ok(())
}

fn ensure_dir_nofollow(dir: &Path) -> Result<(), DocumentVaultError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(DocumentVaultError::UnsafePath(
                    "vault directory must be a real directory, not a symlink".to_owned(),
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                if !parent.as_os_str().is_empty() && parent != dir {
                    match fs::symlink_metadata(parent) {
                        Ok(pmeta) if pmeta.file_type().is_symlink() => {
                            return Err(DocumentVaultError::UnsafePath(
                                "vault parent directory must not be a symlink".to_owned(),
                            ));
                        }
                        _ => {}
                    }
                }
            }
            fs::create_dir_all(dir)?;
            let meta = fs::symlink_metadata(dir)?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(DocumentVaultError::UnsafePath(
                    "created vault directory is not a real directory".to_owned(),
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            }
            Ok(())
        }
        Err(err) => Err(DocumentVaultError::Io(err)),
    }
}

fn write_blob_atomic_nofollow(
    prefix_dir: &Path,
    final_path: &Path,
    bytes: &[u8],
) -> Result<bool, DocumentVaultError> {
    ensure_dir_nofollow(prefix_dir)?;
    match fs::symlink_metadata(final_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(DocumentVaultError::UnsafePath(
                    "existing blob target is not a regular file".to_owned(),
                ));
            }
            // Fall through and atomically overwrite any orphaned prior file so
            // stale or corrupted orphan bytes cannot poison a newly stored blob.
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(DocumentVaultError::Io(err)),
    }

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = prefix_dir.join(format!(".tmp-{}-{seq}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = opts.open(&tmp_path)?;
    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(DocumentVaultError::Io(err));
    }
    drop(file);

    ensure_dir_nofollow(prefix_dir)?;
    if let Err(err) = fs::rename(&tmp_path, final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(DocumentVaultError::Io(err));
    }
    Ok(true)
}

fn read_blob_nofollow(root_dir: &Path, sha256: &str) -> Result<Vec<u8>, DocumentVaultError> {
    let rel = blob_relative_path(sha256)?;
    ensure_dir_nofollow(root_dir)?;
    let blobs_dir = root_dir.join("blobs");
    ensure_dir_nofollow(&blobs_dir)?;
    let prefix_dir = blobs_dir.join(&sha256[..2]);
    ensure_dir_nofollow(&prefix_dir)?;
    let path = root_dir.join(rel);
    let meta = fs::symlink_metadata(&path).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            DocumentVaultError::NotFound
        } else {
            DocumentVaultError::Io(err)
        }
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(DocumentVaultError::UnsafePath(
            "blob path must be a regular file".to_owned(),
        ));
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file: File = opts.open(&path)?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

pub(crate) fn unlink_blob_nofollow(
    root_dir: &Path,
    sha256: &str,
) -> Result<(), DocumentVaultError> {
    if !is_valid_sha256_hex(sha256) {
        return Err(DocumentVaultError::UnsafePath(
            "invalid sha256 digest".to_owned(),
        ));
    }
    for dir in [root_dir.to_path_buf(), root_dir.join("blobs")] {
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_dir() => {
                return Err(DocumentVaultError::UnsafePath(
                    "vault directory must be a real directory, not a symlink".to_owned(),
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(DocumentVaultError::Io(err)),
            _ => {}
        }
    }
    let blobs_dir = root_dir.join("blobs");
    let prefix_dir = blobs_dir.join(&sha256[..2]);
    let target = prefix_dir.join(sha256);
    match fs::symlink_metadata(&prefix_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(DocumentVaultError::UnsafePath(
                "blob prefix directory is a symlink".to_owned(),
            ));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(DocumentVaultError::Io(err)),
        _ => {}
    }
    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(DocumentVaultError::UnsafePath(
                    "refusing to unlink non-regular blob path".to_owned(),
                ));
            }
            fs::remove_file(&target)?;
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(DocumentVaultError::Io(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::startup::open_local;

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "terminalq-doc-vault-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn setup_vault(label: &str, cap: u64) -> (PathBuf, SqlitePool, DocumentVault) {
        let dir = temp_dir(label);
        let db_path = dir.join("store.sqlite3");
        let pool = open_local(&db_path, true).await.unwrap();
        for (id, kind, name) in [
            ("prn_doc_owner", "human", "Doc Owner"),
            ("prn_doc_other", "human", "Other User"),
        ] {
            sqlx::query(
                "INSERT INTO principals (id, kind, display_name, created_at)
                 VALUES (?1, ?2, ?3, '2026-06-01T12:00:00Z')",
            )
            .bind(id)
            .bind(kind)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
        }
        for room_id in ["room_doc_a", "room_doc_b"] {
            sqlx::query(
                "INSERT INTO rooms (id, owner_principal_id, title, created_at)
                 VALUES (?1, 'prn_doc_owner', ?1, '2026-06-01T12:00:00Z')",
            )
            .bind(room_id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let vault_root = dir.join("documents");
        let vault = DocumentVault::with_cap(pool.clone(), vault_root, cap);
        (dir, pool, vault)
    }

    #[tokio::test]
    async fn deduplicates_sha256_refcount_across_scopes_and_gcs_on_zero() {
        let (dir, pool, vault) = setup_vault("refcount", DEFAULT_VAULT_CAP_BYTES).await;
        let payload =
            b"%PDF-1.4\n1 0 obj\n<< /Length 4 >>\nstream\ntest\nendstream\nendobj\n%%EOF\n";

        let doc_priv = vault
            .store_document(StoreDocumentRequest {
                document_id: "doc_priv01".to_owned(),
                room_id: "room_doc_a".to_owned(),
                owner_principal_id: "prn_doc_owner".to_owned(),
                filename: "q3-memo.pdf".to_owned(),
                mime_type: "application/pdf".to_owned(),
                scope: DocumentScope::OwnerPrivate,
                bytes: payload.to_vec(),
                room_seq: 1,
                created_at: "2026-06-01T12:00:00Z".to_owned(),
                extraction_status: DocumentExtractionStatus::Extracted,
                unit_count: 1,
                chunk_count: 1,
                warnings: Vec::new(),
            })
            .await
            .unwrap();

        let doc_shared = vault
            .store_document(StoreDocumentRequest {
                document_id: "doc_shared01".to_owned(),
                room_id: "room_doc_b".to_owned(),
                owner_principal_id: "prn_doc_owner".to_owned(),
                filename: "q3-memo-copy.pdf".to_owned(),
                mime_type: "application/pdf".to_owned(),
                scope: DocumentScope::RoomShared,
                bytes: payload.to_vec(),
                room_seq: 1,
                created_at: "2026-06-01T12:01:00Z".to_owned(),
                extraction_status: DocumentExtractionStatus::Extracted,
                unit_count: 1,
                chunk_count: 1,
                warnings: Vec::new(),
            })
            .await
            .unwrap();

        assert_eq!(doc_priv.sha256, doc_shared.sha256);
        assert_eq!(
            vault.blob_ref_count(&doc_priv.sha256).await.unwrap(),
            Some(2)
        );
        assert_eq!(
            vault.vault_usage_bytes().await.unwrap(),
            payload.len() as u64
        );

        // Deleting first copy decrements refcount to 1; second copy stays readable.
        assert!(
            vault
                .delete_document("room_doc_a", "doc_priv01")
                .await
                .unwrap()
        );
        assert_eq!(
            vault.blob_ref_count(&doc_priv.sha256).await.unwrap(),
            Some(1)
        );
        assert_eq!(
            vault
                .read_document_bytes("room_doc_b", "doc_shared01")
                .await
                .unwrap(),
            payload
        );

        // Deleting last copy removes DB row and unlinks blob file from disk.
        assert!(
            vault
                .delete_document("room_doc_b", "doc_shared01")
                .await
                .unwrap()
        );
        assert_eq!(vault.blob_ref_count(&doc_priv.sha256).await.unwrap(), None);
        let blob_path = vault
            .root_dir()
            .join(blob_relative_path(&doc_priv.sha256).unwrap());
        assert!(!blob_path.exists());

        pool.close().await;
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rejects_spoofed_oversize_quota_exceeded_traversal_and_symlink_paths() {
        let (dir, pool, vault) = setup_vault("guards", 64).await;

        // Spoofed executable renamed .pdf fails closed.
        let err = vault
            .store_document(StoreDocumentRequest {
                document_id: "doc_bad01".to_owned(),
                room_id: "room_doc_a".to_owned(),
                owner_principal_id: "prn_doc_owner".to_owned(),
                filename: "evil.pdf".to_owned(),
                mime_type: "application/pdf".to_owned(),
                scope: DocumentScope::OwnerPrivate,
                bytes: b"MZ\x90\x00fake".to_vec(),
                room_seq: 1,
                created_at: "2026-06-01T12:00:00Z".to_owned(),
                extraction_status: DocumentExtractionStatus::Pending,
                unit_count: 0,
                chunk_count: 0,
                warnings: Vec::new(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, DocumentVaultError::ExecutableContentRejected));

        // Path traversal filename and invalid document IDs fail closed.
        let err = validate_filename("../secret.txt").unwrap_err();
        assert!(matches!(err, DocumentVaultError::InvalidFilename));
        for bad_id in ["doc_", "doc_.a", "doc_-a", "doc__a"] {
            assert!(matches!(
                validate_document_id(bad_id),
                Err(DocumentVaultError::InvalidDocumentId)
            ));
        }

        // Bad CSV quote / NUL byte / invalid UTF-8 fail closed.
        assert!(matches!(
            validate_content("text/csv", b"a,b\n\"unterminated,1"),
            Err(DocumentVaultError::MalformedCsv(_))
        ));
        assert!(matches!(
            validate_content("text/plain", b"abc\0def"),
            Err(DocumentVaultError::ContainsNulByte)
        ));
        assert!(matches!(
            validate_content("text/markdown", &[0xff, 0xfe]),
            Err(DocumentVaultError::InvalidUtf8)
        ));

        // Oversize single file (> 25 MiB) rejected before DB/disk write.
        let huge = vec![b'a'; (MAX_DOCUMENT_BYTES as usize) + 1];
        assert!(matches!(
            validate_content("text/plain", &huge),
            Err(DocumentVaultError::FileTooLarge { .. })
        ));

        // Exceeding vault cap (64 bytes) leaves zero persisted rows or blobs.
        let err = vault
            .store_document(StoreDocumentRequest {
                document_id: "doc_quota01".to_owned(),
                room_id: "room_doc_a".to_owned(),
                owner_principal_id: "prn_doc_owner".to_owned(),
                filename: "big.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                scope: DocumentScope::OwnerPrivate,
                bytes: vec![b'x'; 80],
                room_seq: 1,
                created_at: "2026-06-01T12:00:00Z".to_owned(),
                extraction_status: DocumentExtractionStatus::Extracted,
                unit_count: 1,
                chunk_count: 1,
                warnings: Vec::new(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, DocumentVaultError::VaultQuotaExceeded { .. }));
        assert_eq!(vault.vault_usage_bytes().await.unwrap(), 0);
        assert!(
            vault
                .get_document("room_doc_a", "doc_quota01")
                .await
                .unwrap()
                .is_none()
        );

        // Symlinked vault root fails closed.
        #[cfg(unix)]
        {
            let real = dir.join("real-target");
            fs::create_dir_all(&real).unwrap();
            let symlink_root = dir.join("symlink-vault");
            std::os::unix::fs::symlink(&real, &symlink_root).unwrap();
            let sym_vault = DocumentVault::with_cap(pool.clone(), symlink_root, 1024);
            let sym_err = sym_vault
                .store_document(StoreDocumentRequest {
                    document_id: "doc_sym01".to_owned(),
                    room_id: "room_doc_a".to_owned(),
                    owner_principal_id: "prn_doc_owner".to_owned(),
                    filename: "ok.txt".to_owned(),
                    mime_type: "text/plain".to_owned(),
                    scope: DocumentScope::OwnerPrivate,
                    bytes: b"hello".to_vec(),
                    room_seq: 1,
                    created_at: "2026-06-01T12:00:00Z".to_owned(),
                    extraction_status: DocumentExtractionStatus::Extracted,
                    unit_count: 1,
                    chunk_count: 1,
                    warnings: Vec::new(),
                })
                .await
                .unwrap_err();
            assert!(matches!(sym_err, DocumentVaultError::UnsafePath(_)));
            // Unlink must also refuse symlinked root_dir without removing files.
            let victim = real.join("blobs").join("aa");
            fs::create_dir_all(&victim).unwrap();
            let sha_fake = "aa".repeat(32);
            let victim_file = victim.join(&sha_fake);
            fs::write(&victim_file, b"keep").unwrap();
            assert!(matches!(
                sym_vault.unlink_blobs(&[sha_fake]),
                Err(DocumentVaultError::UnsafePath(_))
            ));
            assert!(victim_file.exists());
        }

        pool.close().await;
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unlinks_new_blob_when_document_blobs_insert_fails() {
        let (dir, pool, vault) = setup_vault("insert-fail", DEFAULT_VAULT_CAP_BYTES).await;
        sqlx::query(
            "CREATE TRIGGER fail_blob_insert
             BEFORE INSERT ON document_blobs
             BEGIN
                 SELECT RAISE(ABORT, 'injected failure');
             END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let payload = b"rollback orphan check payload";
        let sha = sha256_hex(payload);
        let err = vault
            .store_document(StoreDocumentRequest {
                document_id: "doc_fail01".to_owned(),
                room_id: "room_doc_a".to_owned(),
                owner_principal_id: "prn_doc_owner".to_owned(),
                filename: "fail.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                scope: DocumentScope::OwnerPrivate,
                bytes: payload.to_vec(),
                room_seq: 1,
                created_at: "2026-06-01T12:00:00Z".to_owned(),
                extraction_status: DocumentExtractionStatus::Extracted,
                unit_count: 1,
                chunk_count: 1,
                warnings: Vec::new(),
            })
            .await
            .expect_err("trigger must fail insert");
        assert!(matches!(err, DocumentVaultError::Database(_)));
        let blob_path = vault.root_dir().join(blob_relative_path(&sha).unwrap());
        assert!(
            !blob_path.exists(),
            "blob must be unlinked when document_blobs INSERT fails"
        );

        pool.close().await;
        let _ = fs::remove_dir_all(&dir);
    }
}
