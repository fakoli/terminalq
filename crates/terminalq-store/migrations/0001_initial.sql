-- TerminalQ initial durable schema (version 1).
-- Every resource has a stable text identity and explicit private ownership
-- or room scope. Human and bot principals are distinguishable.

CREATE TABLE principals (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    kind TEXT NOT NULL CHECK (kind IN ('human', 'bot')),
    display_name TEXT NOT NULL CHECK (length(trim(display_name)) > 0),
    created_at TEXT NOT NULL CHECK (length(created_at) > 0)
);

CREATE TABLE rooms (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    owner_principal_id TEXT NOT NULL REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    title TEXT NOT NULL CHECK (length(trim(title)) > 0),
    created_at TEXT NOT NULL CHECK (length(created_at) > 0)
);

CREATE INDEX rooms_owner_principal_idx ON rooms(owner_principal_id);

CREATE TABLE room_members (
    room_id TEXT NOT NULL REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    principal_id TEXT NOT NULL REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    role TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    PRIMARY KEY (room_id, principal_id)
);

CREATE INDEX room_members_principal_idx ON room_members(principal_id);

CREATE TABLE resources (
    id TEXT NOT NULL PRIMARY KEY CHECK (length(id) > 0),
    owner_principal_id TEXT REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    room_id TEXT REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    created_at TEXT NOT NULL CHECK (length(created_at) > 0),
    CHECK ((owner_principal_id IS NULL) <> (room_id IS NULL))
);

CREATE INDEX resources_owner_principal_idx ON resources(owner_principal_id);
CREATE INDEX resources_room_idx ON resources(room_id);
