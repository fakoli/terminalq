//! SQLite FTS5 chunk index and scope-isolated BM25 search for the Local Document Vault
//! (PRD-14 `T1403`).
//!
//! Enforces authorization strictly before BM25 scoring:
//! 1. Candidate lookup joins `document_chunks_fts` with `document_chunks` and `documents`
//!    filtering by `(room_id, scope, owner_principal_id, history_visible_from_seq)` in SQL.
//! 2. Final `bm25()` scores are computed inside a connection-local temporary FTS5 table
//!    populated exclusively with already-authorized chunks so unauthorized rows have zero
//!    mathematical influence on IDF, `avgdl`, or rank order.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection, SqlitePool};

use crate::documents::{DocumentKind, DocumentScope, USER_SUPPLIED_LICENSE, validate_document_id};

/// Maximum number of search hits returned by a single document query.
pub const MAX_DOCUMENT_SEARCH_LIMIT: usize = 50;
/// Maximum number of distinct FTS5 terms extracted from a raw query string.
const MAX_FTS_QUERY_TERMS: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentChunkInput {
    pub chunk_id: String,
    pub chunk_seq: u32,
    pub page_or_row: u32,
    pub char_start: u64,
    pub char_end: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentChunkRecord {
    pub chunk_rowid: i64,
    pub chunk_id: String,
    pub document_id: String,
    pub room_id: String,
    pub scope: DocumentScope,
    pub owner_principal_id: String,
    pub chunk_seq: u32,
    pub page_or_row: u32,
    pub char_start: u64,
    pub char_end: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentSearchHit {
    pub chunk_id: String,
    pub document_id: String,
    pub filename: String,
    pub mime_type: String,
    pub kind: DocumentKind,
    pub scope: DocumentScope,
    pub owner_principal_id: String,
    pub chunk_seq: u32,
    pub page_or_row: u32,
    pub char_start: u64,
    pub char_end: u64,
    pub text: String,
    pub license_class: String,
    pub room_seq: u64,
    /// Raw SQLite FTS5 BM25 score (more negative = stronger match).
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct DocumentSearchQuery {
    pub room_id: String,
    pub caller_principal_id: String,
    /// When `false`, restricts results strictly to `scope = 'room_shared'` even when
    /// the caller owns private documents (e.g., shared-room bot turns without disclosure).
    pub allow_owner_private: bool,
    /// Join-forward history boundary (`documents.room_seq >= history_visible_from_seq`).
    /// Owner-private documents owned by the caller are always visible when `allow_owner_private`
    /// is `true`.
    pub history_visible_from_seq: u64,
    /// Optional single-document filter.
    pub document_id: Option<String>,
    /// Optional 1-based page/row filter applied before BM25 ranking and `limit`.
    pub page_or_row: Option<u32>,
    pub query: String,
    pub limit: usize,
}

#[derive(Debug)]
pub enum DocumentSearchError {
    InvalidChunkId,
    InvalidDocumentId,
    InvalidChunkText,
    InvalidChunkRange,
    DocumentMetadataMismatch,
    NumericOverflow(&'static str),
    Database(sqlx::Error),
}

impl fmt::Display for DocumentSearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidChunkId => write!(f, "invalid document chunk identifier"),
            Self::InvalidDocumentId => write!(f, "invalid document identifier"),
            Self::InvalidChunkText => write!(f, "document chunk text must not be empty"),
            Self::InvalidChunkRange => write!(f, "invalid document chunk provenance range"),
            Self::DocumentMetadataMismatch => write!(
                f,
                "document chunk metadata does not match parent document record"
            ),
            Self::NumericOverflow(field) => write!(f, "numeric overflow for {field}"),
            Self::Database(err) => write!(f, "document search database error: {err}"),
        }
    }
}

impl std::error::Error for DocumentSearchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(err) => Some(err),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for DocumentSearchError {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err)
    }
}

pub fn validate_chunk_id(id: &str) -> Result<(), DocumentSearchError> {
    if id.len() < 5 || id.len() > 160 || !id.starts_with("chk_") {
        return Err(DocumentSearchError::InvalidChunkId);
    }
    let first_suffix = id.as_bytes()[4];
    if !first_suffix.is_ascii_lowercase() && !first_suffix.is_ascii_digit() {
        return Err(DocumentSearchError::InvalidChunkId);
    }
    if !id.bytes().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.' || b == b'-'
    }) {
        return Err(DocumentSearchError::InvalidChunkId);
    }
    Ok(())
}

