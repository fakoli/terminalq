-- Private account directory schema for TerminalQ.
-- One STRICT table only: authorization is bound to the immutable principal id,
-- never to a client-selectable role column. There are no seeded credentials.

CREATE TABLE accounts (
    principal_id TEXT PRIMARY KEY NOT NULL,
    username TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    password_phc TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    must_change INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 1,
    CONSTRAINT accounts_principal_id_format CHECK (
        principal_id = 'prn_owner_human'
        OR (
            length(principal_id) = 41
            AND substr(principal_id, 1, 9) = 'prn_user_'
            AND substr(principal_id, 10) NOT GLOB '*[^0-9a-f]*'
        )
    ),
    CONSTRAINT accounts_username_format CHECK (
        length(username) BETWEEN 3 AND 32
        AND username = lower(username)
        AND username GLOB '[a-z]*'
        AND username NOT GLOB '*[^a-z0-9_-]*'
    ),
    -- SQLite trim() defaults to ASCII space. Match the Unicode White_Space
    -- set used by Rust str::trim on both inserts and updates.
    CONSTRAINT accounts_display_name_format CHECK (
        length(display_name) BETWEEN 1 AND 80
        AND display_name = trim(display_name, char(
            9, 10, 11, 12, 13, 32, 133, 160, 5760, 8192, 8193, 8194, 8195,
            8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288
        ))
    ),
    CONSTRAINT accounts_password_phc_nonempty CHECK (
        trim(password_phc, char(
            9, 10, 11, 12, 13, 32, 133, 160, 5760, 8192, 8193, 8194, 8195,
            8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288
        )) <> ''
    ),
    CONSTRAINT accounts_text_no_nul CHECK (
        instr(principal_id, char(0)) = 0
        AND instr(username, char(0)) = 0
        AND instr(display_name, char(0)) = 0
        AND instr(password_phc, char(0)) = 0
    ),
    CONSTRAINT accounts_enabled_boolean CHECK (enabled IN (0, 1)),
    CONSTRAINT accounts_must_change_boolean CHECK (must_change IN (0, 1)),
    CONSTRAINT accounts_revision_positive CHECK (revision >= 1)
) STRICT;

-- Replacement inserts must not alias an existing principal id or username.
CREATE TRIGGER accounts_insert_conflict_guard
BEFORE INSERT ON accounts
FOR EACH ROW
WHEN EXISTS (
    SELECT 1 FROM accounts
    WHERE principal_id = NEW.principal_id OR username = NEW.username
)
BEGIN
    SELECT RAISE(ABORT, 'account principal or username already exists');
END;

-- The owner is always born enabled and without a temporary-password flag.
CREATE TRIGGER accounts_owner_insert_guard
BEFORE INSERT ON accounts
FOR EACH ROW
WHEN NEW.principal_id = 'prn_owner_human'
    AND (NEW.enabled <> 1 OR NEW.must_change <> 0)
BEGIN
    SELECT RAISE(ABORT, 'owner must remain enabled without a temporary password');
END;

-- Principal ids and usernames are stable for every account.
CREATE TRIGGER accounts_identity_immutable
BEFORE UPDATE ON accounts
FOR EACH ROW
WHEN NEW.principal_id IS NOT OLD.principal_id
    OR NEW.username IS NOT OLD.username
BEGIN
    SELECT RAISE(ABORT, 'account principal and username are immutable');
END;

-- Every account update advances revision by exactly one, rejecting stale writes.
CREATE TRIGGER accounts_revision_advance_once
BEFORE UPDATE ON accounts
FOR EACH ROW
WHEN NEW.revision <> OLD.revision + 1
BEGIN
    SELECT RAISE(ABORT, 'account revision must advance by exactly one');
END;

-- The owner cannot be disabled or assigned a temporary password.
CREATE TRIGGER accounts_owner_update_guard
BEFORE UPDATE ON accounts
FOR EACH ROW
WHEN OLD.principal_id = 'prn_owner_human'
    AND (NEW.enabled <> 1 OR NEW.must_change <> 0)
BEGIN
    SELECT RAISE(ABORT, 'owner cannot be disabled or require a password change');
END;

-- The owner can never be deleted.
CREATE TRIGGER accounts_owner_delete_guard
BEFORE DELETE ON accounts
FOR EACH ROW
WHEN OLD.principal_id = 'prn_owner_human'
BEGIN
    SELECT RAISE(ABORT, 'owner cannot be deleted');
END;
