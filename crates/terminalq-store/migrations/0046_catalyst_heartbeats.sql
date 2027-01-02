-- Schema version 12: Catalyst Calendar -> Heartbeat scheduler configuration,
-- quiet-hours & IANA timezone persistence, room defaults (D005 / R008), and
-- restart-safe deduplication & deferral ledger (PRD-15 T1508).

CREATE TABLE IF NOT EXISTS room_catalyst_heartbeats (
    room_id TEXT NOT NULL PRIMARY KEY
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    enabled INTEGER NOT NULL DEFAULT 0
        CHECK (enabled IN (0, 1)),
    default_policy TEXT NOT NULL DEFAULT 'opt_in_migrated'
        CHECK (
            default_policy IN (
                'auto_enabled_owner_private',
                'opt_in_shared',
                'opt_in_migrated'
            )
        ),
    timezone TEXT NOT NULL DEFAULT 'UTC'
        CHECK (
            length(timezone) BETWEEN 2 AND 64
            AND instr(timezone, char(0)) = 0
            AND instr(timezone, '..') = 0
        ),
    quiet_hours_start TEXT NOT NULL DEFAULT '22:00'
        CHECK (
            length(quiet_hours_start) = 5
            AND substr(quiet_hours_start, 3, 1) = ':'
            AND quiet_hours_start GLOB '[0-2][0-9]:[0-5][0-9]'
        ),
    quiet_hours_end TEXT NOT NULL DEFAULT '07:00'
        CHECK (
            length(quiet_hours_end) = 5
            AND substr(quiet_hours_end, 3, 1) = ':'
            AND quiet_hours_end GLOB '[0-2][0-9]:[0-5][0-9]'
        ),
    watched_tickers_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(watched_tickers_json)
            AND json_type(watched_tickers_json) = 'array'
        ),
    include_portfolio_tickers INTEGER NOT NULL DEFAULT 0
        CHECK (include_portfolio_tickers IN (0, 1)),
    lead_time_hours INTEGER NOT NULL DEFAULT 48
        CHECK (lead_time_hours BETWEEN 1 AND 168),
    daily_budget_guard_enabled INTEGER NOT NULL DEFAULT 1
        CHECK (daily_budget_guard_enabled IN (0, 1)),
    paid_spend_allowed INTEGER NOT NULL DEFAULT 0
        CHECK (paid_spend_allowed = 0),
    last_run_status TEXT NOT NULL DEFAULT 'idle'
        CHECK (
            last_run_status IN (
                'idle',
                'completed',
                'deferred_quiet_hours',
                'deferred_budget',
                'deduplicated',
                'skipped_disabled'
            )
        ),
    last_run_at TEXT
        CHECK (
            last_run_at IS NULL
            OR (length(last_run_at) >= 20 AND last_run_at GLOB '*Z')
        ),
    last_catalyst_id TEXT
        CHECK (
            last_catalyst_id IS NULL
            OR (
                length(last_catalyst_id) BETWEEN 3 AND 128
                AND instr(last_catalyst_id, char(0)) = 0
                AND last_catalyst_id GLOB '[a-z]*_*'
                AND last_catalyst_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    last_deferred_reason TEXT
        CHECK (
            last_deferred_reason IS NULL
            OR (
                length(last_deferred_reason) <= 240
                AND instr(last_deferred_reason, char(0)) = 0
            )
        ),
    revision INTEGER NOT NULL DEFAULT 0
        CHECK (revision >= 0),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND updated_at GLOB '*Z'
        )
);

