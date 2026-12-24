-- TerminalQ migration ledger (version 2).
-- Checksums are inserted by the migration runner in the same transaction as
-- this table and PRAGMA user_version.

CREATE TABLE terminalq_schema_migrations (
    version INTEGER NOT NULL PRIMARY KEY CHECK (version >= 1),
    name TEXT NOT NULL UNIQUE CHECK (length(trim(name)) > 0),
    checksum BLOB NOT NULL CHECK (length(checksum) = 32)
);
