-- Schema version 9: SQLite FTS5 chunk index for Local Document Vault (PRD-14 T1403).
-- External-content FTS5 virtual table synced via triggers on `document_chunks`.

CREATE TABLE IF NOT EXISTS document_chunks (
    chunk_rowid INTEGER PRIMARY KEY,
    chunk_id TEXT NOT NULL UNIQUE
        CHECK (
            length(chunk_id) BETWEEN 5 AND 160
            AND instr(chunk_id, char(0)) = 0
            AND chunk_id GLOB 'chk_[a-z0-9]*'
            AND chunk_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    document_id TEXT NOT NULL
        REFERENCES documents(document_id) ON UPDATE RESTRICT ON DELETE CASCADE,
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    scope TEXT NOT NULL
        CHECK (scope IN ('owner_private', 'room_shared')),
    owner_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    chunk_seq INTEGER NOT NULL
        CHECK (chunk_seq >= 0),
    page_or_row INTEGER NOT NULL
        CHECK (page_or_row >= 1),
    char_start INTEGER NOT NULL
        CHECK (char_start >= 0),
    char_end INTEGER NOT NULL
        CHECK (char_end >= char_start),
    text TEXT NOT NULL
        CHECK (length(text) > 0)
);

CREATE UNIQUE INDEX IF NOT EXISTS document_chunks_doc_seq_idx
    ON document_chunks(document_id, chunk_seq);

CREATE INDEX IF NOT EXISTS document_chunks_room_scope_idx
    ON document_chunks(room_id, scope, owner_principal_id);

CREATE INDEX IF NOT EXISTS document_chunks_doc_page_idx
    ON document_chunks(document_id, page_or_row);

CREATE VIRTUAL TABLE IF NOT EXISTS document_chunks_fts USING fts5(
    text,
    content='document_chunks',
    content_rowid='chunk_rowid',
    tokenize='unicode61'
);

CREATE TRIGGER IF NOT EXISTS document_chunks_fts_insert
AFTER INSERT ON document_chunks
BEGIN
    INSERT INTO document_chunks_fts (rowid, text)
    VALUES (NEW.chunk_rowid, NEW.text);
END;

CREATE TRIGGER IF NOT EXISTS document_chunks_fts_delete
AFTER DELETE ON document_chunks
BEGIN
    INSERT INTO document_chunks_fts (document_chunks_fts, rowid, text)
    VALUES ('delete', OLD.chunk_rowid, OLD.text);
END;

CREATE TRIGGER IF NOT EXISTS document_chunks_fts_update
AFTER UPDATE OF text ON document_chunks
BEGIN
    INSERT INTO document_chunks_fts (document_chunks_fts, rowid, text)
    VALUES ('delete', OLD.chunk_rowid, OLD.text);
    INSERT INTO document_chunks_fts (rowid, text)
    VALUES (NEW.chunk_rowid, NEW.text);
END;

-- Durable post-commit garbage-collection queue for zero-refcount SHA-256 blobs.
-- Ensures blob unlinks are crash-safe, retryable, and serialized against re-uploads.
CREATE TABLE IF NOT EXISTS document_blob_gc_queue (
    sha256 TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(sha256) = 64
            AND sha256 NOT GLOB '*[^0-9a-f]*'
        ),
    enqueued_at TEXT NOT NULL
        CHECK (length(enqueued_at) >= 20)
);
