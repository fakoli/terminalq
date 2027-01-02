//! Local Document Vault REST routes (PRD-14 `T1405`):
//! - `GET    /api/v1/rooms/{room_id}/documents`
//! - `POST   /api/v1/rooms/{room_id}/documents`
//! - `GET    /api/v1/rooms/{room_id}/documents/{document_id}/excerpts`
//! - `DELETE /api/v1/rooms/{room_id}/documents/{document_id}`
//!
//! Security & contract invariants:
//! - Requires authenticated session cookie and active room membership via
//!   `room_member_details`. Viewers and bots are barred from writes.
//! - Explicit `scope` (`owner_private` | `room_shared`) required on every upload.
//! - `owner_private` documents never leak to non-owners (return `404 NotFound`).
//! - `room_shared` documents obey join-forward `history_visible_from_seq`.
//! - Base64 decoding and pure-Rust extraction (`terminalq_live::doc_extract`) run
//!   off the async executor via `tokio::task::spawn_blocking`.
//! - Uploads execute membership check, `room_mutation_heads` bump, `resources`
//!   insert, `document_blobs`/`documents` persistence, `document_chunks` FTS5
//!   insert, and durable `document.attached` event write atomically inside a
//!   single `BEGIN IMMEDIATE` transaction (cleaning up any newly written blob if
//!   the transaction rolls back).
//! - Emits durable `document.attached` event containing ID/digest/scope/count
//!   metadata ONLY (never filename or content bytes).
//! - Always sets `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.

#![forbid(unsafe_code)]

use std::path::PathBuf;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Extension, Router, middleware};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
use terminalq_live::doc_extract::{
    DEFAULT_CHUNK_MAX_CHARS, DocExtractError, DocumentExtractionStatus as ExtractStatus,
    DocumentKind as ExtractKind, extract_document,
};
use terminalq_store::document_search::{
    DocumentChunkInput, DocumentSearchQuery, insert_document_chunks_tx, list_document_chunks,
    search_document_chunks,
};
use terminalq_store::documents::{
    DEFAULT_VAULT_CAP_BYTES, DocumentExtractionStatus, DocumentKind, DocumentScope, DocumentVault,
    DocumentVaultError, MAX_DOCUMENT_BYTES, StoreDocumentRequest, StoredDocument,
    USER_SUPPLIED_LICENSE, validate_content, validate_document_id, validate_filename,
};
use terminalq_store::room_lifecycle::{RoomConflictCode, is_contract_identifier};

use crate::auth::AuthState;
use crate::config::Mode;
use crate::errors::{ForbiddenCode, NotFoundCode, ProblemDetails};
use crate::policy_guard::{
    AuthenticatedCaller, PolicyGuardState, enforce_authenticated_policy_guard,
};
use crate::rooms_lifecycle::room_conflict_response;
use crate::routes::{
    extract_strict_json_bytes, internal_problem, is_application_json, json_response, validation,
};
use crate::submission::valid_idempotency_key;

pub const ROOM_DOCUMENTS_PATH: &str = "/api/v1/rooms/{room_id}/documents";
pub const ROOM_DOCUMENT_ITEM_PATH: &str = "/api/v1/rooms/{room_id}/documents/{document_id}";
pub const ROOM_DOCUMENT_EXCERPTS_PATH: &str =
    "/api/v1/rooms/{room_id}/documents/{document_id}/excerpts";

/// Sized for a 25 MiB binary encoded in Base64 (~33.4 MiB) plus JSON envelope.
pub const MAX_DOCUMENT_UPLOAD_BODY_BYTES: usize = 36 * 1024 * 1024;
const MAX_EXCERPT_TEXT_CHARS: usize = 4_000;
const MAX_EXCERPTS_RETURNED: usize = 500;
const SYNTHETIC_NOW_RFC3339: &str = "2026-12-31T22:05:00Z";

#[derive(Clone)]
pub struct DocumentsRoutesState {
    pub auth: AuthState,
    pub mode: Mode,
    pub pool: SqlitePool,
    pub vault_root: PathBuf,
    pub vault_cap_bytes: u64,
}

impl DocumentsRoutesState {
    pub fn new(auth: AuthState, mode: Mode, pool: SqlitePool, vault_root: PathBuf) -> Self {
        Self {
            auth,
            mode,
            pool,
            vault_root,
            vault_cap_bytes: DEFAULT_VAULT_CAP_BYTES,
        }
    }

    pub fn with_vault_cap(mut self, cap_bytes: u64) -> Self {
        self.vault_cap_bytes = cap_bytes;
        self
    }

    fn vault(&self) -> DocumentVault {
        DocumentVault::with_cap(
            self.pool.clone(),
            self.vault_root.clone(),
            self.vault_cap_bytes,
        )
    }
}

pub fn router(state: DocumentsRoutesState) -> Router {
    let guard_state = PolicyGuardState::new(state.auth.clone(), state.mode);
    Router::new()
        .route(
            ROOM_DOCUMENTS_PATH,
            get(list_documents).post(upload_document),
        )
        .route(ROOM_DOCUMENT_ITEM_PATH, delete(delete_document))
        .route(ROOM_DOCUMENT_EXCERPTS_PATH, get(get_document_excerpts))
        .layer(DefaultBodyLimit::max(MAX_DOCUMENT_UPLOAD_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            guard_state,
            enforce_authenticated_policy_guard,
        ))
        .with_state(state)
}

// ============================================================================
// Wire types matching `contracts/openapi.yaml`
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentUploadRequest {
    filename: String,
    mime_type: String,
    scope: DocumentScope,
    content_base64: String,
    #[serde(default)]
    idempotency_key: Option<String>,
}

#[derive(Debug, Serialize)]
struct DocumentRecordWire {
    document_id: String,
    room_id: String,
    owner_principal_id: String,
    filename: String,
    mime_type: String,
    kind: DocumentKind,
    scope: DocumentScope,
    sha256: String,
    byte_size: u64,
    extraction_status: DocumentExtractionStatus,
    unit_count: u64,
    chunk_count: u64,
    license_class: String,
    warnings: Vec<String>,
    created_at: String,
}

impl From<StoredDocument> for DocumentRecordWire {
    fn from(doc: StoredDocument) -> Self {
        Self {
            document_id: doc.document_id,
            room_id: doc.room_id,
            owner_principal_id: doc.owner_principal_id,
            filename: doc.filename,
            mime_type: doc.mime_type,
            kind: doc.kind,
            scope: doc.scope,
            sha256: doc.sha256,
            byte_size: doc.byte_size,
            extraction_status: doc.extraction_status,
            unit_count: doc.unit_count,
            chunk_count: doc.chunk_count,
            license_class: doc.license_class,
            warnings: doc.warnings,
            created_at: doc.created_at,
        }
    }
}

#[derive(Debug, Serialize)]
struct DocumentListResponseWire {
    room_id: String,
    items: Vec<DocumentRecordWire>,
    vault_used_bytes: u64,
    vault_cap_bytes: u64,
}

#[derive(Debug, Serialize)]
struct DocumentExcerptWire {
    chunk_seq: u32,
    page_or_row: u32,
    locator_label: String,
    section_title: Option<String>,
    char_start: u64,
    char_end: u64,
    text: String,
    citation_id: String,
}

