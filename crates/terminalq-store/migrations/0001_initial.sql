-- TerminalQ initial durable schema (version 1).
-- Every resource has a stable text identity and explicit private ownership
-- or room scope. Human and bot principals are distinguishable.

CREATE TABLE principals (
    id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(id) > 0
            AND instr(id, char(0)) = 0
            AND id GLOB '[a-z]*'
            AND id NOT GLOB '*[^a-z0-9._-]*'
        ),
    kind TEXT NOT NULL CHECK (kind IN ('human', 'bot')),
    display_name TEXT NOT NULL
        CHECK (length(trim(display_name, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0),
    created_at TEXT NOT NULL CHECK (length(created_at) > 0)
);

CREATE TABLE rooms (
    id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(id) > 0
            AND instr(id, char(0)) = 0
            AND id GLOB '[a-z]*'
            AND id NOT GLOB '*[^a-z0-9._-]*'
        ),
    owner_principal_id TEXT NOT NULL REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    title TEXT NOT NULL
        CHECK (length(trim(title, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0),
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
    id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(id) > 0
            AND instr(id, char(0)) = 0
            AND id GLOB '[a-z]*'
            AND id NOT GLOB '*[^a-z0-9._-]*'
        ),
    owner_principal_id TEXT REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    room_id TEXT REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    created_at TEXT NOT NULL CHECK (length(created_at) > 0),
    CHECK ((owner_principal_id IS NULL) <> (room_id IS NULL))
);

CREATE INDEX resources_owner_principal_idx ON resources(owner_principal_id);
CREATE INDEX resources_room_idx ON resources(room_id);

CREATE TRIGGER rooms_owner_is_human
BEFORE INSERT ON rooms
WHEN (SELECT kind FROM principals WHERE id = NEW.owner_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'room owner must be a human principal');
END;

CREATE TRIGGER rooms_owner_immutable
BEFORE UPDATE OF owner_principal_id ON rooms
WHEN NEW.owner_principal_id IS NOT OLD.owner_principal_id
BEGIN
    SELECT RAISE(ABORT, 'room owner is immutable');
END;

CREATE TRIGGER rooms_owner_membership
AFTER INSERT ON rooms
BEGIN
    INSERT INTO room_members (room_id, principal_id, role)
    VALUES (NEW.id, NEW.owner_principal_id, 'owner');
END;

CREATE TRIGGER room_members_role_owner_only_for_room_owner
BEFORE INSERT ON room_members
WHEN NEW.role = 'owner'
    AND NEW.principal_id IS NOT (
        SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id
    )
BEGIN
    SELECT RAISE(ABORT, 'only the room owner may hold the owner role');
END;

CREATE TRIGGER room_members_protect_owner_delete
BEFORE DELETE ON room_members
WHEN OLD.principal_id IS (
        SELECT owner_principal_id FROM rooms WHERE id = OLD.room_id
    )
    AND OLD.role = 'owner'
BEGIN
    SELECT RAISE(ABORT, 'room owner membership cannot be removed');
END;

CREATE TRIGGER room_members_protect_owner_update
BEFORE UPDATE ON room_members
WHEN OLD.principal_id IS (
        SELECT owner_principal_id FROM rooms WHERE id = OLD.room_id
    )
    AND OLD.role = 'owner'
BEGIN
    SELECT RAISE(ABORT, 'room owner membership cannot be changed');
END;

CREATE TRIGGER room_members_role_owner_only_for_room_owner_update
BEFORE UPDATE OF room_id, principal_id, role ON room_members
WHEN NEW.role = 'owner'
    AND NEW.principal_id IS NOT (
        SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id
    )
BEGIN
    SELECT RAISE(ABORT, 'only the room owner may hold the owner role');
END;

CREATE TRIGGER room_members_owner_role_on_update
BEFORE UPDATE ON room_members
WHEN NEW.principal_id IS (
        SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id
    )
    AND NEW.role IS NOT 'owner'
BEGIN
    SELECT RAISE(ABORT, 'room owner membership must retain owner role');
END;

CREATE TRIGGER principals_kind_immutable
BEFORE UPDATE OF kind ON principals
WHEN NEW.kind IS NOT OLD.kind
BEGIN
    SELECT RAISE(ABORT, 'principal kind is immutable');
END;

CREATE TRIGGER principals_id_immutable_update
BEFORE UPDATE OF id ON principals
WHEN NEW.id IS NOT OLD.id
BEGIN
    SELECT RAISE(ABORT, 'principal identity is immutable');
END;

CREATE TRIGGER principals_no_replace_kind_mutation
BEFORE INSERT ON principals
WHEN EXISTS (SELECT 1 FROM principals WHERE id = NEW.id)
    AND NEW.kind IS NOT (SELECT kind FROM principals WHERE id = NEW.id)
BEGIN
    SELECT RAISE(ABORT, 'principal kind is immutable');
END;

CREATE TRIGGER principals_room_owner_must_be_human_on_insert
BEFORE INSERT ON principals
WHEN EXISTS (SELECT 1 FROM rooms WHERE owner_principal_id = NEW.id)
    AND NEW.kind IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'room owner must be a human principal');
END;

CREATE TRIGGER room_members_owner_role_on_insert
BEFORE INSERT ON room_members
WHEN NEW.principal_id IS (
        SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id
    )
    AND NEW.role IS NOT 'owner'
BEGIN
    SELECT RAISE(ABORT, 'room owner membership must retain owner role');
END;

CREATE TRIGGER rooms_no_replace_owner_change
BEFORE INSERT ON rooms
WHEN EXISTS (SELECT 1 FROM rooms WHERE id = NEW.id)
    AND NEW.owner_principal_id IS NOT (
        SELECT owner_principal_id FROM rooms WHERE id = NEW.id
    )
BEGIN
    SELECT RAISE(ABORT, 'room owner is immutable');
END;

CREATE TRIGGER resources_no_replace_scope_change
BEFORE INSERT ON resources
WHEN EXISTS (SELECT 1 FROM resources WHERE id = NEW.id)
    AND (
        NEW.owner_principal_id IS NOT (
            SELECT owner_principal_id FROM resources WHERE id = NEW.id
        )
        OR NEW.room_id IS NOT (
            SELECT room_id FROM resources WHERE id = NEW.id
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'resource ownership or room scope is immutable');
END;

CREATE TRIGGER resources_scope_immutable_update
BEFORE UPDATE OF owner_principal_id, room_id ON resources
WHEN NEW.owner_principal_id IS NOT OLD.owner_principal_id
    OR NEW.room_id IS NOT OLD.room_id
BEGIN
    SELECT RAISE(ABORT, 'resource ownership or room scope is immutable');
END;

CREATE TRIGGER resources_id_immutable_update
BEFORE UPDATE OF id ON resources
WHEN NEW.id IS NOT OLD.id
BEGIN
    SELECT RAISE(ABORT, 'resource identity is immutable');
END;