/// Convert arbitrary user text into a safe SQLite FTS5 `MATCH` expression.
///
/// Extracts bounded unique Unicode alphanumeric tokens, wraps each in double
/// quotes, and joins them with `OR` so natural-language queries match relevant
/// passages while neutralizing FTS5 operators (`NEAR`, `NOT`, `*`, `:`, quotes).
pub fn build_safe_fts5_query(raw: &str) -> Option<String> {
    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    for token in raw.split(|c: char| !c.is_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        let lower = token.to_lowercase();
        if seen.insert(lower.clone()) {
            terms.push(format!("\"{lower}\""));
            if terms.len() >= MAX_FTS_QUERY_TERMS {
                break;
            }
        }
    }
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" OR "))
    }
}

/// Insert extracted chunks for one document inside an active SQLite transaction.
/// Triggers keep `document_chunks_fts` synchronized automatically.
pub async fn insert_document_chunks_tx(
    conn: &mut SqliteConnection,
    document_id: &str,
    room_id: &str,
    scope: DocumentScope,
    owner_principal_id: &str,
    chunks: &[DocumentChunkInput],
) -> Result<usize, DocumentSearchError> {
    validate_document_id(document_id).map_err(|_| DocumentSearchError::InvalidDocumentId)?;
    let parent: Option<(String, String, String)> = sqlx::query_as(
        "SELECT room_id, scope, owner_principal_id FROM documents WHERE document_id = ?1",
    )
    .bind(document_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((parent_room_id, parent_scope, parent_owner)) = parent else {
        return Err(DocumentSearchError::DocumentMetadataMismatch);
    };
    if parent_room_id != room_id
        || parent_scope != scope.as_str()
        || parent_owner != owner_principal_id
    {
        return Err(DocumentSearchError::DocumentMetadataMismatch);
    }
    for chunk in chunks {
        validate_chunk_id(&chunk.chunk_id)?;
        if chunk.text.is_empty() {
            return Err(DocumentSearchError::InvalidChunkText);
        }
        if chunk.page_or_row < 1 || chunk.char_end < chunk.char_start {
            return Err(DocumentSearchError::InvalidChunkRange);
        }
        let char_start = i64::try_from(chunk.char_start)
            .map_err(|_| DocumentSearchError::NumericOverflow("char_start"))?;
        let char_end = i64::try_from(chunk.char_end)
            .map_err(|_| DocumentSearchError::NumericOverflow("char_end"))?;
        sqlx::query(
            "INSERT INTO document_chunks (
                 chunk_id, document_id, room_id, scope, owner_principal_id,
                 chunk_seq, page_or_row, char_start, char_end, text
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .bind(&chunk.chunk_id)
        .bind(document_id)
        .bind(room_id)
        .bind(scope.as_str())
        .bind(owner_principal_id)
        .bind(i64::from(chunk.chunk_seq))
        .bind(i64::from(chunk.page_or_row))
        .bind(char_start)
        .bind(char_end)
        .bind(&chunk.text)
        .execute(&mut *conn)
        .await?;
    }
    Ok(chunks.len())
}

/// Convenience wrapper that inserts all chunks for a document atomically.
pub async fn insert_document_chunks(
    pool: &SqlitePool,
    document_id: &str,
    room_id: &str,
    scope: DocumentScope,
    owner_principal_id: &str,
    chunks: &[DocumentChunkInput],
) -> Result<usize, DocumentSearchError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let count = insert_document_chunks_tx(
        &mut tx,
        document_id,
        room_id,
        scope,
        owner_principal_id,
        chunks,
    )
    .await?;
    tx.commit().await?;
    Ok(count)
}

/// Explicitly delete all chunks for one document so `document_chunks_fts_delete`
/// always fires even when `PRAGMA recursive_triggers = OFF`.
pub(crate) async fn delete_document_chunks_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
    document_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query("DELETE FROM document_chunks WHERE room_id = ?1 AND document_id = ?2")
        .bind(room_id)
        .bind(document_id)
        .execute(&mut *conn)
        .await?;
    Ok(res.rows_affected())
}

/// Explicitly delete all chunks for every document in `room_id` so
/// `document_chunks_fts_delete` always fires even when `PRAGMA recursive_triggers = OFF`.
pub(crate) async fn delete_room_document_chunks_tx(
    conn: &mut SqliteConnection,
    room_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query("DELETE FROM document_chunks WHERE room_id = ?1")
        .bind(room_id)
        .execute(&mut *conn)
        .await?;
    Ok(res.rows_affected())
}