#[derive(Debug, Serialize)]
struct DocumentExcerptListResponseWire {
    document_id: String,
    room_id: String,
    scope: DocumentScope,
    filename: String,
    extraction_status: DocumentExtractionStatus,
    license_class: String,
    excerpts: Vec<DocumentExcerptWire>,
}

#[derive(Debug, Serialize)]
struct DocumentDeleteResultWire {
    document_id: String,
    room_id: String,
    deleted: bool,
    blob_unlinked: bool,
    vault_used_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct ExcerptsQuery {
    #[serde(default)]
    page_or_row: Option<u32>,
    #[serde(default)]
    q: Option<String>,
}

struct RoomAccessContext {
    room_role: String,
    history_visible_from_seq: u64,
}

// ============================================================================
// Authorization & helper utilities
// ============================================================================

fn now_utc_rfc3339(mode: Mode) -> String {
    match mode {
        Mode::Synthetic => SYNTHETIC_NOW_RFC3339.to_owned(),
        Mode::Live => DateTime::<Utc>::from(std::time::SystemTime::now())
            .to_rfc3339_opts(SecondsFormat::Secs, true),
    }
}

fn parse_utc_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn upload_request_fingerprint(
    room_id: &str,
    scope: DocumentScope,
    filename: &str,
    mime_type: &str,
    content_sha256: &str,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"document.upload\0");
    hasher.update(room_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(scope.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(filename.as_bytes());
    hasher.update(b"\0");
    hasher.update(mime_type.as_bytes());
    hasher.update(b"\0");
    hasher.update(content_sha256.as_bytes());
    hasher.finalize().into()
}

fn decode_document_wire(
    row: &sqlx::sqlite::SqliteRow,
    instance: &str,
) -> Result<DocumentRecordWire, Response> {
    let kind_raw: String = row
        .try_get("kind")
        .map_err(|_| internal_problem(instance))?;
    let scope_raw: String = row
        .try_get("scope")
        .map_err(|_| internal_problem(instance))?;
    let status_raw: String = row
        .try_get("extraction_status")
        .map_err(|_| internal_problem(instance))?;
    let warnings_json: String = row
        .try_get("warnings_json")
        .map_err(|_| internal_problem(instance))?;
    let warnings: Vec<String> = serde_json::from_str(&warnings_json).unwrap_or_default();
    let (Some(kind), Some(scope), Some(extraction_status)) = (
        DocumentKind::parse(&kind_raw),
        DocumentScope::parse(&scope_raw),
        DocumentExtractionStatus::parse(&status_raw),
    ) else {
        return Err(internal_problem(instance));
    };
    let byte_size = u64::try_from(
        row.try_get::<i64, _>("byte_size")
            .map_err(|_| internal_problem(instance))?,
    )
    .map_err(|_| internal_problem(instance))?;
    let unit_count = u64::try_from(
        row.try_get::<i64, _>("unit_count")
            .map_err(|_| internal_problem(instance))?,
    )
    .map_err(|_| internal_problem(instance))?;
    let chunk_count = u64::try_from(
        row.try_get::<i64, _>("chunk_count")
            .map_err(|_| internal_problem(instance))?,
    )
    .map_err(|_| internal_problem(instance))?;
    Ok(DocumentRecordWire {
        document_id: row
            .try_get("document_id")
            .map_err(|_| internal_problem(instance))?,
        room_id: row
            .try_get("room_id")
            .map_err(|_| internal_problem(instance))?,
        owner_principal_id: row
            .try_get("owner_principal_id")
            .map_err(|_| internal_problem(instance))?,
        filename: row
            .try_get("filename")
            .map_err(|_| internal_problem(instance))?,
        mime_type: row
            .try_get("mime_type")
            .map_err(|_| internal_problem(instance))?,
        kind,
        scope,
        sha256: row
            .try_get("sha256")
            .map_err(|_| internal_problem(instance))?,
        byte_size,
        extraction_status,
        unit_count,
        chunk_count,
        license_class: row
            .try_get("license_class")
            .map_err(|_| internal_problem(instance))?,
        warnings,
        created_at: row
            .try_get("created_at")
            .map_err(|_| internal_problem(instance))?,
    })
}

fn to_extract_kind(kind: DocumentKind) -> ExtractKind {
    match kind {
        DocumentKind::Pdf => ExtractKind::Pdf,
        DocumentKind::Csv => ExtractKind::Csv,
        DocumentKind::Markdown => ExtractKind::Markdown,
        DocumentKind::PlainText => ExtractKind::PlainText,
    }
}

fn derive_document_id(room_id: &str, scope: DocumentScope, sha256: &str, room_seq: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(room_id.as_bytes());
    hasher.update(b":");
    hasher.update(scope.as_str().as_bytes());
    hasher.update(b":");
    hasher.update(sha256.as_bytes());
    hasher.update(b":");
    hasher.update(room_seq.to_string().as_bytes());
    let digest = hasher.finalize();
    let mut suffix = String::with_capacity(16);
    for b in &digest[..8] {
        suffix.push_str(&format!("{b:02x}"));
    }
    format!("doc_{suffix}")
}

fn derive_event_id(document_id: &str, room_seq: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"document.attached:");
    hasher.update(document_id.as_bytes());
    hasher.update(b":");
    hasher.update(room_seq.to_string().as_bytes());
    let digest = hasher.finalize();
    let mut suffix = String::with_capacity(16);
    for b in &digest[..8] {
        suffix.push_str(&format!("{b:02x}"));
    }
    format!("evt_doc_{suffix}")
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    raw.chars().take(max_chars).collect()
}

fn map_vault_error(err: DocumentVaultError, instance: &str) -> Response {
    match err {
        DocumentVaultError::InvalidDocumentId => validation(
            instance,
            "document_id",
            "invalid_identifier",
            "Invalid document identifier.",
        ),
        DocumentVaultError::InvalidFilename => validation(
            instance,
            "filename",
            "invalid_filename",
            "Invalid or unsafe document filename.",
        ),
        DocumentVaultError::UnsupportedMimeType => validation(
            instance,
            "mime_type",
            "unsupported_mime_type",
            "Unsupported document MIME type.",
        ),
        DocumentVaultError::EmptyFile => validation(
            instance,
            "content_base64",
            "empty_file",
            "Document content must not be empty.",
        ),
        DocumentVaultError::FileTooLarge { .. } => validation(
            instance,
            "content_base64",
            "file_too_large",
            "Document exceeds maximum 25 MiB per-file limit.",
        ),
        DocumentVaultError::VaultQuotaExceeded { .. } => validation(
            instance,
            "content_base64",
            "vault_quota_exceeded",
            "Workspace document vault quota exceeded.",
        ),
        DocumentVaultError::InvalidPdfHeader => validation(
            instance,
            "content_base64",
            "invalid_pdf_header",
            "PDF document is missing %PDF- header magic bytes.",
        ),
        DocumentVaultError::ExecutableContentRejected => validation(
            instance,
            "content_base64",
            "executable_rejected",
            "Executable or archive content is rejected.",
        ),
        DocumentVaultError::InvalidUtf8 => validation(
            instance,
            "content_base64",
            "invalid_utf8",
            "Text document must be valid UTF-8.",
        ),
        DocumentVaultError::ContainsNulByte => validation(
            instance,
            "content_base64",
            "contains_nul_byte",
            "Text document must not contain NUL bytes.",
        ),
        DocumentVaultError::MalformedCsv(_) => validation(
            instance,
            "content_base64",
            "malformed_csv",
            "Malformed RFC 4180 CSV structure.",
        ),
        DocumentVaultError::UnsafePath(_) => validation(
            instance,
            "document",
            "unsafe_path",
            "Unsafe document storage path rejected.",
        ),
        DocumentVaultError::NotFound => {
            ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response()
        }
        DocumentVaultError::IntegrityMismatch
        | DocumentVaultError::Database(_)
        | DocumentVaultError::Io(_) => internal_problem(instance),
    }
}

fn map_extract_error(err: DocExtractError, instance: &str) -> Response {
    let (code, message) = match err {
        DocExtractError::EmptyDocument => ("empty_file", "Document content must not be empty."),
        DocExtractError::InvalidChunkBudget => {
            ("invalid_chunk_budget", "Invalid extraction chunk budget.")
        }
        DocExtractError::InvalidUtf8 => ("invalid_utf8", "Text document must be valid UTF-8."),
        DocExtractError::ContainsNulByte => (
            "contains_nul_byte",
            "Text document must not contain NUL bytes.",
        ),
        DocExtractError::InvalidPdfHeader => (
            "invalid_pdf_header",
            "PDF document is missing %PDF- header magic bytes.",
        ),
        DocExtractError::EncryptedPdf => (
            "encrypted_pdf",
            "Encrypted or password-protected PDF is not supported.",
        ),
        DocExtractError::StreamDecompressionLimit => (
            "decompression_limit",
            "PDF stream exceeded safe decompression limit.",
        ),
        DocExtractError::MalformedCsv { .. } => {
            ("malformed_csv", "Malformed RFC 4180 CSV structure.")
        }
    };
    validation(instance, "content_base64", code, message)
}

#[allow(clippy::result_large_err)]
async fn authorize_room_access_conn(
    conn: &mut SqliteConnection,
    room_id: &str,
    caller_id: &str,
    require_writer: bool,
    instance: &str,
    now_utc: &str,
) -> Result<RoomAccessContext, Response> {
    if !is_contract_identifier(room_id) {
        return Err(validation(
            instance,
            "room_id",
            "invalid_identifier",
            "Invalid room identifier.",
        ));
    }
    let room_row = sqlx::query(
        "SELECT rs.room_status, rs.room_kind, rs.expires_at
         FROM rooms r
         JOIN room_settings rs ON rs.room_id = r.id
         WHERE r.id = ?1",
    )
    .bind(room_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    let Some(room_row) = room_row else {
        return Err(ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response());
    };
    let room_status: String = room_row
        .try_get("room_status")
        .map_err(|_| internal_problem(instance))?;
    let room_kind: String = room_row
        .try_get("room_kind")
        .map_err(|_| internal_problem(instance))?;
    let expires_at: Option<String> = room_row
        .try_get("expires_at")
        .map_err(|_| internal_problem(instance))?;

    let member_row = sqlx::query(
        "SELECT rmd.room_role, rmd.status, rmd.history_visible_from_seq
         FROM room_members rm
         JOIN room_member_details rmd
           ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id
         WHERE rm.room_id = ?1 AND rm.principal_id = ?2
         LIMIT 1",
    )
    .bind(room_id)
    .bind(caller_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    let Some(member_row) = member_row else {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    };
    let room_role: String = member_row
        .try_get("room_role")
        .map_err(|_| internal_problem(instance))?;
    let status: String = member_row
        .try_get("status")
        .map_err(|_| internal_problem(instance))?;
    let history_visible_from_seq = u64::try_from(
        member_row
            .try_get::<i64, _>("history_visible_from_seq")
            .map_err(|_| internal_problem(instance))?,
    )
    .map_err(|_| internal_problem(instance))?
    .max(1);
    if status != "active" {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }
    if require_writer && !matches!(room_role.as_str(), "owner" | "member") {
        return Err(ProblemDetails::forbidden(ForbiddenCode::Forbidden, instance).into_response());
    }
    if require_writer {
        if room_status == "expired" {
            return Err(room_conflict_response(
                RoomConflictCode::RoomExpired,
                instance,
            ));
        }
        if room_status == "archived" {
            return Err(room_conflict_response(
                RoomConflictCode::RoomReadOnly,
                instance,
            ));
        }
        if room_kind == "temporary" {
            if let Some(exp_raw) = expires_at.as_deref() {
                let exp_dt =
                    parse_utc_timestamp(exp_raw).ok_or_else(|| internal_problem(instance))?;
                let now_dt =
                    parse_utc_timestamp(now_utc).ok_or_else(|| internal_problem(instance))?;
                if now_dt >= exp_dt {
                    return Err(room_conflict_response(
                        RoomConflictCode::RoomExpired,
                        instance,
                    ));
                }
            }
        }
    }
    Ok(RoomAccessContext {
        room_role,
        history_visible_from_seq,
    })
}

async fn authorize_room_access(
    pool: &SqlitePool,
    room_id: &str,
    caller_id: &str,
    require_writer: bool,
    instance: &str,
    now_utc: &str,
) -> Result<RoomAccessContext, Response> {
    let mut conn = pool
        .acquire()
        .await
        .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    authorize_room_access_conn(
        &mut conn,
        room_id,
        caller_id,
        require_writer,
        instance,
        now_utc,
    )
    .await
}

async fn next_room_sequence(
    conn: &mut SqliteConnection,
    room_id: &str,
    instance: &str,
) -> Result<(u64, u64), Response> {
    let head = sqlx::query(
        "SELECT revision, last_event_sequence FROM room_mutation_heads WHERE room_id = ?1",
    )
    .bind(room_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    let Some(row) = head else {
        return Err(ProblemDetails::not_found(NotFoundCode::NotFound, instance).into_response());
    };
    let rev = u64::try_from(
        row.try_get::<i64, _>("revision")
            .map_err(|_| internal_problem(instance))?,
    )
    .map_err(|_| internal_problem(instance))?;
    let seq = u64::try_from(
        row.try_get::<i64, _>("last_event_sequence")
            .map_err(|_| internal_problem(instance))?,
    )
    .map_err(|_| internal_problem(instance))?;
    let next_rev = rev
        .checked_add(1)
        .ok_or_else(|| internal_problem(instance))?;
    let next_seq = seq
        .checked_add(1)
        .ok_or_else(|| internal_problem(instance))?;
    sqlx::query(
        "UPDATE room_mutation_heads SET revision = ?1, last_event_sequence = ?2 WHERE room_id = ?3",
    )
    .bind(i64::try_from(next_rev).map_err(|_| internal_problem(instance))?)
    .bind(i64::try_from(next_seq).map_err(|_| internal_problem(instance))?)
    .bind(room_id)
    .execute(&mut *conn)
    .await
    .map_err(|_| ProblemDetails::unavailable(instance).into_response())?;
    Ok((next_rev, next_seq))
}

/// Checks whether a room has zero other human members (strictly owner-private).
pub async fn room_is_strictly_owner_private(
    pool: &SqlitePool,
    room_id: &str,
    owner_principal_id: &str,
) -> Result<bool, sqlx::Error> {
    let other_humans: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)
         FROM room_members rm
         JOIN principals p ON p.id = rm.principal_id
         WHERE rm.room_id = ?1
           AND p.kind = 'human'
           AND rm.principal_id <> ?2",
    )
    .bind(room_id)
    .bind(owner_principal_id)
    .fetch_one(pool)
    .await?;
    Ok(other_humans == 0)
}

// ============================================================================
// Route handlers
// ============================================================================

async fn list_documents(
    State(state): State<DocumentsRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    room_path: Result<Path<String>, PathRejection>,
) -> Response {
    let Path(room_id) = match room_path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/documents",
                "room_id",
                "invalid_identifier",
                "Invalid room path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/documents");
    let now_utc = now_utc_rfc3339(state.mode);
    let caller_id = caller.session.principal.principal_id.as_str();
    let access =
        match authorize_room_access(&state.pool, &room_id, caller_id, false, &instance, &now_utc)
            .await
        {
            Ok(a) => a,
            Err(resp) => return resp,
        };

    let rows = match sqlx::query(
        "SELECT document_id, room_id, owner_principal_id, filename, mime_type, kind,
                scope, sha256, byte_size, extraction_status, unit_count, chunk_count,
                license_class, warnings_json, room_seq, created_at
         FROM documents
         WHERE room_id = ?1
           AND (
               (scope = 'room_shared' AND room_seq >= ?3)
               OR (scope = 'owner_private' AND owner_principal_id = ?2)
           )
         ORDER BY created_at DESC, document_id ASC
         LIMIT 500",
    )
    .bind(&room_id)
    .bind(caller_id)
    .bind(i64::try_from(access.history_visible_from_seq).unwrap_or(1))
    .fetch_all(&state.pool)
    .await
    {
        Ok(r) => r,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };

    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let kind_raw: String = row.try_get("kind").unwrap_or_default();
        let scope_raw: String = row.try_get("scope").unwrap_or_default();
        let status_raw: String = row.try_get("extraction_status").unwrap_or_default();
        let warnings_json: String = row.try_get("warnings_json").unwrap_or_else(|_| "[]".into());
        let warnings: Vec<String> = serde_json::from_str(&warnings_json).unwrap_or_default();
        let (Some(kind), Some(scope), Some(extraction_status)) = (
            DocumentKind::parse(&kind_raw),
            DocumentScope::parse(&scope_raw),
            DocumentExtractionStatus::parse(&status_raw),
        ) else {
            return internal_problem(&instance);
        };
        items.push(DocumentRecordWire {
            document_id: row.try_get("document_id").unwrap_or_default(),
            room_id: row.try_get("room_id").unwrap_or_default(),
            owner_principal_id: row.try_get("owner_principal_id").unwrap_or_default(),
            filename: row.try_get("filename").unwrap_or_default(),
            mime_type: row.try_get("mime_type").unwrap_or_default(),
            kind,
            scope,
            sha256: row.try_get("sha256").unwrap_or_default(),
            byte_size: u64::try_from(row.try_get::<i64, _>("byte_size").unwrap_or(0)).unwrap_or(0),
            extraction_status,
            unit_count: u64::try_from(row.try_get::<i64, _>("unit_count").unwrap_or(0))
                .unwrap_or(0),
            chunk_count: u64::try_from(row.try_get::<i64, _>("chunk_count").unwrap_or(0))
                .unwrap_or(0),
            license_class: row
                .try_get("license_class")
                .unwrap_or_else(|_| USER_SUPPLIED_LICENSE.to_owned()),
            warnings,
            created_at: row.try_get("created_at").unwrap_or_default(),
        });
    }

