-- Installed once inside the first authenticated offline rename. An update
-- must match the exact owner transition and revision recorded in this same
-- transaction. Ordinary owner and member updates cannot change identity.
CREATE TABLE owner_login_changes (
    previous_username TEXT PRIMARY KEY NOT NULL,
    next_username TEXT NOT NULL UNIQUE,
    previous_revision INTEGER NOT NULL UNIQUE CHECK (previous_revision > 0),
    CHECK (previous_username <> next_username)
) STRICT;

CREATE TRIGGER reserve_former_owner_names BEFORE INSERT ON accounts
WHEN EXISTS (SELECT 1 FROM owner_login_changes WHERE previous_username = NEW.username)
BEGIN
    SELECT RAISE(ABORT, 'account username already exists');
END;

DROP TRIGGER accounts_identity_immutable;
CREATE TRIGGER accounts_identity_immutable BEFORE UPDATE ON accounts
WHEN NEW.principal_id IS NOT OLD.principal_id
    OR (NEW.username IS NOT OLD.username AND (
        OLD.principal_id <> 'prn_owner_human'
        OR NEW.revision <> OLD.revision + 1
        OR EXISTS (SELECT 1 FROM accounts WHERE username = NEW.username)
        OR EXISTS (SELECT 1 FROM owner_login_changes WHERE previous_username = NEW.username)
        OR NOT EXISTS (
            SELECT 1 FROM owner_login_changes
            WHERE previous_username = OLD.username AND next_username = NEW.username
              AND previous_revision = OLD.revision
        )
    ))
BEGIN
    SELECT RAISE(ABORT, 'account principal and username are immutable');
END;
