-- Per-principal navigation state and authorized room reopen materialization.
-- The selected room is intentionally a soft reference: retaining the stable id
-- lets reads report a safe unavailable state after access or room removal.

CREATE TABLE user_preferences (
    principal_id TEXT NOT NULL PRIMARY KEY
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE CASCADE,
    last_selected_room_id TEXT
        CHECK (
            last_selected_room_id IS NULL
            OR (
                length(last_selected_room_id) > 0
                AND instr(last_selected_room_id, char(0)) = 0
                AND last_selected_room_id GLOB '[a-z]*'
                AND last_selected_room_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND substr(updated_at, 5, 1) = '-'
            AND substr(updated_at, 8, 1) = '-'
            AND substr(updated_at, 11, 1) = 'T'
            AND substr(updated_at, 14, 1) = ':'
            AND substr(updated_at, 17, 1) = ':'
            AND substr(updated_at, -1, 1) = 'Z'
        )
);

CREATE INDEX user_preferences_last_room_idx
ON user_preferences(last_selected_room_id)
WHERE last_selected_room_id IS NOT NULL;

CREATE TABLE room_snapshots (
    room_id TEXT NOT NULL PRIMARY KEY
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    snapshot_json TEXT NOT NULL
        CHECK (json_valid(snapshot_json) AND json_type(snapshot_json) = 'object'),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND substr(updated_at, 5, 1) = '-'
            AND substr(updated_at, 8, 1) = '-'
            AND substr(updated_at, 11, 1) = 'T'
            AND substr(updated_at, 14, 1) = ':'
            AND substr(updated_at, 17, 1) = ':'
            AND substr(updated_at, -1, 1) = 'Z'
        )
);