    let vault_used_bytes = match state.vault().vault_usage_bytes().await {
        Ok(b) => b,
        Err(err) => return map_vault_error(err, &instance),
    };

    json_response(
        StatusCode::OK,
        DocumentListResponseWire {
            room_id,
            items,
            vault_used_bytes,
            vault_cap_bytes: state.vault_cap_bytes,
        },
    )
}

async fn upload_document(
    State(state): State<DocumentsRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    room_path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Path(room_id) = match room_path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/documents",
                "room_id",
                "invalid_identifier",
                "Invalid room path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/documents");
    if caller.session.principal.kind != "human" {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }
    let caller_id = caller.session.principal.principal_id.as_str();
    if !is_application_json(&headers) {
        return validation(
            &instance,
            "content-type",
            "invalid_content_type",
            "Expected application/json request body.",
        );
    }
    let raw_bytes = match extract_strict_json_bytes(&instance, body, MAX_DOCUMENT_UPLOAD_BODY_BYTES)
    {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let req: DocumentUploadRequest = match serde_json::from_slice(&raw_bytes) {
        Ok(r) => r,
        Err(_) => {
            return validation(
                &instance,
                "$body",
                "invalid_document_request",
                "Invalid document upload request body.",
            );
        }
    };
    if let Some(key) = req.idempotency_key.as_deref() {
        if !valid_idempotency_key(key) {
            return validation(
                &instance,
                "idempotency_key",
                "invalid_idempotency_key",
                "Invalid idempotency key.",
            );
        }
    }
    if let Err(err) = validate_filename(&req.filename) {
        return map_vault_error(err, &instance);
    }
    let Some(doc_kind) = DocumentKind::from_mime(&req.mime_type) else {
        return validation(
            &instance,
            "mime_type",
            "unsupported_mime_type",
            "Unsupported document MIME type.",
        );
    };

    let now_utc = now_utc_rfc3339(state.mode);
    if let Err(resp) =
        authorize_room_access(&state.pool, &room_id, caller_id, true, &instance, &now_utc).await
    {
        return resp;
    }

    // Offload base64 decoding + pure-Rust extraction onto blocking worker pool.
    let b64 = req.content_base64;
    let extract_kind = to_extract_kind(doc_kind);
    let mime_for_check = req.mime_type.clone();
    let decoded_and_extracted = tokio::task::spawn_blocking(move || {
        let decoded = BASE64_STANDARD
            .decode(b64.trim())
            .map_err(|_| "invalid_base64")?;
        if decoded.is_empty() {
            return Err("empty_file");
        }
        if decoded.len() as u64 > MAX_DOCUMENT_BYTES {
            return Err("file_too_large");
        }
        let vault_check = validate_content(&mime_for_check, &decoded);
        let extracted = if vault_check.is_ok() {
            Some(extract_document(
                extract_kind,
                &decoded,
                DEFAULT_CHUNK_MAX_CHARS,
            ))
        } else {
            None
        };
        Ok((decoded, vault_check, extracted))
    })
    .await;

    let (decoded_bytes, vault_check, extraction_opt) = match decoded_and_extracted {
        Ok(Ok(triple)) => triple,
        Ok(Err("invalid_base64")) => {
            return validation(
                &instance,
                "content_base64",
                "invalid_base64",
                "Invalid base64 document payload.",
            );
        }
        Ok(Err("empty_file")) => {
            return validation(
                &instance,
                "content_base64",
                "empty_file",
                "Document must not be empty.",
            );
        }
        Ok(Err("file_too_large")) => {
            return validation(
                &instance,
                "content_base64",
                "file_too_large",
                "Document exceeds maximum 25 MiB per-file limit.",
            );
        }
        Ok(Err(_)) | Err(_) => return internal_problem(&instance),
    };

    if let Err(err) = vault_check {
        return map_vault_error(err, &instance);
    }
    let extracted = match extraction_opt.expect("vault check ok") {
        Ok(e) => e,
        Err(err) => return map_extract_error(err, &instance),
    };

    let extraction_status = match extracted.status {
        ExtractStatus::Extracted => DocumentExtractionStatus::Extracted,
        ExtractStatus::ImageOnlyNoText => DocumentExtractionStatus::ImageOnlyNoText,
    };
    let warnings: Vec<String> = extracted
        .warnings
        .into_iter()
        .take(16)
        .map(|w| truncate_chars(&w, 320))
        .collect();
    let unit_count = extracted.unit_count as u64;
    let chunk_count = extracted.chunks.len() as u64;
    let sha256 = terminalq_store::documents::sha256_hex(&decoded_bytes);
    let request_fp = req.idempotency_key.as_ref().map(|_| {
        upload_request_fingerprint(&room_id, req.scope, &req.filename, &req.mime_type, &sha256)
    });

    // Execute membership check, idempotency lookup, sequence bump, resource row,
    // vault store, FTS5 chunk inserts, and durable `document.attached` event in
    // ONE transaction.
    let vault = state.vault();
    let mut tx = match state.pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(t) => t,
        Err(_) => return ProblemDetails::unavailable(&instance).into_response(),
    };
    let mut written_blob_sha: Option<String> = None;

    let tx_outcome: Result<DocumentRecordWire, Response> = async {
        let _ = authorize_room_access_conn(&mut tx, &room_id, caller_id, true, &instance, &now_utc)
            .await?;

        if let (Some(key), Some(fp)) = (req.idempotency_key.as_deref(), request_fp.as_ref()) {
            let existing = sqlx::query(
                "SELECT room_id, request_fingerprint, resource_id
                 FROM idempotency_records
                 WHERE principal_id = ?1 AND operation = 'document.upload' AND idempotency_key = ?2",
            )
            .bind(caller_id)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
            if let Some(row) = existing {
                let stored_room: String = row
                    .try_get("room_id")
                    .map_err(|_| internal_problem(&instance))?;
                let stored_fp: Vec<u8> = row
                    .try_get("request_fingerprint")
                    .map_err(|_| internal_problem(&instance))?;
                let resource_id: String = row
                    .try_get("resource_id")
                    .map_err(|_| internal_problem(&instance))?;
                if stored_room != room_id || stored_fp.as_slice() != fp.as_slice() {
                    return Err(room_conflict_response(
                        RoomConflictCode::ConflictingIdempotencyKey,
                        &instance,
                    ));
                }
                let doc_row = sqlx::query(
                    "SELECT document_id, room_id, owner_principal_id, filename, mime_type, kind,
                            scope, sha256, byte_size, extraction_status, unit_count, chunk_count,
                            license_class, warnings_json, created_at
                     FROM documents
                     WHERE room_id = ?1 AND document_id = ?2",
                )
                .bind(&room_id)
                .bind(&resource_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;
                return match doc_row {
                    Some(d) => decode_document_wire(&d, &instance),
                    None => Err(room_conflict_response(
                        RoomConflictCode::ConflictingIdempotencyKey,
                        &instance,
                    )),
                };
            }
        }

        let (room_rev, room_seq) = next_room_sequence(&mut tx, &room_id, &instance).await?;
        let document_id = derive_document_id(&room_id, req.scope, &sha256, room_seq);

        sqlx::query(
            "INSERT INTO resources (id, owner_principal_id, room_id, created_at)
             VALUES (?1, NULL, ?2, ?3)",
        )
        .bind(&document_id)
        .bind(&room_id)
        .bind(&now_utc)
        .execute(&mut *tx)
        .await
        .map_err(|_| ProblemDetails::unavailable(&instance).into_response())?;

        let (stored, wrote_sha) = vault
            .store_document_tx(
                &mut tx,
                StoreDocumentRequest {
                    document_id: document_id.clone(),
                    room_id: room_id.clone(),
                    owner_principal_id: caller_id.to_owned(),
                    filename: req.filename,
                    mime_type: req.mime_type,
                    scope: req.scope,
                    bytes: decoded_bytes,
                    room_seq,
                    created_at: now_utc.clone(),
                    extraction_status,
                    unit_count,
                    chunk_count,
                    warnings,
                },
            )
            .await
            .map_err(|err| map_vault_error(err, &instance))?;
        written_blob_sha = wrote_sha;

        let chunk_inputs: Vec<DocumentChunkInput> = extracted
            .chunks
            .into_iter()
            .map(|chunk| {
                let chunk_seq = u32::try_from(chunk.chunk_seq).unwrap_or(0);
                let page_or_row = u32::try_from(chunk.page_or_row).unwrap_or(1).max(1);
                DocumentChunkInput {
                    chunk_id: format!("chk_{}_{}", &document_id[4..], chunk_seq),
                    chunk_seq,
                    page_or_row,
                    char_start: chunk.char_start as u64,
                    char_end: chunk.char_end as u64,
                    text: truncate_chars(&chunk.text, MAX_EXCERPT_TEXT_CHARS),
                }
            })
            .collect();
        if !chunk_inputs.is_empty() {
            insert_document_chunks_tx(
                &mut tx,
                &stored.document_id,
                &stored.room_id,
                stored.scope,
                &stored.owner_principal_id,
                &chunk_inputs,
            )
            .await
            .map_err(|_| internal_problem(&instance))?;
        }

        // Durable privacy-preserving `document.attached` event (NO filename or bytes).
        let event_id = derive_event_id(&stored.document_id, room_seq);
        let event_payload = serde_json::json!({
            "document_id": stored.document_id,
            "room_id": stored.room_id,
            "scope": stored.scope.as_str(),
            "kind": stored.kind.as_str(),
            "sha256": stored.sha256,
            "byte_size": stored.byte_size,
            "extraction_status": stored.extraction_status.as_str(),
            "unit_count": stored.unit_count,
            "chunk_count": stored.chunk_count,
            "revision": 1,
            "created_at": stored.created_at,
        });
        sqlx::query(
            "INSERT INTO durable_events (
                 event_id, room_id, room_sequence, event_type, entity_id, entity_revision,
                 cause_kind, actor_principal_id, occurred_at, payload_json
             ) VALUES (?1, ?2, ?3, 'document.attached', ?4, 1, 'mutation', ?5, ?6, ?7)",
        )
        .bind(&event_id)
        .bind(&stored.room_id)
        .bind(i64::try_from(room_seq).unwrap_or(1))
        .bind(&stored.document_id)
        .bind(caller_id)
        .bind(&now_utc)
        .bind(event_payload.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| internal_problem(&instance))?;

        if let (Some(key), Some(fp)) = (req.idempotency_key.as_deref(), request_fp.as_ref()) {
            sqlx::query(
                "INSERT INTO idempotency_records (
                     principal_id, room_id, operation, idempotency_key, request_fingerprint,
                     resource_id, room_revision, entity_revision, first_event_sequence,
                     last_event_sequence, created_at
                 ) VALUES (?1, ?2, 'document.upload', ?3, ?4, ?5, ?6, 1, ?7, ?7, ?8)",
            )
            .bind(caller_id)
            .bind(&stored.room_id)
            .bind(key)
            .bind(fp.as_slice())
            .bind(&stored.document_id)
            .bind(i64::try_from(room_rev).map_err(|_| internal_problem(&instance))?)
            .bind(i64::try_from(room_seq).map_err(|_| internal_problem(&instance))?)
            .bind(&now_utc)
            .execute(&mut *tx)
            .await
            .map_err(|_| internal_problem(&instance))?;
        }

        Ok(DocumentRecordWire::from(stored))
    }
    .await;

    match tx_outcome {
        Ok(wire) => {
            if tx.commit().await.is_err() {
                vault.cleanup_uncommitted_blob(written_blob_sha.as_deref());
                return internal_problem(&instance);
            }
            json_response(StatusCode::CREATED, wire)
        }
        Err(resp) => {
            let _ = tx.rollback().await;
            vault.cleanup_uncommitted_blob(written_blob_sha.as_deref());
            resp
        }
    }
}