/// List ordered chunks for one document subject to strict SQL scope and
/// join-forward history checks.
pub async fn list_document_chunks(
    pool: &SqlitePool,
    room_id: &str,
    document_id: &str,
    caller_principal_id: &str,
    allow_owner_private: bool,
    history_visible_from_seq: u64,
) -> Result<Vec<DocumentChunkRecord>, DocumentSearchError> {
    validate_document_id(document_id).map_err(|_| DocumentSearchError::InvalidDocumentId)?;
    let history_seq = i64::try_from(history_visible_from_seq)
        .map_err(|_| DocumentSearchError::NumericOverflow("history_visible_from_seq"))?;
    let rows = sqlx::query(
        "SELECT c.chunk_rowid, c.chunk_id, c.document_id, d.room_id, d.scope,
                d.owner_principal_id, c.chunk_seq, c.page_or_row, c.char_start,
                c.char_end, c.text
         FROM document_chunks AS c
         JOIN documents AS d ON d.document_id = c.document_id AND d.room_id = c.room_id
         WHERE c.room_id = ?1
           AND c.document_id = ?2
           AND (
               (d.scope = 'room_shared' AND d.room_seq >= ?5)
               OR (?4 = 1 AND d.scope = 'owner_private' AND d.owner_principal_id = ?3)
           )
         ORDER BY c.chunk_seq ASC",
    )
    .bind(room_id)
    .bind(document_id)
    .bind(caller_principal_id)
    .bind(i64::from(allow_owner_private))
    .bind(history_seq)
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let scope_raw: String = row.try_get("scope")?;
        let scope = DocumentScope::parse(&scope_raw).unwrap_or(DocumentScope::OwnerPrivate);
        out.push(DocumentChunkRecord {
            chunk_rowid: row.try_get("chunk_rowid")?,
            chunk_id: row.try_get("chunk_id")?,
            document_id: row.try_get("document_id")?,
            room_id: row.try_get("room_id")?,
            scope,
            owner_principal_id: row.try_get("owner_principal_id")?,
            chunk_seq: u32::try_from(row.try_get::<i64, _>("chunk_seq")?).unwrap_or(0),
            page_or_row: u32::try_from(row.try_get::<i64, _>("page_or_row")?).unwrap_or(1),
            char_start: u64::try_from(row.try_get::<i64, _>("char_start")?).unwrap_or(0),
            char_end: u64::try_from(row.try_get::<i64, _>("char_end")?).unwrap_or(0),
            text: row.try_get("text")?,
        });
    }
    Ok(out)
}

struct CandidateRow {
    chunk_rowid: i64,
    hit: DocumentSearchHit,
}

