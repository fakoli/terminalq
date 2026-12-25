-- Ordered SSE dispatcher progress was added after the v2 preferences schema.
-- Keep 0001 immutable so existing migration ledgers retain their checksum.

CREATE TABLE event_dispatch_cursors (
    room_id TEXT NOT NULL PRIMARY KEY
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    last_dispatched_sequence INTEGER NOT NULL
        CHECK (last_dispatched_sequence >= 0)
);
