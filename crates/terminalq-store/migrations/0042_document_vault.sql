-- Schema version 8: Content-addressed Local Document Vault (PRD-14 T1401).
-- Tracks SHA-256 reference-counted local blobs and room/scope-isolated metadata.

CREATE TABLE IF NOT EXISTS document_blobs (
    sha256 TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(sha256) = 64
            AND sha256 NOT GLOB '*[^0-9a-f]*'
        ),
    byte_size INTEGER NOT NULL
        CHECK (byte_size BETWEEN 1 AND 26214400),
    ref_count INTEGER NOT NULL DEFAULT 0
        CHECK (ref_count >= 0),
    relative_path TEXT NOT NULL
        CHECK (
            length(relative_path) = 73
            AND relative_path GLOB 'blobs/[0-9a-f][0-9a-f]/[0-9a-f]*'
        ),
    created_at TEXT NOT NULL
        CHECK (length(created_at) >= 20)
);

CREATE TABLE IF NOT EXISTS documents (
    document_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(document_id) BETWEEN 4 AND 128
            AND instr(document_id, char(0)) = 0
            AND document_id GLOB 'doc_[a-z0-9]*'
            AND document_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    owner_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    filename TEXT NOT NULL
        CHECK (length(filename) BETWEEN 1 AND 160),
    mime_type TEXT NOT NULL
        CHECK (mime_type IN ('application/pdf', 'text/csv', 'text/markdown', 'text/plain')),
    kind TEXT NOT NULL
        CHECK (kind IN ('pdf', 'csv', 'markdown', 'plain_text')),
    scope TEXT NOT NULL
        CHECK (scope IN ('owner_private', 'room_shared')),
    sha256 TEXT NOT NULL
        REFERENCES document_blobs(sha256) ON UPDATE RESTRICT ON DELETE RESTRICT,
    byte_size INTEGER NOT NULL
        CHECK (byte_size BETWEEN 1 AND 26214400),
    extraction_status TEXT NOT NULL DEFAULT 'pending'
        CHECK (extraction_status IN ('pending', 'extracted', 'image_only_no_text', 'failed')),
    unit_count INTEGER NOT NULL DEFAULT 0
        CHECK (unit_count >= 0),
    chunk_count INTEGER NOT NULL DEFAULT 0
        CHECK (chunk_count >= 0),
    license_class TEXT NOT NULL DEFAULT 'user_supplied'
        CHECK (license_class = 'user_supplied'),
    warnings_json TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(warnings_json) AND json_type(warnings_json) = 'array'),
    room_seq INTEGER NOT NULL
        CHECK (room_seq >= 1),
    created_at TEXT NOT NULL
        CHECK (length(created_at) >= 20)
);

CREATE INDEX IF NOT EXISTS documents_room_scope_idx
    ON documents(room_id, scope, created_at DESC);

CREATE INDEX IF NOT EXISTS documents_owner_room_idx
    ON documents(owner_principal_id, room_id);

CREATE INDEX IF NOT EXISTS documents_sha256_idx
    ON documents(sha256);
