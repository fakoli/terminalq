-- Schema version 10: Local SQLite Thesis & Decision Journal (PRD-15 T1505).
-- Stores room-scoped dated conviction entries, server-verified reference prices,
-- invalidation triggers, UTC review dates, validated artifact links, and
-- principal-scoped idempotency records.

CREATE TABLE IF NOT EXISTS thesis_entries (
    thesis_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(thesis_id) BETWEEN 5 AND 128
            AND instr(thesis_id, char(0)) = 0
            AND thesis_id GLOB 'ths_[a-z0-9]*'
            AND thesis_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    author_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    ticker TEXT
        CHECK (
            ticker IS NULL
            OR (
                length(ticker) BETWEEN 1 AND 16
                AND ticker GLOB '[A-Z0-9]*'
                AND ticker NOT GLOB '*[^A-Z0-9.-]*'
            )
        ),
    topic TEXT NOT NULL
        CHECK (
            length(topic) BETWEEN 1 AND 160
            AND instr(topic, char(0)) = 0
        ),
    stance TEXT NOT NULL
        CHECK (stance IN ('watch', 'hold', 'trim', 'pass')),
    reference_price_cents INTEGER
        CHECK (reference_price_cents IS NULL OR reference_price_cents >= 0),
    reference_price_display TEXT
        CHECK (
            reference_price_display IS NULL
            OR (
                length(reference_price_display) BETWEEN 1 AND 40
                AND instr(reference_price_display, char(0)) = 0
            )
        ),
    reference_price_currency TEXT
        CHECK (
            reference_price_currency IS NULL
            OR (
                length(reference_price_currency) = 3
                AND reference_price_currency NOT GLOB '*[^A-Z]*'
            )
        ),
    reference_as_of TEXT
        CHECK (
            reference_as_of IS NULL
            OR (
                length(reference_as_of) >= 20
                AND reference_as_of GLOB '*Z'
            )
        ),
    thesis_summary TEXT NOT NULL
        CHECK (
            length(thesis_summary) BETWEEN 1 AND 2000
            AND instr(thesis_summary, char(0)) = 0
        ),
    invalidation_trigger TEXT NOT NULL
        CHECK (
            length(invalidation_trigger) BETWEEN 1 AND 600
            AND instr(invalidation_trigger, char(0)) = 0
        ),
    target_review_at TEXT NOT NULL
        CHECK (
            length(target_review_at) >= 20
            AND target_review_at GLOB '*Z'
        ),
    review_status TEXT NOT NULL DEFAULT 'upcoming'
        CHECK (review_status IN ('upcoming', 'reviewed', 'invalidated', 'archived')),
    reviewed_at TEXT
        CHECK (
            reviewed_at IS NULL
            OR (
                length(reviewed_at) >= 20
                AND reviewed_at GLOB '*Z'
            )
        ),
    outcome_note TEXT
        CHECK (
            outcome_note IS NULL
            OR (
                length(outcome_note) <= 1000
                AND instr(outcome_note, char(0)) = 0
            )
        ),
    linked_brief_id TEXT
        CHECK (
            linked_brief_id IS NULL
            OR (
                length(linked_brief_id) BETWEEN 3 AND 128
                AND instr(linked_brief_id, char(0)) = 0
                AND linked_brief_id GLOB '[a-z]*_[a-z0-9]*'
                AND linked_brief_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    linked_artifact_id TEXT
        CHECK (
            linked_artifact_id IS NULL
            OR (
                length(linked_artifact_id) BETWEEN 3 AND 128
                AND instr(linked_artifact_id, char(0)) = 0
                AND linked_artifact_id GLOB '[a-z]*_[a-z0-9]*'
                AND linked_artifact_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    created_at TEXT NOT NULL
        CHECK (
            length(created_at) >= 20
            AND created_at GLOB '*Z'
        ),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND updated_at GLOB '*Z'
        ),
    CHECK (
        (
            reference_price_cents IS NULL
            AND reference_price_display IS NULL
            AND reference_price_currency IS NULL
            AND reference_as_of IS NULL
        )
        OR (
            reference_price_cents IS NOT NULL
            AND reference_price_display IS NOT NULL
            AND reference_price_currency IS NOT NULL
            AND reference_as_of IS NOT NULL
        )
    )
);

CREATE INDEX IF NOT EXISTS thesis_entries_room_review_idx
    ON thesis_entries(room_id, review_status, target_review_at ASC);

CREATE INDEX IF NOT EXISTS thesis_entries_room_ticker_idx
    ON thesis_entries(room_id, ticker, updated_at DESC);

CREATE INDEX IF NOT EXISTS thesis_entries_author_room_idx
    ON thesis_entries(author_principal_id, room_id);

CREATE TABLE IF NOT EXISTS thesis_idempotency (
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    operation TEXT NOT NULL
        CHECK (operation IN ('create', 'update')),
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
    PRIMARY KEY (room_id, principal_id, operation, idempotency_key)
);
