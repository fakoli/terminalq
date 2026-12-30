-- Additive, private account-directory migration. No room-store copies.
CREATE TABLE IF NOT EXISTS account_passkeys (
    passkey_id TEXT PRIMARY KEY NOT NULL,
    principal_id TEXT NOT NULL REFERENCES accounts(principal_id) ON DELETE CASCADE,
    rp_id TEXT NOT NULL,
    user_handle TEXT NOT NULL,
    public_id TEXT NOT NULL UNIQUE,
    public_record TEXT NOT NULL,
    label TEXT NOT NULL CHECK (length(label) BETWEEN 1 AND 48),
    created_at TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS passkeys_by_account ON account_passkeys(principal_id, rp_id);

-- Unverified rows are reserved for owner-created accounts awaiting first setup.
-- Pending changes to a verified address exist only in the short-lived challenge.
CREATE TABLE IF NOT EXISTS account_email (
    principal_id TEXT PRIMARY KEY NOT NULL REFERENCES accounts(principal_id) ON DELETE CASCADE,
    address TEXT NOT NULL CHECK (length(address) BETWEEN 3 AND 254),
    verified INTEGER NOT NULL CHECK (verified IN (0, 1))
) STRICT;

CREATE TRIGGER IF NOT EXISTS reset_account_access AFTER UPDATE ON accounts
WHEN NEW.enabled = 0 OR NEW.must_change = 1
BEGIN
    DELETE FROM account_passkeys WHERE principal_id = NEW.principal_id;
    -- An explicit owner reset supersedes any previously issued setup or recovery route.
    DELETE FROM account_email WHERE principal_id = NEW.principal_id
        AND NEW.must_change = 1 AND NEW.password_phc <> OLD.password_phc;
END;

-- A pending inquiry is neither an account nor a room invitation. The address
-- is immutable until the owner declines or consumes the request.
CREATE TABLE IF NOT EXISTS access_requests (
    request_id TEXT PRIMARY KEY NOT NULL CHECK (length(request_id) = 36),
    display_name TEXT NOT NULL CHECK (length(display_name) BETWEEN 1 AND 80),
    email TEXT NOT NULL COLLATE NOCASE UNIQUE CHECK (length(email) BETWEEN 3 AND 254),
    reason TEXT NOT NULL CHECK (length(reason) BETWEEN 1 AND 360),
    created_at TEXT NOT NULL CHECK (unixepoch(created_at) IS NOT NULL)
) STRICT;
DELETE FROM access_requests WHERE unixepoch(created_at) <= unixepoch('now', '-30 days');