async fn get_document_excerpts(
    State(state): State<DocumentsRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    path: Result<Path<(String, String)>, PathRejection>,
    query: Result<Query<ExcerptsQuery>, QueryRejection>,
) -> Response {
    let Path((room_id, document_id)) = match path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/documents",
                "path",
                "invalid_identifier",
                "Invalid document path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/documents/{document_id}/excerpts");
    let Query(query) = match query {
        Ok(q) => q,
        Err(_) => {
            return validation(
                &instance,
                "$query",
                "invalid_query",
                "Invalid excerpts query parameters.",
            );
        }
    };
    let caller_id = caller.session.principal.principal_id.as_str();
    if validate_document_id(&document_id).is_err() {
        return validation(
            &instance,
            "document_id",
            "invalid_identifier",
            "Invalid document identifier.",
        );
    }
    if query.page_or_row == Some(0) {
        return validation(
            &instance,
            "page_or_row",
            "invalid_range",
            "page_or_row must be at least 1.",
        );
    }
    if let Some(q) = query.q.as_deref() {
        if q.trim().is_empty() || q.chars().count() > 200 {
            return validation(
                &instance,
                "q",
                "invalid_length",
                "Search query must be between 1 and 200 characters.",
            );
        }
    }

    let now_utc = now_utc_rfc3339(state.mode);
    let access =
        match authorize_room_access(&state.pool, &room_id, caller_id, false, &instance, &now_utc)
            .await
        {
            Ok(a) => a,
            Err(resp) => return resp,
        };

    let doc = match state.vault().get_document(&room_id, &document_id).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response();
        }
        Err(err) => return map_vault_error(err, &instance),
    };

    // Fail closed: hide owner_private from non-owners and pre-history room_shared from late joiners.
    match doc.scope {
        DocumentScope::OwnerPrivate if doc.owner_principal_id != caller_id => {
            return ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response();
        }
        DocumentScope::RoomShared if doc.room_seq < access.history_visible_from_seq => {
            return ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response();
        }
        _ => {}
    }

    let allow_owner_private = doc.owner_principal_id == caller_id;
    let loc_prefix = doc.kind.locator_prefix();

    let excerpts = if let Some(q) = query.q.as_deref() {
        let hits = match search_document_chunks(
            &state.pool,
            &DocumentSearchQuery {
                room_id: room_id.clone(),
                caller_principal_id: caller_id.to_owned(),
                allow_owner_private,
                history_visible_from_seq: access.history_visible_from_seq,
                document_id: Some(document_id.clone()),
                page_or_row: query.page_or_row,
                query: q.to_owned(),
                limit: 50,
            },
        )
        .await
        {
            Ok(h) => h,
            Err(_) => return internal_problem(&instance),
        };
        hits.into_iter()
            .take(MAX_EXCERPTS_RETURNED)
            .map(|h| {
                let locator_label = doc.kind.locator_label(h.page_or_row);
                DocumentExcerptWire {
                    chunk_seq: h.chunk_seq,
                    page_or_row: h.page_or_row,
                    locator_label,
                    section_title: None,
                    char_start: h.char_start,
                    char_end: h.char_end,
                    text: truncate_chars(&h.text, MAX_EXCERPT_TEXT_CHARS),
                    citation_id: format!("{}#{loc_prefix}{}", h.document_id, h.page_or_row),
                }
            })
            .collect()
    } else {
        let chunks = match list_document_chunks(
            &state.pool,
            &room_id,
            &document_id,
            caller_id,
            allow_owner_private,
            access.history_visible_from_seq,
        )
        .await
        {
            Ok(c) => c,
            Err(_) => return internal_problem(&instance),
        };
        chunks
            .into_iter()
            .filter(|c| query.page_or_row.is_none_or(|p| c.page_or_row == p))
            .take(MAX_EXCERPTS_RETURNED)
            .map(|c| {
                let locator_label = doc.kind.locator_label(c.page_or_row);
                DocumentExcerptWire {
                    chunk_seq: c.chunk_seq,
                    page_or_row: c.page_or_row,
                    locator_label,
                    section_title: None,
                    char_start: c.char_start,
                    char_end: c.char_end,
                    text: truncate_chars(&c.text, MAX_EXCERPT_TEXT_CHARS),
                    citation_id: format!("{}#{loc_prefix}{}", c.document_id, c.page_or_row),
                }
            })
            .collect()
    };

    json_response(
        StatusCode::OK,
        DocumentExcerptListResponseWire {
            document_id: doc.document_id,
            room_id: doc.room_id,
            scope: doc.scope,
            filename: doc.filename,
            extraction_status: doc.extraction_status,
            license_class: doc.license_class,
            excerpts,
        },
    )
}

