-- TerminalQ migration ledger and durable-event retention registry (version 2).
-- Checksums are inserted by the migration runner in the same transaction as
-- this table, the retention floor snapshot, and PRAGMA user_version.

CREATE TABLE terminalq_schema_migrations (
    version INTEGER NOT NULL PRIMARY KEY CHECK (version >= 1),
    name TEXT NOT NULL UNIQUE CHECK (length(trim(name)) > 0),
    checksum BLOB NOT NULL CHECK (length(checksum) = 32)
);

CREATE TABLE durable_event_retention_floors (
    room_id TEXT NOT NULL PRIMARY KEY
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE CASCADE,
    first_retained_sequence INTEGER NOT NULL
        CHECK (first_retained_sequence >= 1)
);

INSERT INTO durable_event_retention_floors (room_id, first_retained_sequence)
SELECT heads.room_id,
       COALESCE(MIN(events.room_sequence), heads.last_event_sequence + 1)
FROM room_mutation_heads AS heads
LEFT JOIN durable_events AS events ON events.room_id = heads.room_id
GROUP BY heads.room_id, heads.last_event_sequence;

CREATE TRIGGER room_mutation_heads_create_retention_floor
AFTER INSERT ON room_mutation_heads
FOR EACH ROW
BEGIN
    INSERT INTO durable_event_retention_floors (room_id, first_retained_sequence)
    VALUES (NEW.room_id, 1);
END;
