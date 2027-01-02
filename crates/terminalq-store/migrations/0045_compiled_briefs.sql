-- Schema version 11: Immutable versioned CompiledBrief artifacts (PRD-15 T1504).
-- Stores room-scoped compiled investment briefs grounded strictly in room-visible
-- evidence, with redaction-mode tracking and principal-scoped idempotency records.

CREATE TABLE IF NOT EXISTS compiled_briefs (
    brief_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(brief_id) BETWEEN 7 AND 128
            AND instr(brief_id, char(0)) = 0
            AND brief_id GLOB 'brief_[a-z0-9]*'
            AND brief_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    version INTEGER NOT NULL
        CHECK (version >= 1),
    supersedes_brief_id TEXT
        CHECK (
            supersedes_brief_id IS NULL
            OR (
                length(supersedes_brief_id) BETWEEN 7 AND 128
                AND instr(supersedes_brief_id, char(0)) = 0
                AND supersedes_brief_id GLOB 'brief_[a-z0-9]*'
                AND supersedes_brief_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    title TEXT NOT NULL
        CHECK (
            length(title) BETWEEN 1 AND 160
            AND instr(title, char(0)) = 0
        ),
    subject_tickers_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(subject_tickers_json)
            AND json_type(subject_tickers_json) = 'array'
        ),
    compiled_by_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    room_visibility TEXT NOT NULL
        CHECK (room_visibility IN ('owner_private', 'shared')),
    redaction_mode TEXT NOT NULL
        CHECK (
            redaction_mode IN (
                'owner_private_excluded',
                'approved_disclosure_included',
                'owner_room_unredacted'
            )
        ),
    verdict TEXT NOT NULL
        CHECK (
            length(verdict) BETWEEN 1 AND 2000
            AND instr(verdict, char(0)) = 0
        ),
    stance_label TEXT
        CHECK (
            stance_label IS NULL
            OR (
                length(stance_label) BETWEEN 1 AND 64
                AND instr(stance_label, char(0)) = 0
            )
        ),
    bull_case_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(bull_case_json)
            AND json_type(bull_case_json) = 'array'
        ),
    dissent_bear_case_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(dissent_bear_case_json)
            AND json_type(dissent_bear_case_json) = 'array'
        ),
    key_numbers_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(key_numbers_json)
            AND json_type(key_numbers_json) = 'array'
        ),
    cited_sources_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(cited_sources_json)
            AND json_type(cited_sources_json) = 'array'
        ),
    open_risks_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(open_risks_json)
            AND json_type(open_risks_json) = 'array'
        ),
    disclaimers_json TEXT NOT NULL
        CHECK (
            json_valid(disclaimers_json)
            AND json_type(disclaimers_json) = 'array'
        ),
    source_watermark_seq INTEGER NOT NULL
        CHECK (source_watermark_seq >= 0),
    compiled_at TEXT NOT NULL
        CHECK (
            length(compiled_at) >= 20
            AND compiled_at GLOB '*Z'
        ),
    UNIQUE (room_id, version)
);

CREATE INDEX IF NOT EXISTS compiled_briefs_room_version_idx
    ON compiled_briefs(room_id, version DESC);

CREATE INDEX IF NOT EXISTS compiled_briefs_room_compiled_at_idx
    ON compiled_briefs(room_id, compiled_at DESC);

CREATE TABLE IF NOT EXISTS compiled_brief_idempotency (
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