async fn delete_document(
    State(state): State<DocumentsRoutesState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let Path((room_id, document_id)) = match path {
        Ok(p) => p,
        Err(_) => {
            return validation(
                "/api/v1/rooms/documents",
                "path",
                "invalid_identifier",
                "Invalid document path.",
            );
        }
    };
    let instance = format!("/api/v1/rooms/{room_id}/documents/{document_id}");
    if caller.session.principal.kind != "human" {
        return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
    }
    let caller_id = caller.session.principal.principal_id.as_str();
    if validate_document_id(&document_id).is_err() {
        return validation(
            &instance,
            "document_id",
            "invalid_identifier",
            "Invalid document identifier.",
        );
    }
    let now_utc = now_utc_rfc3339(state.mode);
    let access =
        match authorize_room_access(&state.pool, &room_id, caller_id, true, &instance, &now_utc)
            .await
        {
            Ok(a) => a,
            Err(resp) => return resp,
        };

    let vault = state.vault();
    let doc = match vault.get_document(&room_id, &document_id).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response();
        }
        Err(err) => return map_vault_error(err, &instance),
    };
    match doc.scope {
        DocumentScope::OwnerPrivate if doc.owner_principal_id != caller_id => {
            return ProblemDetails::not_found(NotFoundCode::NotFound, &instance).into_response();
        }
        DocumentScope::RoomShared
            if doc.owner_principal_id != caller_id && access.room_role != "owner" =>
        {
            return ProblemDetails::forbidden(ForbiddenCode::Forbidden, &instance).into_response();
        }
        _ => {}
    }

    let outcome = match vault.delete_document_detailed(&room_id, &document_id).await {
        Ok(o) => o,
        Err(err) => return map_vault_error(err, &instance),
    };
    let vault_used_bytes = match vault.vault_usage_bytes().await {
        Ok(b) => b,
        Err(err) => return map_vault_error(err, &instance),
    };

    json_response(
        StatusCode::OK,
        DocumentDeleteResultWire {
            document_id,
            room_id,
            deleted: outcome.deleted,
            blob_unlinked: outcome.blob_unlinked,
            vault_used_bytes,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::SessionPrincipal;
    use crate::bot_tools_live::{
        LIVE_TOOL_DOCUMENT_RETRIEVE, LocalDocumentToolContext, PlannedLiveToolCall,
        execute_live_tool_with_context,
    };
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt as _;
    use std::collections::BTreeSet;
    use terminalq_store::startup::open_local;
    use tower::ServiceExt as _;

    fn principal_router(
        pool: SqlitePool,
        vault_root: PathBuf,
        id: &'static str,
        role: &'static str,
    ) -> (Router, String) {
        let principal = SessionPrincipal {
            principal_id: id,
            display_name: id,
            role,
            kind: "human",
            owner_principal_id: Some("prn_owner"),
        };
        let auth = AuthState::from_bootstrap_secret_for_principal(
            "test-secret-1234",
            Mode::Synthetic,
            principal,
        );
        let established = auth.exchange("test-secret-1234").expect("exchange");
        let cookie = format!("tq_session={}", established.credential);
        let state = DocumentsRoutesState::new(auth, Mode::Synthetic, pool, vault_root);
        (router(state), cookie)
    }

    async fn setup_app() -> (PathBuf, SqlitePool, Router, String, Router, String) {
        let seq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tq-docs-api-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pool = open_local(&dir.join("store.sqlite3"), true)
            .await
            .expect("open store");
        for (id, name) in [("prn_owner", "Owner"), ("prn_member", "Member")] {
            sqlx::query(
                "INSERT INTO principals (id, kind, display_name, created_at)
                 VALUES (?1, 'human', ?2, '2026-01-10T09:00:00Z')",
            )
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await
            .expect("principal");
        }
        sqlx::query(
            "INSERT INTO rooms (id, owner_principal_id, title, created_at)
             VALUES ('room_docs_test', 'prn_owner', 'Docs Desk', '2026-01-10T09:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("room");
        sqlx::query(
            "INSERT OR IGNORE INTO room_mutation_heads (room_id, revision, last_event_sequence)
             VALUES ('room_docs_test', 0, 0)",
        )
        .execute(&pool)
        .await
        .expect("mutation head");
        sqlx::query(
            "INSERT OR IGNORE INTO room_members (room_id, principal_id, role)
             VALUES ('room_docs_test', 'prn_owner', 'owner')",
        )
        .execute(&pool)
        .await
        .expect("owner member");
        sqlx::query(
            "INSERT OR REPLACE INTO room_member_details (room_id, principal_id, room_role, status, handle, joined_at, history_visible_from_seq)
             VALUES ('room_docs_test', 'prn_owner', 'owner', 'active', '@owner', '2026-01-10T09:00:00Z', 1)",
        )
        .execute(&pool)
        .await
        .expect("owner details");
        sqlx::query(
            "INSERT INTO room_members (room_id, principal_id, role)
             VALUES ('room_docs_test', 'prn_member', 'member')",
        )
        .execute(&pool)
        .await
        .expect("member");
        sqlx::query(
            "INSERT OR REPLACE INTO room_member_details (room_id, principal_id, room_role, status, handle, joined_at, history_visible_from_seq)
             VALUES ('room_docs_test', 'prn_member', 'member', 'active', '@member', '2026-01-10T09:00:00Z', 2)",
        )
        .execute(&pool)
        .await
        .expect("member details");

        let vault_root = dir.join("documents");
        let (owner_app, owner_cookie) =
            principal_router(pool.clone(), vault_root.clone(), "prn_owner", "owner");
        let (member_app, member_cookie) =
            principal_router(pool.clone(), vault_root, "prn_member", "member");
        (
            dir,
            pool,
            owner_app,
            owner_cookie,
            member_app,
            member_cookie,
        )
    }

    #[tokio::test]
    async fn documents_api_upload_list_excerpts_isolation_and_delete() {
        let (dir, pool, app, owner_cookie, member_app, member_cookie) = setup_app().await;

        // 1. Upload owner_private CSV (seq 1)
        let csv_bytes = b"ticker,margin\nNVDA,75.2\nAMD,53.1\n";
        let req_priv = serde_json::json!({
            "filename": "private-margins.csv",
            "mime_type": "text/csv",
            "scope": "owner_private",
            "content_base64": BASE64_STANDARD.encode(csv_bytes),
        });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/rooms/room_docs_test/documents")
                    .header("host", "127.0.0.1:7313")
                    .header("origin", "http://127.0.0.1:7313")
                    .header("content-type", "application/json")
                    .header("cookie", &owner_cookie)
                    .body(Body::from(req_priv.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        assert_eq!(
            resp.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let body_bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let priv_doc: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        let priv_id = priv_doc["document_id"].as_str().unwrap().to_owned();
        assert_eq!(priv_doc["license_class"], "user_supplied");
        assert_eq!(priv_doc["extraction_status"], "extracted");

        // Confirm durable event `document.attached` contains NO filename!
        let payload_json: String = sqlx::query_scalar(
            "SELECT payload_json FROM durable_events WHERE event_type = 'document.attached' AND entity_id = ?1",
        )
        .bind(&priv_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!payload_json.contains("private-margins.csv"));

        // 2. Non-owner member list hides owner_private, excerpts returns 404, delete returns 404.
        let list_resp = member_app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/rooms/room_docs_test/documents")
                    .header("host", "127.0.0.1:7313")
                    .header("cookie", &member_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_val: serde_json::Value =
            serde_json::from_slice(&list_resp.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(list_val["items"].as_array().unwrap().len(), 0);

        let exc_denied = member_app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!(
                        "/api/v1/rooms/room_docs_test/documents/{priv_id}/excerpts"
                    ))
                    .header("host", "127.0.0.1:7313")
                    .header("cookie", &member_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(exc_denied.status(), StatusCode::NOT_FOUND);

        let del_denied = member_app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/rooms/room_docs_test/documents/{priv_id}"))
                    .header("host", "127.0.0.1:7313")
                    .header("origin", "http://127.0.0.1:7313")
                    .header("cookie", &member_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_denied.status(), StatusCode::NOT_FOUND);

        // 3. Upload room_shared markdown doc (seq 2 >= member history_visible_from_seq=2)
        let md_bytes = b"# Guidance\nGross margin guidance raised to 76 percent for Q4.\n";
        let req_shared = serde_json::json!({
            "filename": "q4-guidance.md",
            "mime_type": "text/markdown",
            "scope": "room_shared",
            "content_base64": BASE64_STANDARD.encode(md_bytes),
        });
        let resp_shared = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/rooms/room_docs_test/documents")
                    .header("host", "127.0.0.1:7313")
                    .header("origin", "http://127.0.0.1:7313")
                    .header("content-type", "application/json")
                    .header("cookie", &owner_cookie)
                    .body(Body::from(req_shared.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_shared.status(), StatusCode::CREATED);
        let shared_val: serde_json::Value =
            serde_json::from_slice(&resp_shared.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let shared_id = shared_val["document_id"].as_str().unwrap().to_owned();

        // Member sees shared doc excerpts with exact locator matching bot output (`#r1`).
        let exc_ok = member_app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!(
                        "/api/v1/rooms/room_docs_test/documents/{shared_id}/excerpts?q=guidance"
                    ))
                    .header("host", "127.0.0.1:7313")
                    .header("cookie", &member_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(exc_ok.status(), StatusCode::OK);
        let exc_val: serde_json::Value =
            serde_json::from_slice(&exc_ok.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(exc_val["license_class"], "user_supplied");
        let excerpts = exc_val["excerpts"].as_array().unwrap();
        assert!(!excerpts.is_empty());
        assert_eq!(excerpts[0]["citation_id"], format!("{shared_id}#r1"));
        assert_eq!(excerpts[0]["locator_label"], "r.1");

        // Malformed excerpts query returns RFC 9457 ProblemDetails (not plain text).
        let bad_q = member_app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!(
                        "/api/v1/rooms/room_docs_test/documents/{shared_id}/excerpts?page_or_row=abc"
                    ))
                    .header("host", "127.0.0.1:7313")
                    .header("cookie", &member_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_q.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            bad_q
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/problem+json")
        );

        // Idempotent upload replay returns the original document without advancing room seq;
        // reusing the same idempotency_key with a different payload returns 409 conflict.
        let idem_body = serde_json::json!({
            "filename": "idem.md",
            "mime_type": "text/markdown",
            "scope": "room_shared",
            "content_base64": BASE64_STANDARD.encode(b"# Idem\nReplay check\n"),
            "idempotency_key": "doc-idem-key-0001",
        });
        let idem_1 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/rooms/room_docs_test/documents")
                    .header("host", "127.0.0.1:7313")
                    .header("origin", "http://127.0.0.1:7313")
                    .header("content-type", "application/json")
                    .header("cookie", &owner_cookie)
                    .body(Body::from(idem_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(idem_1.status(), StatusCode::CREATED);
        let idem_1_val: serde_json::Value =
            serde_json::from_slice(&idem_1.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let seq_idem_1: i64 = sqlx::query_scalar(
            "SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = 'room_docs_test'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let idem_2 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/rooms/room_docs_test/documents")
                    .header("host", "127.0.0.1:7313")
                    .header("origin", "http://127.0.0.1:7313")
                    .header("content-type", "application/json")
                    .header("cookie", &owner_cookie)
                    .body(Body::from(idem_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(idem_2.status(), StatusCode::CREATED);
        let idem_2_val: serde_json::Value =
            serde_json::from_slice(&idem_2.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(idem_1_val["document_id"], idem_2_val["document_id"]);
        let seq_idem_2: i64 = sqlx::query_scalar(
            "SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = 'room_docs_test'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(seq_idem_1, seq_idem_2);

        let mut idem_conflict_body = idem_body.clone();
        idem_conflict_body["content_base64"] =
            serde_json::json!(BASE64_STANDARD.encode(b"# Idem\nDifferent payload\n"));
        let idem_conflict = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/rooms/room_docs_test/documents")
                    .header("host", "127.0.0.1:7313")
                    .header("origin", "http://127.0.0.1:7313")
                    .header("content-type", "application/json")
                    .header("cookie", &owner_cookie)
                    .body(Body::from(idem_conflict_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(idem_conflict.status(), StatusCode::CONFLICT);

        // 4. Shared-room bot guard denies owner_private and cites room_shared cleanly.
        let strictly_private = room_is_strictly_owner_private(&pool, "room_docs_test", "prn_owner")
            .await
            .unwrap();
        assert!(!strictly_private);

        let mut enabled = BTreeSet::new();
        enabled.insert(LIVE_TOOL_DOCUMENT_RETRIEVE.to_owned());
        let egress = crate::bot_egress::BotEgressPolicy::default();
        let call = PlannedLiveToolCall {
            tool: LIVE_TOOL_DOCUMENT_RETRIEVE.to_owned(),
            arguments: serde_json::json!({ "query": "margin" }),
        };
        let shared_outcome = execute_live_tool_with_context(
            &call,
            &enabled,
            &egress,
            &[],
            Some(&LocalDocumentToolContext {
                pool: pool.clone(),
                room_id: "room_docs_test".to_owned(),
                caller_principal_id: "prn_owner".to_owned(),
                allow_owner_private: false,
                history_visible_from_seq: 1,
            }),
        )
        .await;
        assert!(shared_outcome.ok);
        assert!(shared_outcome.content.contains(&format!("{shared_id}#r1")));
        assert!(
            shared_outcome
                .content
                .contains("license_class=user_supplied")
        );
        assert!(!shared_outcome.content.contains(&priv_id));

        let priv_outcome = execute_live_tool_with_context(
            &call,
            &enabled,
            &egress,
            &[],
            Some(&LocalDocumentToolContext {
                pool: pool.clone(),
                room_id: "room_docs_test".to_owned(),
                caller_principal_id: "prn_owner".to_owned(),
                allow_owner_private: true,
                history_visible_from_seq: 1,
            }),
        )
        .await;
        assert!(priv_outcome.ok);
        assert!(priv_outcome.content.contains(&priv_id));
        assert!(priv_outcome.content.contains("license_class=user_supplied"));

        // 5. Reject spoofed executable pretending to be PDF with zero sequence gap.
        let seq_before: i64 = sqlx::query_scalar(
            "SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = 'room_docs_test'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let spoof = serde_json::json!({
            "filename": "evil.pdf",
            "mime_type": "application/pdf",
            "scope": "owner_private",
            "content_base64": BASE64_STANDARD.encode(b"\x7fELFnotapdf"),
        });
        let spoof_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/rooms/room_docs_test/documents")
                    .header("host", "127.0.0.1:7313")
                    .header("origin", "http://127.0.0.1:7313")
                    .header("content-type", "application/json")
                    .header("cookie", &owner_cookie)
                    .body(Body::from(spoof.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(spoof_resp.status(), StatusCode::BAD_REQUEST);
        let seq_after: i64 = sqlx::query_scalar(
            "SELECT last_event_sequence FROM room_mutation_heads WHERE room_id = 'room_docs_test'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(seq_before, seq_after);

        // 6. Owner deletes private doc -> blob unlinked cleanly.
        let del_resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/rooms/room_docs_test/documents/{priv_id}"))
                    .header("host", "127.0.0.1:7313")
                    .header("origin", "http://127.0.0.1:7313")
                    .header("cookie", &owner_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_resp.status(), StatusCode::OK);
        let del_val: serde_json::Value =
            serde_json::from_slice(&del_resp.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(del_val["deleted"], true);
        assert_eq!(del_val["blob_unlinked"], true);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
