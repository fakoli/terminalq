//! Integration TDD for PRD-14 `T1403`: atomic document + FTS5 purge cascade
//! and separation of ACL revocation from shared-document deletion.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use terminalq_domain::policy::PolicyMode;
use terminalq_domain::room::RoomId;
use terminalq_store::deletion_journal::{
    DeletionCoordinator, DeletionSurfaceKind, PrivacyJournal, PurgeWorker,
};
use terminalq_store::document_search::{
    DocumentChunkInput, DocumentSearchQuery, insert_document_chunks, search_document_chunks,
};
use terminalq_store::documents::{
    DEFAULT_VAULT_CAP_BYTES, DocumentExtractionStatus, DocumentScope, DocumentVault,
    StoreDocumentRequest, blob_relative_path, sha256_hex,
};
use terminalq_store::room_lifecycle::RoomLifecycleStore;
use terminalq_store::startup::open_local;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "terminalq-privacy-purge-{tag}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[tokio::test]
async fn privacy_purge_room_removes_fts5_metadata_and_unreferenced_blobs_atomically() {
    let dir = temp_dir("room-purge");
    let db_path = dir.join("store.sqlite3");
    let pool = open_local(&db_path, true).await.expect("open pool");
    let vault_root = dir.join("documents");
    let vault = DocumentVault::with_cap(pool.clone(), vault_root.clone(), DEFAULT_VAULT_CAP_BYTES);

    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('prn_owner', 'human', 'Owner', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("owner");

    // Temporary room to be expired and purged.
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_temp_purge', 'prn_owner', 'Temp Desk', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("temp room");
    sqlx::query(
        "UPDATE room_settings
         SET room_kind = 'temporary',
             backup_excluded = 1,
             durable_memory_enabled = 0,
             expires_at = '2026-01-10T10:00:00Z'
         WHERE room_id = 'room_temp_purge'",
    )
    .execute(&pool)
    .await
    .expect("mark temp");

    // Persistent room keeping a deduped copy of the shared blob.
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_keep', 'prn_owner', 'Keep Desk', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("keep room");

    let shared_bytes = b"shared quarterly backlog projection 2027";
    let unique_bytes = b"ephemeral temp room only memorandum";

    for (doc_id, room_id, bytes, chunk_id, text) in [
        (
            "doc_temp_shared",
            "room_temp_purge",
            shared_bytes.as_slice(),
            "chk_temp_shared",
            "shared quarterly backlog projection 2027",
        ),
        (
            "doc_keep_shared",
            "room_keep",
            shared_bytes.as_slice(),
            "chk_keep_shared",
            "shared quarterly backlog projection 2027",
        ),
        (
            "doc_temp_unique",
            "room_temp_purge",
            unique_bytes.as_slice(),
            "chk_temp_unique",
            "ephemeral temp room only memorandum",
        ),
    ] {
        let _ = vault
            .store_document(StoreDocumentRequest {
                document_id: doc_id.to_owned(),
                room_id: room_id.to_owned(),
                owner_principal_id: "prn_owner".to_owned(),
                filename: format!("{doc_id}.md"),
                mime_type: "text/markdown".to_owned(),
                scope: DocumentScope::RoomShared,
                bytes: bytes.to_vec(),
                room_seq: 1,
                created_at: "2026-01-10T09:05:00Z".to_owned(),
                extraction_status: DocumentExtractionStatus::Extracted,
                unit_count: 1,
                chunk_count: 1,
                warnings: Vec::new(),
            })
            .await
            .expect("store doc");
        insert_document_chunks(
            &pool,
            doc_id,
            room_id,
            DocumentScope::RoomShared,
            "prn_owner",
            &[DocumentChunkInput {
                chunk_id: chunk_id.to_owned(),
                chunk_seq: 0,
                page_or_row: 1,
                char_start: 0,
                char_end: text.len() as u64,
                text: text.to_owned(),
            }],
        )
        .await
        .expect("index chunk");
    }

    let shared_sha = sha256_hex(shared_bytes);
    let unique_sha = sha256_hex(unique_bytes);
    assert_eq!(
        vault.blob_ref_count(&shared_sha).await.expect("rc"),
        Some(2)
    );
    assert_eq!(
        vault.blob_ref_count(&unique_sha).await.expect("rc"),
        Some(1)
    );

    let lifecycle = RoomLifecycleStore::new(pool.clone());
    let report = lifecycle
        .expire_temporary_room(
            &RoomId::parse("room_temp_purge").expect("room id"),
            "2026-01-10T11:00:00Z",
            Some("ttl_expired"),
        )
        .await
        .expect("expire temp room");
    vault
        .unlink_blobs(&report.unreferenced_blob_shas)
        .expect("unlink unreferenced blobs");

    // Temp room metadata, chunks, and FTS5 tokens are gone.
    let temp_docs: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM documents WHERE room_id = 'room_temp_purge'")
            .fetch_one(&pool)
            .await
            .expect("count temp docs");
    assert_eq!(temp_docs, 0);
    let temp_chunks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM document_chunks WHERE room_id = 'room_temp_purge'",
    )
    .fetch_one(&pool)
    .await
    .expect("count temp chunks");
    assert_eq!(temp_chunks, 0);
    let unique_fts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM document_chunks_fts WHERE document_chunks_fts MATCH '\"ephemeral\"'",
    )
    .fetch_one(&pool)
    .await
    .expect("count unique fts");
    assert_eq!(unique_fts, 0);

    // Unreferenced blob removed from DB and disk; shared blob preserved for room_keep.
    assert_eq!(vault.blob_ref_count(&unique_sha).await.expect("rc"), None);
    assert!(
        !vault_root
            .join(blob_relative_path(&unique_sha).expect("rel"))
            .exists()
    );
    assert_eq!(
        vault.blob_ref_count(&shared_sha).await.expect("rc"),
        Some(1)
    );
    assert!(
        vault_root
            .join(blob_relative_path(&shared_sha).expect("rel"))
            .exists()
    );

    let keep_hits = search_document_chunks(
        &pool,
        &DocumentSearchQuery {
            room_id: "room_keep".to_owned(),
            caller_principal_id: "prn_owner".to_owned(),
            allow_owner_private: true,
            history_visible_from_seq: 1,
            document_id: None,
            page_or_row: None,
            query: "backlog".to_owned(),
            limit: 10,
        },
    )
    .await
    .expect("search keep");
    assert_eq!(keep_hits.len(), 1);
    assert_eq!(keep_hits[0].document_id, "doc_keep_shared");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn privacy_purge_deletion_coordinator_tracks_document_surfaces_and_clears_fts5() {
    let dir = temp_dir("coordinator-grid");
    let db_path = dir.join("store.sqlite3");
    let journal_path = dir.join("privacy-journal.sqlite3");
    let pool = open_local(&db_path, true).await.expect("open pool");
    let journal = PrivacyJournal::open(&journal_path)
        .await
        .expect("open journal");
    let vault_root = dir.join("documents");
    let vault = DocumentVault::with_cap(pool.clone(), vault_root.clone(), DEFAULT_VAULT_CAP_BYTES);

    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES ('prn_owner', 'human', 'Owner', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("owner");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES ('room_temp_grid', 'prn_owner', 'Grid Temp', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("room");
    sqlx::query(
        "UPDATE room_settings
         SET room_kind = 'temporary',
             backup_excluded = 1,
             durable_memory_enabled = 0,
             expires_at = '2026-01-10T10:00:00Z'
         WHERE room_id = 'room_temp_grid'",
    )
    .execute(&pool)
    .await
    .expect("mark temp");

    let text_1 = "grid cascade tungsten guidance";
    let text_2 = "grid cascade vanadium guidance";
    for (doc_id, chunk_id, text) in [
        ("doc_grid_1", "chk_grid_1", text_1),
        ("doc_grid_2", "chk_grid_2", text_2),
    ] {
        let _ = vault
            .store_document(StoreDocumentRequest {
                document_id: doc_id.to_owned(),
                room_id: "room_temp_grid".to_owned(),
                owner_principal_id: "prn_owner".to_owned(),
                filename: format!("{doc_id}.md"),
                mime_type: "text/markdown".to_owned(),
                scope: DocumentScope::RoomShared,
                bytes: text.as_bytes().to_vec(),
                room_seq: 1,
                created_at: "2026-01-10T09:05:00Z".to_owned(),
                extraction_status: DocumentExtractionStatus::Extracted,
                unit_count: 1,
                chunk_count: 1,
                warnings: Vec::new(),
            })
            .await
            .expect("store doc");
        insert_document_chunks(
            &pool,
            doc_id,
            "room_temp_grid",
            DocumentScope::RoomShared,
            "prn_owner",
            &[DocumentChunkInput {
                chunk_id: chunk_id.to_owned(),
                chunk_seq: 0,
                page_or_row: 1,
                char_start: 0,
                char_end: text.len() as u64,
                text: text.to_owned(),
            }],
        )
        .await
        .expect("index chunk");
    }

    let mut shas = [sha256_hex(text_1.as_bytes()), sha256_hex(text_2.as_bytes())];
    shas.sort();
    let first_sha = shas[0].clone();
    let second_sha = shas[1].clone();
    let first_blob = vault_root.join(blob_relative_path(&first_sha).expect("rel1"));
    let second_blob = vault_root.join(blob_relative_path(&second_sha).expect("rel2"));
    assert!(first_blob.exists());
    assert!(second_blob.exists());

    let coordinator =
        DeletionCoordinator::new(pool.clone(), journal.clone(), PolicyMode::Synthetic);
    let room_id = RoomId::parse("room_temp_grid").expect("room id");
    let _ = coordinator
        .expire_temporary_room(&room_id, "2026-01-10T11:00:00Z")
        .await
        .expect("coordinator expire");

    // Without document_vault_root configured, SQLite rows are purged durably
    // while both zero-refcount SHAs stay in document_blob_gc_queue and the
    // job fails so nothing is falsely marked purged.
    let worker_no_root = PurgeWorker::new(pool.clone(), journal.clone(), PolicyMode::Synthetic);
    let no_root_report = worker_no_root
        .run_once("2026-01-10T11:00:02Z")
        .await
        .expect("run worker without root");
    assert!(no_root_report.failed_jobs >= 1);
    let docs_after_commit: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM documents WHERE room_id = 'room_temp_grid'")
            .fetch_one(&pool)
            .await
            .expect("docs purged durably");
    assert_eq!(docs_after_commit, 0);
    let queued_initial: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM document_blob_gc_queue")
        .fetch_one(&pool)
        .await
        .expect("count gc queue initial");
    assert_eq!(queued_initial, 2);
    assert!(first_blob.exists());
    assert!(second_blob.exists());

    // Simulate partial multi-blob unlink failure: replace the second blob file
    // with a directory so unlink_blob_nofollow succeeds on the first blob and
    // fails with UnsafePath on the second.
    std::fs::remove_file(&second_blob).expect("remove second file for fault injection");
    std::fs::create_dir(&second_blob).expect("replace second blob with dir");

    let worker_with_root = PurgeWorker::new(pool.clone(), journal.clone(), PolicyMode::Synthetic)
        .with_document_vault_root(vault_root.clone());
    let partial_report = worker_with_root
        .run_once("2026-01-10T11:00:03Z")
        .await
        .expect("run worker with partial failure");
    assert!(partial_report.failed_jobs >= 1);
    assert!(!first_blob.exists(), "first blob should be unlinked");
    let queued_partial: Vec<String> =
        sqlx::query_scalar("SELECT sha256 FROM document_blob_gc_queue")
            .fetch_all(&pool)
            .await
            .expect("list gc queue after partial");
    assert_eq!(queued_partial, vec![second_sha.clone()]);

    // Resolve the injected fault and retry: the remaining queued SHA drains
    // cleanly, the blob disappears, and the job reaches completed.
    std::fs::remove_dir(&second_blob).expect("remove fault dir");
    std::fs::write(&second_blob, b"pending-retry-blob").expect("restore file for unlink");

    let retry_report = PurgeWorker::new(pool.clone(), journal, PolicyMode::Synthetic)
        .with_document_vault_root(vault_root)
        .run_once("2026-01-10T11:00:05Z")
        .await
        .expect("run retry purge worker");
    assert_eq!(retry_report.failed_jobs, 0);
    assert_eq!(retry_report.completed_jobs, 1);

    assert!(!first_blob.exists(), "first blob leaked on disk");
    assert!(!second_blob.exists(), "second blob leaked on disk");
    let queued_final: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM document_blob_gc_queue")
        .fetch_one(&pool)
        .await
        .expect("count gc queue final");
    assert_eq!(queued_final, 0);
    assert_eq!(vault.blob_ref_count(&first_sha).await.expect("rc1"), None);
    assert_eq!(vault.blob_ref_count(&second_sha).await.expect("rc2"), None);

    let doc_dep: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM deletion_dependency_links
         WHERE source_kind = 'temporary_room' AND derivative_surface = ?1 AND derivative_ref = 'documents'",
    )
    .bind(DeletionSurfaceKind::PrimaryStore.as_str())
    .fetch_one(&pool)
    .await
    .expect("doc dep");
    let fts_dep: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM deletion_dependency_links
         WHERE source_kind = 'temporary_room' AND derivative_surface = ?1 AND derivative_ref = 'document_chunks_fts'",
    )
    .bind(DeletionSurfaceKind::Fts5Index.as_str())
    .fetch_one(&pool)
    .await
    .expect("fts dep");
    assert_eq!(doc_dep, 1);
    assert_eq!(fts_dep, 1);

    let remaining_fts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM document_chunks_fts WHERE document_chunks_fts MATCH '\"tungsten\"'",
    )
    .fetch_one(&pool)
    .await
    .expect("count tungsten");
    assert_eq!(remaining_fts, 0);

    let remaining_docs: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM documents WHERE room_id = 'room_temp_grid'")
            .fetch_one(&pool)
            .await
            .expect("count docs");
    assert_eq!(remaining_docs, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn privacy_purge_acl_revocation_preserves_shared_documents_and_fts5() {
    let dir = temp_dir("acl-revocation");
    let db_path = dir.join("store.sqlite3");
    let pool = open_local(&db_path, true).await.expect("open pool");
    let vault_root = dir.join("documents");
    let vault = DocumentVault::with_cap(pool.clone(), vault_root.clone(), DEFAULT_VAULT_CAP_BYTES);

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
         VALUES ('room_acl', 'prn_owner', 'ACL Desk', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("room");
    sqlx::query(
        "INSERT INTO room_members (room_id, principal_id, role)
         VALUES ('room_acl', 'prn_member', 'member')",
    )
    .execute(&pool)
    .await
    .expect("member");

    let text = "shared semiconductor capex forecast 2027";
    let _ = vault
        .store_document(StoreDocumentRequest {
            document_id: "doc_acl_shared".to_owned(),
            room_id: "room_acl".to_owned(),
            owner_principal_id: "prn_owner".to_owned(),
            filename: "capex.md".to_owned(),
            mime_type: "text/markdown".to_owned(),
            scope: DocumentScope::RoomShared,
            bytes: text.as_bytes().to_vec(),
            room_seq: 1,
            created_at: "2026-01-10T09:05:00Z".to_owned(),
            extraction_status: DocumentExtractionStatus::Extracted,
            unit_count: 1,
            chunk_count: 1,
            warnings: Vec::new(),
        })
        .await
        .expect("store doc");
    insert_document_chunks(
        &pool,
        "doc_acl_shared",
        "room_acl",
        DocumentScope::RoomShared,
        "prn_owner",
        &[DocumentChunkInput {
            chunk_id: "chk_acl_1".to_owned(),
            chunk_seq: 0,
            page_or_row: 1,
            char_start: 0,
            char_end: text.len() as u64,
            text: text.to_owned(),
        }],
    )
    .await
    .expect("index chunk");

    // Revoke member's room access (ACL change only — never a content delete).
    sqlx::query(
        "DELETE FROM room_members WHERE room_id = 'room_acl' AND principal_id = 'prn_member'",
    )
    .execute(&pool)
    .await
    .expect("revoke member");

    let sha = sha256_hex(text.as_bytes());
    assert_eq!(vault.blob_ref_count(&sha).await.expect("rc"), Some(1));
    assert!(
        vault_root
            .join(blob_relative_path(&sha).expect("rel"))
            .exists()
    );

    // Owner still finds the room_shared document and FTS5 entry intact.
    let owner_hits = search_document_chunks(
        &pool,
        &DocumentSearchQuery {
            room_id: "room_acl".to_owned(),
            caller_principal_id: "prn_owner".to_owned(),
            allow_owner_private: true,
            history_visible_from_seq: 1,
            document_id: None,
            page_or_row: None,
            query: "semiconductor capex".to_owned(),
            limit: 10,
        },
    )
    .await
    .expect("owner search");
    assert_eq!(owner_hits.len(), 1);
    assert_eq!(owner_hits[0].document_id, "doc_acl_shared");

    let _ = std::fs::remove_dir_all(&dir);
}