/// Search document chunks with authorization enforced in SQL before BM25 scoring.
///
/// Unauthorized rows (`owner_private` owned by someone else, `owner_private` when
/// `allow_owner_private` is `false`, other rooms, or `room_shared` documents attached
/// prior to `history_visible_from_seq`) are excluded before scoring inside a
/// connection-local temporary FTS5 table.
pub async fn search_document_chunks(
    pool: &SqlitePool,
    query: &DocumentSearchQuery,
) -> Result<Vec<DocumentSearchHit>, DocumentSearchError> {
    let Some(fts_expr) = build_safe_fts5_query(&query.query) else {
        return Ok(Vec::new());
    };
    if let Some(doc_id) = query.document_id.as_deref() {
        validate_document_id(doc_id).map_err(|_| DocumentSearchError::InvalidDocumentId)?;
    }
    let limit = query.limit.clamp(1, MAX_DOCUMENT_SEARCH_LIMIT);
    let history_seq = i64::try_from(query.history_visible_from_seq)
        .map_err(|_| DocumentSearchError::NumericOverflow("history_visible_from_seq"))?;

    let mut conn = pool.acquire().await?;

    // Phase 1: authorized token-membership candidate lookup only (no BM25 on shared index).
    let rows = sqlx::query(
        "SELECT c.chunk_rowid, c.chunk_id, c.document_id, d.filename, d.mime_type, d.kind,
                d.scope, d.owner_principal_id, c.chunk_seq, c.page_or_row, c.char_start,
                c.char_end, c.text, d.license_class, d.room_seq
         FROM document_chunks AS c
         JOIN documents AS d ON d.document_id = c.document_id AND d.room_id = c.room_id
         JOIN document_chunks_fts AS f ON f.rowid = c.chunk_rowid
         WHERE document_chunks_fts MATCH ?1
           AND d.room_id = ?2
           AND (?6 IS NULL OR c.document_id = ?6)
           AND (?7 IS NULL OR c.page_or_row = ?7)
           AND (
               (d.scope = 'room_shared' AND d.room_seq >= ?5)
               OR (?4 = 1 AND d.scope = 'owner_private' AND d.owner_principal_id = ?3)
           )
         ORDER BY c.chunk_rowid ASC",
    )
    .bind(&fts_expr)
    .bind(&query.room_id)
    .bind(&query.caller_principal_id)
    .bind(i64::from(query.allow_owner_private))
    .bind(history_seq)
    .bind(query.document_id.as_deref())
    .bind(query.page_or_row.map(i64::from))
    .fetch_all(&mut *conn)
    .await?;

    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let mut candidates = Vec::with_capacity(rows.len());
    for row in rows {
        let kind_raw: String = row.try_get("kind")?;
        let scope_raw: String = row.try_get("scope")?;
        let license: String = row.try_get("license_class")?;
        let kind = DocumentKind::parse(&kind_raw).unwrap_or(DocumentKind::PlainText);
        let scope = DocumentScope::parse(&scope_raw).unwrap_or(DocumentScope::OwnerPrivate);
        let chunk_rowid: i64 = row.try_get("chunk_rowid")?;
        candidates.push(CandidateRow {
            chunk_rowid,
            hit: DocumentSearchHit {
                chunk_id: row.try_get("chunk_id")?,
                document_id: row.try_get("document_id")?,
                filename: row.try_get("filename")?,
                mime_type: row.try_get("mime_type")?,
                kind,
                scope,
                owner_principal_id: row.try_get("owner_principal_id")?,
                chunk_seq: u32::try_from(row.try_get::<i64, _>("chunk_seq")?).unwrap_or(0),
                page_or_row: u32::try_from(row.try_get::<i64, _>("page_or_row")?).unwrap_or(1),
                char_start: u64::try_from(row.try_get::<i64, _>("char_start")?).unwrap_or(0),
                char_end: u64::try_from(row.try_get::<i64, _>("char_end")?).unwrap_or(0),
                text: row.try_get("text")?,
                license_class: if license.is_empty() {
                    USER_SUPPLIED_LICENSE.to_owned()
                } else {
                    license
                },
                room_seq: u64::try_from(row.try_get::<i64, _>("room_seq")?).unwrap_or(1),
                score: 0.0,
            },
        });
    }

    // Phase 2: isolated BM25 ranking strictly over authorized candidate rows.
    sqlx::query("DROP TABLE IF EXISTS temp.tq_auth_document_chunks_fts")
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "CREATE VIRTUAL TABLE temp.tq_auth_document_chunks_fts USING fts5(
             text,
             tokenize='unicode61'
         )",
    )
    .execute(&mut *conn)
    .await?;

    let rank_result: Result<Vec<(i64, f64)>, sqlx::Error> = async {
        for cand in &candidates {
            sqlx::query(
                "INSERT INTO temp.tq_auth_document_chunks_fts (rowid, text) VALUES (?1, ?2)",
            )
            .bind(cand.chunk_rowid)
            .bind(&cand.hit.text)
            .execute(&mut *conn)
            .await?;
        }
        sqlx::query_as(
            "SELECT rowid, bm25(tq_auth_document_chunks_fts) AS score
             FROM temp.tq_auth_document_chunks_fts
             WHERE tq_auth_document_chunks_fts MATCH ?1
             ORDER BY score ASC, rowid ASC
             LIMIT ?2",
        )
        .bind(&fts_expr)
        .bind(i64::try_from(limit).expect("clamped limit fits i64"))
        .fetch_all(&mut *conn)
        .await
    }
    .await;

    let _ = sqlx::query("DROP TABLE IF EXISTS temp.tq_auth_document_chunks_fts")
        .execute(&mut *conn)
        .await;

    let ranked = rank_result?;
    let mut out = Vec::with_capacity(ranked.len());
    for (rowid, score) in ranked {
        if let Some(pos) = candidates.iter().position(|c| c.chunk_rowid == rowid) {
            let mut hit = candidates.swap_remove(pos).hit;
            hit.score = score;
            out.push(hit);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::{
        DEFAULT_VAULT_CAP_BYTES, DocumentExtractionStatus, DocumentVault, StoreDocumentRequest,
    };
    use crate::startup::open_local;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "terminalq-doc-search-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    async fn setup_store(tag: &str) -> (PathBuf, SqlitePool, DocumentVault) {
        let dir = temp_dir(tag);
        let db_path = dir.join("store.sqlite3");
        let pool = open_local(&db_path, true).await.expect("open local store");
        let vault_root = dir.join("documents");
        let vault = DocumentVault::with_cap(pool.clone(), vault_root, DEFAULT_VAULT_CAP_BYTES);

        for (id, kind, name) in [
            ("prn_owner", "human", "Owner"),
            ("prn_member", "human", "Member"),
            ("prn_other", "human", "Other"),
        ] {
            sqlx::query(
                "INSERT INTO principals (id, kind, display_name, created_at)
                 VALUES (?1, ?2, ?3, '2026-01-10T09:00:00Z')",
            )
            .bind(id)
            .bind(kind)
            .bind(name)
            .execute(&pool)
            .await
            .expect("insert principal");
        }
        for (room_id, owner, title) in [
            ("room_shared", "prn_owner", "Shared Desk"),
            ("room_other", "prn_other", "Other Desk"),
        ] {
            sqlx::query(
                "INSERT INTO rooms (id, owner_principal_id, title, created_at)
                 VALUES (?1, ?2, ?3, '2026-01-10T09:00:00Z')",
            )
            .bind(room_id)
            .bind(owner)
            .bind(title)
            .execute(&pool)
            .await
            .expect("insert room");
        }
        (dir, pool, vault)
    }

    async fn store_and_index(
        vault: &DocumentVault,
        pool: &SqlitePool,
        req: StoreDocumentRequest,
        chunks: Vec<DocumentChunkInput>,
    ) {
        let document_id = req.document_id.clone();
        let room_id = req.room_id.clone();
        let scope = req.scope;
        let owner = req.owner_principal_id.clone();
        let _ = vault.store_document(req).await.expect("store doc");
        insert_document_chunks(pool, &document_id, &room_id, scope, &owner, &chunks)
            .await
            .expect("index chunks");
    }

    fn mk_req(
        document_id: &str,
        room_id: &str,
        owner: &str,
        scope: DocumentScope,
        room_seq: u64,
        bytes: &[u8],
        chunk_count: u64,
    ) -> StoreDocumentRequest {
        StoreDocumentRequest {
            document_id: document_id.to_owned(),
            room_id: room_id.to_owned(),
            owner_principal_id: owner.to_owned(),
            filename: format!("{document_id}.md"),
            mime_type: "text/markdown".to_owned(),
            scope,
            bytes: bytes.to_vec(),
            room_seq,
            created_at: "2026-01-10T09:05:00Z".to_owned(),
            extraction_status: DocumentExtractionStatus::Extracted,
            unit_count: chunk_count,
            chunk_count,
            warnings: Vec::new(),
        }
    }

    #[tokio::test]
    async fn enforces_scope_room_and_history_isolation_in_sql() {
        let (dir, pool, vault) = setup_store("isolation").await;

        store_and_index(
            &vault,
            &pool,
            mk_req(
                "doc_private_alpha",
                "room_shared",
                "prn_owner",
                DocumentScope::OwnerPrivate,
                2,
                b"private gross margin guidance 42%",
                1,
            ),
            vec![DocumentChunkInput {
                chunk_id: "chk_priv_1".to_owned(),
                chunk_seq: 0,
                page_or_row: 14,
                char_start: 0,
                char_end: 33,
                text: "private gross margin guidance 42%".to_owned(),
            }],
        )
        .await;

        store_and_index(
            &vault,
            &pool,
            mk_req(
                "doc_shared_old",
                "room_shared",
                "prn_owner",
                DocumentScope::RoomShared,
                3,
                b"early room shared gross margin guidance 38%",
                1,
            ),
            vec![DocumentChunkInput {
                chunk_id: "chk_shared_old_1".to_owned(),
                chunk_seq: 0,
                page_or_row: 4,
                char_start: 0,
                char_end: 43,
                text: "early room shared gross margin guidance 38%".to_owned(),
            }],
        )
        .await;

        store_and_index(
            &vault,
            &pool,
            mk_req(
                "doc_shared_new",
                "room_shared",
                "prn_owner",
                DocumentScope::RoomShared,
                10,
                b"recent room shared gross margin guidance 45%",
                1,
            ),
            vec![DocumentChunkInput {
                chunk_id: "chk_shared_new_1".to_owned(),
                chunk_seq: 0,
                page_or_row: 7,
                char_start: 0,
                char_end: 44,
                text: "recent room shared gross margin guidance 45%".to_owned(),
            }],
        )
        .await;

        store_and_index(
            &vault,
            &pool,
            mk_req(
                "doc_other_room",
                "room_other",
                "prn_other",
                DocumentScope::RoomShared,
                10,
                b"other room gross margin guidance 99%",
                1,
            ),
            vec![DocumentChunkInput {
                chunk_id: "chk_other_1".to_owned(),
                chunk_seq: 0,
                page_or_row: 1,
                char_start: 0,
                char_end: 36,
                text: "other room gross margin guidance 99%".to_owned(),
            }],
        )
        .await;

        // Member joining at seq 10 sees ONLY doc_shared_new (no owner_private, no seq 3, no room_other).
        let member_hits = search_document_chunks(
            &pool,
            &DocumentSearchQuery {
                room_id: "room_shared".to_owned(),
                caller_principal_id: "prn_member".to_owned(),
                allow_owner_private: false,
                history_visible_from_seq: 10,
                document_id: None,
                page_or_row: None,
                query: "gross margin guidance".to_owned(),
                limit: 10,
            },
        )
        .await
        .expect("member search");
        assert_eq!(member_hits.len(), 1);
        assert_eq!(member_hits[0].document_id, "doc_shared_new");
        assert_eq!(member_hits[0].page_or_row, 7);
        assert_eq!(member_hits[0].license_class, "user_supplied");

        // Owner inside shared room with allow_owner_private=false sees ONLY room_shared docs.
        let shared_bot_hits = search_document_chunks(
            &pool,
            &DocumentSearchQuery {
                room_id: "room_shared".to_owned(),
                caller_principal_id: "prn_owner".to_owned(),
                allow_owner_private: false,
                history_visible_from_seq: 1,
                document_id: None,
                page_or_row: None,
                query: "gross margin guidance".to_owned(),
                limit: 10,
            },
        )
        .await
        .expect("shared bot search");
        let ids: Vec<&str> = shared_bot_hits
            .iter()
            .map(|h| h.document_id.as_str())
            .collect();
        assert_eq!(ids.len(), 2);
        assert!(!ids.contains(&"doc_private_alpha"));
        assert!(!ids.contains(&"doc_other_room"));

        // Owner with allow_owner_private=true sees their private doc + room_shared, never room_other.
        let owner_hits = search_document_chunks(
            &pool,
            &DocumentSearchQuery {
                room_id: "room_shared".to_owned(),
                caller_principal_id: "prn_owner".to_owned(),
                allow_owner_private: true,
                history_visible_from_seq: 1,
                document_id: None,
                page_or_row: None,
                query: "gross margin guidance".to_owned(),
                limit: 10,
            },
        )
        .await
        .expect("owner search");
        assert_eq!(owner_hits.len(), 3);
        assert!(!owner_hits.iter().any(|h| h.document_id == "doc_other_room"));

        // Arbitrary punctuation / FTS5 syntax characters never error.
        let weird_hits = search_document_chunks(
            &pool,
            &DocumentSearchQuery {
                room_id: "room_shared".to_owned(),
                caller_principal_id: "prn_owner".to_owned(),
                allow_owner_private: true,
                history_visible_from_seq: 1,
                document_id: None,
                page_or_row: None,
                query: "\"gross\" AND NEAR/5 (margin*) :guidance NOT OR".to_owned(),
                limit: 10,
            },
        )
        .await
        .expect("safe syntax query");
        assert_eq!(weird_hits.len(), 3);

        // List chunks also obeys scope and history boundaries.
        let denied_list = list_document_chunks(
            &pool,
            "room_shared",
            "doc_private_alpha",
            "prn_member",
            false,
            1,
        )
        .await
        .expect("member list private");
        assert!(denied_list.is_empty());

        let denied_history = list_document_chunks(
            &pool,
            "room_shared",
            "doc_shared_old",
            "prn_member",
            false,
            10,
        )
        .await
        .expect("member list pre-history");
        assert!(denied_history.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn delete_removes_fts5_rows_and_preserves_shared_dedup_blob() {
        let (dir, pool, vault) = setup_store("delete-fts").await;
        let payload = b"unique cobalt catalyst revenue figure";

        store_and_index(
            &vault,
            &pool,
            mk_req(
                "doc_copy_priv",
                "room_shared",
                "prn_owner",
                DocumentScope::OwnerPrivate,
                1,
                payload,
                1,
            ),
            vec![DocumentChunkInput {
                chunk_id: "chk_copy_priv_1".to_owned(),
                chunk_seq: 0,
                page_or_row: 1,
                char_start: 0,
                char_end: payload.len() as u64,
                text: "unique cobalt catalyst revenue figure".to_owned(),
            }],
        )
        .await;
        store_and_index(
            &vault,
            &pool,
            mk_req(
                "doc_copy_shared",
                "room_shared",
                "prn_owner",
                DocumentScope::RoomShared,
                2,
                payload,
                1,
            ),
            vec![DocumentChunkInput {
                chunk_id: "chk_copy_shared_1".to_owned(),
                chunk_seq: 0,
                page_or_row: 1,
                char_start: 0,
                char_end: payload.len() as u64,
                text: "unique cobalt catalyst revenue figure".to_owned(),
            }],
        )
        .await;

        let sha = crate::documents::sha256_hex(payload);
        assert_eq!(vault.blob_ref_count(&sha).await.expect("refcount"), Some(2));

        // Delete private copy -> blob stays at refcount 1, shared copy stays searchable,
        // private FTS row is gone.
        let deleted = vault
            .delete_document("room_shared", "doc_copy_priv")
            .await
            .expect("delete private");
        assert!(deleted);
        assert_eq!(vault.blob_ref_count(&sha).await.expect("refcount"), Some(1));

        let remaining_fts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM document_chunks_fts WHERE document_chunks_fts MATCH '\"cobalt\"'",
        )
        .fetch_one(&pool)
        .await
        .expect("count fts");
        assert_eq!(remaining_fts, 1);

        // Delete final copy -> FTS5 count drops to 0 and blob row + file disappear.
        let deleted_last = vault
            .delete_document("room_shared", "doc_copy_shared")
            .await
            .expect("delete shared");
        assert!(deleted_last);
        assert_eq!(vault.blob_ref_count(&sha).await.expect("refcount"), None);

        let remaining_fts_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM document_chunks_fts WHERE document_chunks_fts MATCH '\"cobalt\"'",
        )
        .fetch_one(&pool)
        .await
        .expect("count fts after");
        assert_eq!(remaining_fts_after, 0);

        let rel = crate::documents::blob_relative_path(&sha).expect("rel");
        assert!(!dir.join("documents").join(rel).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bm25_ranking_is_isolated_from_unauthorized_corpus() {
        let (dir, pool, vault) = setup_store("bm25-isolation").await;
        // Two authorized room_shared docs in room_shared.
        store_and_index(
            &vault,
            &pool,
            mk_req(
                "doc_auth_a",
                "room_shared",
                "prn_owner",
                DocumentScope::RoomShared,
                1,
                b"alpha beta alpha",
                1,
            ),
            vec![DocumentChunkInput {
                chunk_id: "chk_a_1".to_owned(),
                chunk_seq: 0,
                page_or_row: 1,
                char_start: 0,
                char_end: 16,
                text: "alpha beta alpha".to_owned(),
            }],
        )
        .await;
        store_and_index(
            &vault,
            &pool,
            mk_req(
                "doc_auth_b",
                "room_shared",
                "prn_owner",
                DocumentScope::RoomShared,
                2,
                b"alpha gamma delta",
                1,
            ),
            vec![DocumentChunkInput {
                chunk_id: "chk_b_1".to_owned(),
                chunk_seq: 0,
                page_or_row: 1,
                char_start: 0,
                char_end: 17,
                text: "alpha gamma delta".to_owned(),
            }],
        )
        .await;

        let baseline = search_document_chunks(
            &pool,
            &DocumentSearchQuery {
                room_id: "room_shared".to_owned(),
                caller_principal_id: "prn_member".to_owned(),
                allow_owner_private: false,
                history_visible_from_seq: 1,
                document_id: None,
                page_or_row: None,
                query: "alpha beta".to_owned(),
                limit: 10,
            },
        )
        .await
        .expect("baseline");

        // Now add many unauthorized docs in another room containing "alpha".
        for i in 0..8 {
            let doc_id = format!("doc_noise_{i}");
            let body = format!("alpha beta alpha beta noise {i}");
            let bytes = body.as_bytes().to_vec();
            store_and_index(
                &vault,
                &pool,
                mk_req(
                    &doc_id,
                    "room_other",
                    "prn_other",
                    DocumentScope::RoomShared,
                    1,
                    &bytes,
                    1,
                ),
                vec![DocumentChunkInput {
                    chunk_id: format!("chk_noise_{i}"),
                    chunk_seq: 0,
                    page_or_row: 1,
                    char_start: 0,
                    char_end: body.len() as u64,
                    text: body,
                }],
            )
            .await;
        }

        let after = search_document_chunks(
            &pool,
            &DocumentSearchQuery {
                room_id: "room_shared".to_owned(),
                caller_principal_id: "prn_member".to_owned(),
                allow_owner_private: false,
                history_visible_from_seq: 1,
                document_id: None,
                page_or_row: None,
                query: "alpha beta".to_owned(),
                limit: 10,
            },
        )
        .await
        .expect("after");

        assert_eq!(baseline.len(), after.len());
        for (b, a) in baseline.iter().zip(after.iter()) {
            assert_eq!(b.document_id, a.document_id);
            assert!(
                (b.score - a.score).abs() < 1e-12,
                "BM25 score drifted across unauthorized corpus: {} vs {}",
                b.score,
                a.score
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn authorizes_against_parent_document_and_rejects_metadata_mismatch() {
        let (dir, pool, vault) = setup_store("parent-auth").await;
        let payload = b"confidential owner margin plan";
        let _ = vault
            .store_document(mk_req(
                "doc_parent_priv",
                "room_shared",
                "prn_owner",
                DocumentScope::OwnerPrivate,
                1,
                payload,
                1,
            ))
            .await
            .expect("store private doc");

        let chunk = vec![DocumentChunkInput {
            chunk_id: "chk_parent_1".to_owned(),
            chunk_seq: 0,
            page_or_row: 1,
            char_start: 0,
            char_end: payload.len() as u64,
            text: "confidential owner margin plan".to_owned(),
        }];

        // Mismatched scope/owner/room must fail closed on insert.
        for (room, scope, owner) in [
            ("room_shared", DocumentScope::RoomShared, "prn_owner"),
            ("room_shared", DocumentScope::OwnerPrivate, "prn_other"),
            ("room_other", DocumentScope::OwnerPrivate, "prn_owner"),
        ] {
            let err = insert_document_chunks(&pool, "doc_parent_priv", room, scope, owner, &chunk)
                .await
                .expect_err("mismatch must fail closed");
            assert!(matches!(err, DocumentSearchError::DocumentMetadataMismatch));
        }

        // Valid insert succeeds.
        insert_document_chunks(
            &pool,
            "doc_parent_priv",
            "room_shared",
            DocumentScope::OwnerPrivate,
            "prn_owner",
            &chunk,
        )
        .await
        .expect("matching insert succeeds");

        // Even if the denormalized chunk row is corrupted to room_shared, search & list
        // still authorize strictly against the parent documents row (owner_private).
        sqlx::query(
            "UPDATE document_chunks SET scope = 'room_shared' WHERE chunk_id = 'chk_parent_1'",
        )
        .execute(&pool)
        .await
        .expect("corrupt chunk scope");

        let hits = search_document_chunks(
            &pool,
            &DocumentSearchQuery {
                room_id: "room_shared".to_owned(),
                caller_principal_id: "prn_member".to_owned(),
                allow_owner_private: false,
                history_visible_from_seq: 1,
                document_id: None,
                page_or_row: None,
                query: "confidential".to_owned(),
                limit: 10,
            },
        )
        .await
        .expect("search");
        assert!(hits.is_empty(), "corrupted chunk scope must not leak");

        let listed = list_document_chunks(
            &pool,
            "room_shared",
            "doc_parent_priv",
            "prn_member",
            false,
            1,
        )
        .await
        .expect("list");
        assert!(listed.is_empty(), "corrupted chunk scope must not list");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn filters_page_or_row_before_limit_in_fts5_search() {
        let (dir, pool, vault) = setup_store("page-filter").await;
        let payload = b"multi-page margin report";
        let mut chunks = Vec::new();
        for p in 1..=55u32 {
            chunks.push(DocumentChunkInput {
                chunk_id: format!("chk_pg_{p}"),
                chunk_seq: p - 1,
                page_or_row: p,
                char_start: 0,
                char_end: 20,
                text: format!("guidance margin page {p}"),
            });
        }
        store_and_index(
            &vault,
            &pool,
            mk_req(
                "doc_multipage",
                "room_shared",
                "prn_owner",
                DocumentScope::RoomShared,
                1,
                payload,
                1,
            ),
            chunks,
        )
        .await;

        let hits = search_document_chunks(
            &pool,
            &DocumentSearchQuery {
                room_id: "room_shared".to_owned(),
                caller_principal_id: "prn_member".to_owned(),
                allow_owner_private: false,
                history_visible_from_seq: 1,
                document_id: Some("doc_multipage".to_owned()),
                page_or_row: Some(55),
                query: "margin".to_owned(),
                limit: 5,
            },
        )
        .await
        .expect("search page 55");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].page_or_row, 55);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