CREATE TABLE IF NOT EXISTS catalyst_heartbeat_runs (
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    bot_id TEXT NOT NULL
        CHECK (
            length(bot_id) BETWEEN 3 AND 128
            AND instr(bot_id, char(0)) = 0
            AND bot_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    catalyst_id TEXT NOT NULL
        CHECK (
            length(catalyst_id) BETWEEN 3 AND 128
            AND instr(catalyst_id, char(0)) = 0
            AND catalyst_id GLOB '[a-z]*_*'
            AND catalyst_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    dedupe_key TEXT NOT NULL
        CHECK (
            length(dedupe_key) BETWEEN 1 AND 240
            AND instr(dedupe_key, char(0)) = 0
        ),
    status TEXT NOT NULL
        CHECK (
            status IN (
                'in_progress',
                'completed',
                'deferred_quiet_hours',
                'deferred_budget',
                'deduplicated',
                'skipped_disabled'
            )
        ),
    defer_reason TEXT
        CHECK (
            defer_reason IS NULL
            OR (
                length(defer_reason) <= 240
                AND instr(defer_reason, char(0)) = 0
            )
        ),
    published_contribution_id TEXT
        CHECK (
            published_contribution_id IS NULL
            OR (
                length(published_contribution_id) BETWEEN 3 AND 128
                AND instr(published_contribution_id, char(0)) = 0
            )
        ),
    attempt_count INTEGER NOT NULL DEFAULT 1
        CHECK (attempt_count >= 1),
    first_seen_at TEXT NOT NULL
        CHECK (
            length(first_seen_at) >= 20
            AND first_seen_at GLOB '*Z'
        ),
    last_evaluated_at TEXT NOT NULL
        CHECK (
            length(last_evaluated_at) >= 20
            AND last_evaluated_at GLOB '*Z'
        ),
    completed_at TEXT
        CHECK (
            completed_at IS NULL
            OR (length(completed_at) >= 20 AND completed_at GLOB '*Z')
        ),
    PRIMARY KEY (room_id, bot_id, catalyst_id)
);

CREATE INDEX IF NOT EXISTS catalyst_heartbeat_runs_room_status_idx
    ON catalyst_heartbeat_runs(room_id, status, last_evaluated_at DESC);

CREATE INDEX IF NOT EXISTS catalyst_heartbeat_runs_room_dedupe_idx
    ON catalyst_heartbeat_runs(room_id, bot_id, dedupe_key);

CREATE UNIQUE INDEX IF NOT EXISTS catalyst_heartbeat_runs_active_dedupe_uidx
    ON catalyst_heartbeat_runs(room_id, bot_id, dedupe_key)
    WHERE status IN ('in_progress', 'completed');

CREATE TABLE IF NOT EXISTS room_catalyst_heartbeat_idempotency (
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    idempotency_key TEXT NOT NULL
        CHECK (length(idempotency_key) BETWEEN 8 AND 128),
    request_sha256 TEXT NOT NULL
        CHECK (
            length(request_sha256) = 64
            AND request_sha256 NOT GLOB '*[^0-9a-f]*'
        ),
    response_json TEXT NOT NULL
        CHECK (json_valid(response_json) AND json_type(response_json) = 'object'),
    created_at TEXT NOT NULL
        CHECK (
            length(created_at) >= 20
            AND created_at GLOB '*Z'
        ),
    PRIMARY KEY (room_id, principal_id, idempotency_key)
);

-- D005 / R008: Pre-existing rooms upgraded from V11 -> V12 MUST default to
-- disabled (opt-in) so background Catalyst Heartbeat runs never start unexpectedly.
INSERT OR IGNORE INTO room_catalyst_heartbeats (
    room_id,
    enabled,
    default_policy,
    timezone,
    quiet_hours_start,
    quiet_hours_end,
    watched_tickers_json,
    include_portfolio_tickers,
    lead_time_hours,
    daily_budget_guard_enabled,
    paid_spend_allowed,
    last_run_status,
    revision,
    updated_at
)
SELECT
    r.id,
    0,
    'opt_in_migrated',
    'UTC',
    '22:00',
    '07:00',
    '[]',
    0,
    48,
    1,
    0,
    'idle',
    0,
    CASE
        WHEN length(r.created_at) >= 20
            AND substr(r.created_at, 5, 1) = '-'
            AND substr(r.created_at, 8, 1) = '-'
            AND substr(r.created_at, 11, 1) = 'T'
            AND substr(r.created_at, 14, 1) = ':'
            AND substr(r.created_at, 17, 1) = ':'
            AND substr(r.created_at, -1, 1) = 'Z'
        THEN r.created_at
        ELSE '1970-01-01T00:00:00Z'
    END
FROM rooms AS r;

-- D005 / R008: Newly created owner-private rooms auto-enable Catalyst Heartbeats
-- (public/macro schedules + room-explicitly watched tickers only until PRD-13's
-- portfolio bot-read grant is explicitly enabled).
CREATE TRIGGER rooms_default_catalyst_heartbeat
AFTER INSERT ON rooms
BEGIN
    INSERT OR IGNORE INTO room_catalyst_heartbeats (
        room_id,
        enabled,
        default_policy,
        timezone,
        quiet_hours_start,
        quiet_hours_end,
        watched_tickers_json,
        include_portfolio_tickers,
        lead_time_hours,
        daily_budget_guard_enabled,
        paid_spend_allowed,
        last_run_status,
        revision,
        updated_at
    ) VALUES (
        NEW.id,
        1,
        'auto_enabled_owner_private',
        'UTC',
        '22:00',
        '07:00',
        '[]',
        0,
        48,
        1,
        0,
        'idle',
        0,
        CASE
            WHEN length(NEW.created_at) >= 20
                AND substr(NEW.created_at, 5, 1) = '-'
                AND substr(NEW.created_at, 8, 1) = '-'
                AND substr(NEW.created_at, 11, 1) = 'T'
                AND substr(NEW.created_at, 14, 1) = ':'
                AND substr(NEW.created_at, 17, 1) = ':'
                AND substr(NEW.created_at, -1, 1) = 'Z'
            THEN NEW.created_at
            ELSE '1970-01-01T00:00:00Z'
        END
    );
END;

-- D005 / R008: When a newly created room enables shared human access before any
-- explicit Catalyst Heartbeat configuration (revision = 0), switch it to opt-in.
CREATE TRIGGER room_settings_shared_catalyst_opt_in
AFTER UPDATE OF shared_human_rooms_enabled ON room_settings
WHEN NEW.shared_human_rooms_enabled = 1
BEGIN
    UPDATE room_catalyst_heartbeats
    SET enabled = 0,
        default_policy = 'opt_in_shared'
    WHERE room_id = NEW.room_id
      AND revision = 0
      AND default_policy = 'auto_enabled_owner_private';
END;

-- D005 / R008: When a second human joins a room before any explicit Catalyst
-- Heartbeat configuration (revision = 0), switch it to opt-in shared mode.
CREATE TRIGGER room_members_shared_catalyst_opt_in
AFTER INSERT ON room_members
WHEN (SELECT kind FROM principals WHERE id = NEW.principal_id) = 'human'
    AND NEW.principal_id <> (SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id)
BEGIN
    UPDATE room_catalyst_heartbeats
    SET enabled = 0,
        default_policy = 'opt_in_shared'
    WHERE room_id = NEW.room_id
      AND revision = 0
      AND default_policy = 'auto_enabled_owner_private';
END;

-- Restart-safe deduplication guard: a completed catalyst run can never be
-- downgraded back to deferred or re-opened.
CREATE TRIGGER catalyst_heartbeat_runs_completed_immutable
BEFORE UPDATE ON catalyst_heartbeat_runs
WHEN OLD.status = 'completed' AND NEW.status <> 'completed'
BEGIN
    SELECT RAISE(ABORT, 'completed catalyst heartbeat run cannot be downgraded');
END;
