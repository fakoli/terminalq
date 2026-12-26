-- TerminalQ consolidated privacy, services and memory schema (version 6, additive over 0001-0005).
-- Leaves 0001_initial.sql through 0005_runtime_schema.sql strictly immutable.
-- Adds monotonic privacy/revocation epochs, owner-scoped read-only service bindings,
-- explicit bot/room grants, sanitized service activity, disclosure proposals,
-- room privacy policies and promotion confirmations, four-scope memories and
-- bot suggestions, SQLite FTS5 memory retrieval index, recall audit, and
-- content-free cross-surface deletion tracking and dependency links.

-- 1. Durable monotonic policy and revocation epochs per human principal.
CREATE TABLE privacy_policy_epochs (
    owner_principal_id TEXT NOT NULL PRIMARY KEY
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    policy_version INTEGER NOT NULL DEFAULT 1
        CHECK (policy_version >= 1),
    revocation_epoch INTEGER NOT NULL DEFAULT 1
        CHECK (revocation_epoch >= 1),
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

-- 2. Owner-scoped read-only personal service bindings with opaque vault_ref handles.
-- Connecting a binding creates zero automatic bot or room grants.
CREATE TABLE service_bindings (
    binding_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(binding_id) BETWEEN 3 AND 128
            AND instr(binding_id, char(0)) = 0
            AND instr(binding_id, '_') > 1
            AND binding_id GLOB '[a-z]*'
            AND binding_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    owner_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    provider TEXT NOT NULL
        CHECK (provider IN ('portfolio', 'watchlist', 'market_data')),
    account_ref TEXT NOT NULL
        CHECK (
            length(account_ref) BETWEEN 1 AND 128
            AND instr(account_ref, char(0)) = 0
            AND account_ref GLOB '[a-z0-9]*'
            AND account_ref NOT GLOB '*[^a-z0-9_.:-]*'
        ),
    account_label TEXT NOT NULL
        CHECK (
            length(trim(account_label, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(account_label) <= 120
            AND instr(account_label, char(0)) = 0
        ),
    granted_scopes_json TEXT NOT NULL
        CHECK (
            json_valid(granted_scopes_json)
            AND json_type(granted_scopes_json) = 'array'
            AND json_array_length(granted_scopes_json) >= 1
        ),
    read_only INTEGER NOT NULL DEFAULT 1
        CHECK (read_only = 1),
    status TEXT NOT NULL DEFAULT 'connected'
        CHECK (status IN ('connected', 'expired', 'revoked', 'unavailable')),
    vault_ref TEXT NOT NULL UNIQUE
        CHECK (
            length(vault_ref) BETWEEN 5 AND 128
            AND instr(vault_ref, char(0)) = 0
            AND instr(vault_ref, '..') = 0
            AND vault_ref GLOB 'vlt_[a-z0-9]*'
            AND substr(vault_ref, 5) NOT GLOB '*[^a-z0-9._-]*'
        ),
    vault_status TEXT NOT NULL DEFAULT 'available'
        CHECK (vault_status IN ('available', 'unavailable', 'revoked')),
    processing_policy_json TEXT NOT NULL
        CHECK (
            json_valid(processing_policy_json)
            AND json_type(processing_policy_json) = 'object'
        ),
    expires_at TEXT
        CHECK (
            expires_at IS NULL
            OR (
                length(expires_at) >= 20
                AND substr(expires_at, 5, 1) = '-'
                AND substr(expires_at, 8, 1) = '-'
                AND substr(expires_at, 11, 1) = 'T'
                AND substr(expires_at, 14, 1) = ':'
                AND substr(expires_at, 17, 1) = ':'
                AND substr(expires_at, -1, 1) = 'Z'
            )
        ),
    revoked_at TEXT
        CHECK (
            revoked_at IS NULL
            OR (
                length(revoked_at) >= 20
                AND substr(revoked_at, 5, 1) = '-'
                AND substr(revoked_at, 8, 1) = '-'
                AND substr(revoked_at, 11, 1) = 'T'
                AND substr(revoked_at, 14, 1) = ':'
                AND substr(revoked_at, 17, 1) = ':'
                AND substr(revoked_at, -1, 1) = 'Z'
            )
        ),
    revocation_reason TEXT
        CHECK (revocation_reason IS NULL OR length(revocation_reason) <= 240),
    revocation_epoch INTEGER NOT NULL DEFAULT 0
        CHECK (revocation_epoch >= 0),
    policy_version INTEGER NOT NULL DEFAULT 1
        CHECK (policy_version >= 1),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    created_at TEXT NOT NULL
        CHECK (
            length(created_at) >= 20
            AND substr(created_at, 5, 1) = '-'
            AND substr(created_at, 8, 1) = '-'
            AND substr(created_at, 11, 1) = 'T'
            AND substr(created_at, 14, 1) = ':'
            AND substr(created_at, 17, 1) = ':'
            AND substr(created_at, -1, 1) = 'Z'
        ),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND substr(updated_at, 5, 1) = '-'
            AND substr(updated_at, 8, 1) = '-'
            AND substr(updated_at, 11, 1) = 'T'
            AND substr(updated_at, 14, 1) = ':'
            AND substr(updated_at, 17, 1) = ':'
            AND substr(updated_at, -1, 1) = 'Z'
        ),
    CHECK (
        (status = 'connected' AND vault_status = 'available' AND revoked_at IS NULL)
        OR (status = 'revoked' AND vault_status = 'revoked' AND revoked_at IS NOT NULL)
        OR (status = 'unavailable' AND revoked_at IS NULL)
        OR (status = 'expired' AND vault_status <> 'revoked' AND revoked_at IS NULL)
    )
);

CREATE INDEX service_bindings_owner_status_idx
ON service_bindings(owner_principal_id, status, updated_at);

CREATE INDEX service_bindings_owner_provider_idx
ON service_bindings(owner_principal_id, provider);

-- 3. Explicit per-bot grants for a ServiceBinding (never auto-created on connect).
CREATE TABLE service_binding_bot_grants (
    binding_id TEXT NOT NULL
        REFERENCES service_bindings(binding_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    bot_id TEXT NOT NULL
        CHECK (
            length(bot_id) BETWEEN 1 AND 128
            AND instr(bot_id, char(0)) = 0
            AND bot_id GLOB '[a-z]*'
            AND bot_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    granted_scopes_json TEXT NOT NULL
        CHECK (
            json_valid(granted_scopes_json)
            AND json_type(granted_scopes_json) = 'array'
            AND json_array_length(granted_scopes_json) >= 1
        ),
    granted_by_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    policy_version INTEGER NOT NULL DEFAULT 1
        CHECK (policy_version >= 1),
    created_at TEXT NOT NULL
        CHECK (
            length(created_at) >= 20
            AND substr(created_at, 5, 1) = '-'
            AND substr(created_at, 8, 1) = '-'
            AND substr(created_at, 11, 1) = 'T'
            AND substr(created_at, 14, 1) = ':'
            AND substr(created_at, 17, 1) = ':'
            AND substr(created_at, -1, 1) = 'Z'
        ),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND substr(updated_at, 5, 1) = '-'
            AND substr(updated_at, 8, 1) = '-'
            AND substr(updated_at, 11, 1) = 'T'
            AND substr(updated_at, 14, 1) = ':'
            AND substr(updated_at, 17, 1) = ':'
            AND substr(updated_at, -1, 1) = 'Z'
        ),
    PRIMARY KEY (binding_id, bot_id)
);

CREATE INDEX service_binding_bot_grants_bot_idx
ON service_binding_bot_grants(bot_id, binding_id);

-- 4. Explicit per-room grants for a ServiceBinding (never auto-created on connect).
CREATE TABLE service_binding_room_grants (
    binding_id TEXT NOT NULL
        REFERENCES service_bindings(binding_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    granted_by_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    policy_version INTEGER NOT NULL DEFAULT 1
        CHECK (policy_version >= 1),
    created_at TEXT NOT NULL
        CHECK (
            length(created_at) >= 20
            AND substr(created_at, 5, 1) = '-'
            AND substr(created_at, 8, 1) = '-'
            AND substr(created_at, 11, 1) = 'T'
            AND substr(created_at, 14, 1) = ':'
            AND substr(created_at, 17, 1) = ':'
            AND substr(created_at, -1, 1) = 'Z'
        ),
    PRIMARY KEY (binding_id, room_id)
);

CREATE INDEX service_binding_room_grants_room_idx
ON service_binding_room_grants(room_id, binding_id);

-- 5. Append-only sanitized service activity log (never stores credentials or holdings).
CREATE TABLE service_binding_activity (
    activity_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(activity_id) BETWEEN 3 AND 128
            AND instr(activity_id, char(0)) = 0
            AND instr(activity_id, '_') > 1
            AND activity_id GLOB '[a-z]*'
            AND activity_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    binding_id TEXT NOT NULL
        REFERENCES service_bindings(binding_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    actor_principal_id TEXT
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    bot_id TEXT
        CHECK (
            bot_id IS NULL
            OR (
                length(bot_id) BETWEEN 1 AND 128
                AND instr(bot_id, char(0)) = 0
                AND bot_id GLOB '[a-z]*'
                AND bot_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    room_id TEXT
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    run_id TEXT
        CHECK (
            run_id IS NULL
            OR (
                length(run_id) BETWEEN 1 AND 128
                AND instr(run_id, char(0)) = 0
                AND run_id GLOB '[a-z]*'
                AND run_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    outcome TEXT NOT NULL
        CHECK (outcome IN ('allowed', 'denied', 'revoked', 'unavailable')),
    summary TEXT NOT NULL
        CHECK (
            length(trim(summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(summary) <= 240
            AND instr(summary, char(0)) = 0
        ),
    policy_version INTEGER NOT NULL
        CHECK (policy_version >= 1),
    occurred_at TEXT NOT NULL
        CHECK (
            length(occurred_at) >= 20
            AND substr(occurred_at, 5, 1) = '-'
            AND substr(occurred_at, 8, 1) = '-'
            AND substr(occurred_at, 11, 1) = 'T'
            AND substr(occurred_at, 14, 1) = ':'
            AND substr(occurred_at, 17, 1) = ':'
            AND substr(occurred_at, -1, 1) = 'Z'
        )
);

CREATE INDEX service_binding_activity_binding_occurred_idx
ON service_binding_activity(binding_id, occurred_at DESC, activity_id DESC);

-- 6. Explicit content- and audience-bound disclosure proposals (separate from read access).
CREATE TABLE disclosure_proposals (
    disclosure_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(disclosure_id) BETWEEN 3 AND 128
            AND instr(disclosure_id, char(0)) = 0
            AND instr(disclosure_id, '_') > 1
            AND disclosure_id GLOB '[a-z]*'
            AND disclosure_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    owner_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    requester_bot_id TEXT NOT NULL
        CHECK (
            length(requester_bot_id) BETWEEN 1 AND 128
            AND instr(requester_bot_id, char(0)) = 0
            AND requester_bot_id GLOB '[a-z]*'
            AND requester_bot_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    requester_display_name TEXT NOT NULL
        CHECK (
            length(trim(requester_display_name, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(requester_display_name) <= 120
        ),
    initiating_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    source_binding_id TEXT
        REFERENCES service_bindings(binding_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    source_run_id TEXT NOT NULL
        CHECK (
            length(source_run_id) BETWEEN 1 AND 128
            AND instr(source_run_id, char(0)) = 0
            AND source_run_id GLOB '[a-z]*'
            AND source_run_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    destination_room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    audience_scope TEXT NOT NULL
        CHECK (audience_scope IN ('owner_only', 'room_members', 'room_all_participants')),
    proposed_summary TEXT NOT NULL
        CHECK (
            length(trim(proposed_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(proposed_summary) <= 4000
        ),
    content_sha256 TEXT NOT NULL
        CHECK (
            length(content_sha256) = 64
            AND content_sha256 NOT GLOB '*[^0-9a-f]*'
        ),
    non_recallable_notice TEXT NOT NULL
        CHECK (
            length(trim(non_recallable_notice, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(non_recallable_notice) <= 300
        ),
    processing_destination_json TEXT NOT NULL
        CHECK (
            json_valid(processing_destination_json)
            AND json_type(processing_destination_json) = 'object'
        ),
    policy_version INTEGER NOT NULL DEFAULT 1
        CHECK (policy_version >= 1),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'approved', 'denied', 'expired', 'invalidated')),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    expires_at TEXT NOT NULL
        CHECK (
            length(expires_at) >= 20
            AND substr(expires_at, 5, 1) = '-'
            AND substr(expires_at, 8, 1) = '-'
            AND substr(expires_at, 11, 1) = 'T'
            AND substr(expires_at, 14, 1) = ':'
            AND substr(expires_at, 17, 1) = ':'
            AND substr(expires_at, -1, 1) = 'Z'
        ),
    decider_principal_id TEXT
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    decision TEXT
        CHECK (decision IS NULL OR decision IN ('approve_once', 'deny')),
    decision_policy_version INTEGER
        CHECK (decision_policy_version IS NULL OR decision_policy_version >= 1),
    non_recallable_acknowledged INTEGER NOT NULL DEFAULT 0
        CHECK (non_recallable_acknowledged IN (0, 1)),
    decision_note TEXT
        CHECK (decision_note IS NULL OR length(decision_note) <= 240),
    decided_at TEXT
        CHECK (
            decided_at IS NULL
            OR (
                length(decided_at) >= 20
                AND substr(decided_at, 5, 1) = '-'
                AND substr(decided_at, 8, 1) = '-'
                AND substr(decided_at, 11, 1) = 'T'
                AND substr(decided_at, 14, 1) = ':'
                AND substr(decided_at, 17, 1) = ':'
                AND substr(decided_at, -1, 1) = 'Z'
            )
        ),
    published_contribution_id TEXT
        CHECK (
            published_contribution_id IS NULL
            OR (
                length(published_contribution_id) BETWEEN 1 AND 128
                AND instr(published_contribution_id, char(0)) = 0
                AND published_contribution_id GLOB '[a-z]*'
                AND published_contribution_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    invalidation_reason TEXT
        CHECK (invalidation_reason IS NULL OR length(invalidation_reason) <= 200),
    created_at TEXT NOT NULL
        CHECK (
            length(created_at) >= 20
            AND substr(created_at, 5, 1) = '-'
            AND substr(created_at, 8, 1) = '-'
            AND substr(created_at, 11, 1) = 'T'
            AND substr(created_at, 14, 1) = ':'
            AND substr(created_at, 17, 1) = ':'
            AND substr(created_at, -1, 1) = 'Z'
        ),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND substr(updated_at, 5, 1) = '-'
            AND substr(updated_at, 8, 1) = '-'
            AND substr(updated_at, 11, 1) = 'T'
            AND substr(updated_at, 14, 1) = ':'
            AND substr(updated_at, 17, 1) = ':'
            AND substr(updated_at, -1, 1) = 'Z'
        ),
    CHECK (
        (status = 'pending' AND decision IS NULL AND decider_principal_id IS NULL AND decided_at IS NULL)
        OR (status = 'approved' AND decision = 'approve_once' AND decider_principal_id IS NOT NULL AND non_recallable_acknowledged = 1 AND decided_at IS NOT NULL)
        OR (status = 'denied' AND decision = 'deny' AND decider_principal_id IS NOT NULL AND decided_at IS NOT NULL)
        OR (status IN ('expired', 'invalidated'))
    )
);

CREATE INDEX disclosure_proposals_owner_status_idx
ON disclosure_proposals(owner_principal_id, status, updated_at DESC);

CREATE INDEX disclosure_proposals_room_status_idx
ON disclosure_proposals(destination_room_id, status);

CREATE INDEX disclosure_proposals_binding_status_idx
ON disclosure_proposals(source_binding_id, status)
WHERE source_binding_id IS NOT NULL;

-- 7. Room privacy policies covering memory capture/recall, read-only services and local processing.
CREATE TABLE room_privacy_policies (
    room_id TEXT NOT NULL PRIMARY KEY
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    policy_version INTEGER NOT NULL DEFAULT 1
        CHECK (policy_version >= 1),
    memory_capture_mode TEXT NOT NULL DEFAULT 'explicit_only'
        CHECK (memory_capture_mode IN ('disabled', 'explicit_only', 'suggest_only')),
    memory_recall_enabled INTEGER NOT NULL DEFAULT 1
        CHECK (memory_recall_enabled IN (0, 1)),
    allow_service_invocations INTEGER NOT NULL DEFAULT 0
        CHECK (allow_service_invocations IN (0, 1)),
    allowed_service_providers_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(allowed_service_providers_json)
            AND json_type(allowed_service_providers_json) = 'array'
        ),
    default_disclosure_requires_approval INTEGER NOT NULL DEFAULT 1
        CHECK (default_disclosure_requires_approval = 1),
    local_only_processing INTEGER NOT NULL DEFAULT 1
        CHECK (local_only_processing IN (0, 1)),
    paid_ai_disabled_in_v1 INTEGER NOT NULL DEFAULT 1
        CHECK (paid_ai_disabled_in_v1 = 1),
    temporary_survival_notice TEXT
        CHECK (
            temporary_survival_notice IS NULL
            OR (
                length(trim(temporary_survival_notice, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
                AND length(temporary_survival_notice) <= 300
            )
        ),
    updated_by_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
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

-- 8. Explicit privacy confirmations recorded during temporary-room promotion.
CREATE TABLE room_promotion_confirmations (
    promotion_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(promotion_id) BETWEEN 3 AND 128
            AND instr(promotion_id, char(0)) = 0
            AND instr(promotion_id, '_') > 1
            AND promotion_id GLOB '[a-z]*'
            AND promotion_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    confirmed_by_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    retained_content_ids_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(retained_content_ids_json)
            AND json_type(retained_content_ids_json) = 'array'
        ),
    retained_memory_scope TEXT
        CHECK (
            retained_memory_scope IS NULL
            OR retained_memory_scope IN ('user_private', 'user_bot', 'room_shared', 'room_bot')
        ),
    audience_scope TEXT NOT NULL
        CHECK (audience_scope IN ('owner_only', 'room_members', 'room_all_participants')),
    retention_policy TEXT NOT NULL
        CHECK (retention_policy IN ('room_lifetime', 'memory_until_forgotten', 'days_90', 'custom_expiry')),
    policy_version INTEGER NOT NULL DEFAULT 1
        CHECK (policy_version >= 1),
    confirmed_at TEXT NOT NULL
        CHECK (
            length(confirmed_at) >= 20
            AND substr(confirmed_at, 5, 1) = '-'
            AND substr(confirmed_at, 8, 1) = '-'
            AND substr(confirmed_at, 11, 1) = 'T'
            AND substr(confirmed_at, 14, 1) = ':'
            AND substr(confirmed_at, 17, 1) = ':'
            AND substr(confirmed_at, -1, 1) = 'Z'
        )
);

CREATE INDEX room_promotion_confirmations_room_idx
ON room_promotion_confirmations(room_id, confirmed_at DESC);

-- 9. Four-scope persistent memory items with provenance, confirmation status and supersession lineage.
CREATE TABLE memories (
    memory_rowid INTEGER PRIMARY KEY,
    memory_id TEXT NOT NULL UNIQUE
        CHECK (
            length(memory_id) BETWEEN 3 AND 128
            AND instr(memory_id, char(0)) = 0
            AND instr(memory_id, '_') > 1
            AND memory_id GLOB '[a-z]*'
            AND memory_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    owner_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    subject TEXT NOT NULL
        CHECK (
            length(trim(subject, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(subject) <= 200
        ),
    content TEXT NOT NULL
        CHECK (
            length(trim(content, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(content) <= 4000
        ),
    scope TEXT NOT NULL
        CHECK (scope IN ('user_private', 'user_bot', 'room_shared', 'room_bot')),
    visibility TEXT NOT NULL
        CHECK (visibility IN ('owner_private', 'room_shared', 'restricted', 'deleted')),
    author_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    origin_evidence_ref TEXT
        CHECK (
            origin_evidence_ref IS NULL
            OR (
                length(origin_evidence_ref) BETWEEN 1 AND 128
                AND instr(origin_evidence_ref, char(0)) = 0
                AND origin_evidence_ref GLOB '[a-z]*'
                AND origin_evidence_ref NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    capture_method TEXT NOT NULL
        CHECK (capture_method IN ('explicit_user_save', 'accepted_bot_suggestion', 'user_correction', 'bot_inferred')),
    confidence REAL NOT NULL
        CHECK (confidence >= 0.0 AND confidence <= 1.0),
    confirmation_status TEXT NOT NULL
        CHECK (confirmation_status IN ('confirmed', 'inferred')),
    status TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'superseded', 'excluded', 'forgetting', 'forgotten')),
    excluded_from_recall INTEGER NOT NULL DEFAULT 0
        CHECK (excluded_from_recall IN (0, 1)),
    version INTEGER NOT NULL DEFAULT 1
        CHECK (version >= 1),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    policy_version INTEGER NOT NULL DEFAULT 1
        CHECK (policy_version >= 1),
    supersedes_memory_id TEXT
        REFERENCES memories(memory_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    superseded_by_memory_id TEXT
        REFERENCES memories(memory_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    room_id TEXT
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    bot_id TEXT
        CHECK (
            bot_id IS NULL
            OR (
                length(bot_id) BETWEEN 1 AND 128
                AND instr(bot_id, char(0)) = 0
                AND bot_id GLOB '[a-z]*'
                AND bot_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    recall_count INTEGER NOT NULL DEFAULT 0
        CHECK (recall_count >= 0),
    expires_at TEXT
        CHECK (
            expires_at IS NULL
            OR (
                length(expires_at) >= 20
                AND substr(expires_at, 5, 1) = '-'
                AND substr(expires_at, 8, 1) = '-'
                AND substr(expires_at, 11, 1) = 'T'
                AND substr(expires_at, 14, 1) = ':'
                AND substr(expires_at, 17, 1) = ':'
                AND substr(expires_at, -1, 1) = 'Z'
            )
        ),
    created_at TEXT NOT NULL
        CHECK (
            length(created_at) >= 20
            AND substr(created_at, 5, 1) = '-'
            AND substr(created_at, 8, 1) = '-'
            AND substr(created_at, 11, 1) = 'T'
            AND substr(created_at, 14, 1) = ':'
            AND substr(created_at, 17, 1) = ':'
            AND substr(created_at, -1, 1) = 'Z'
        ),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND substr(updated_at, 5, 1) = '-'
            AND substr(updated_at, 8, 1) = '-'
            AND substr(updated_at, 11, 1) = 'T'
            AND substr(updated_at, 14, 1) = ':'
            AND substr(updated_at, 17, 1) = ':'
            AND substr(updated_at, -1, 1) = 'Z'
        ),
    updated_by_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    CHECK (
        (scope = 'user_private' AND room_id IS NULL AND bot_id IS NULL)
        OR (scope = 'user_bot' AND room_id IS NULL AND bot_id IS NOT NULL)
        OR (scope = 'room_shared' AND room_id IS NOT NULL AND bot_id IS NULL)
        OR (scope = 'room_bot' AND room_id IS NOT NULL AND bot_id IS NOT NULL)
    ),
    CHECK (supersedes_memory_id IS NULL OR supersedes_memory_id <> memory_id),
    CHECK (superseded_by_memory_id IS NULL OR superseded_by_memory_id <> memory_id)
);

CREATE INDEX memories_owner_scope_status_idx
ON memories(owner_principal_id, scope, status, excluded_from_recall);

CREATE INDEX memories_room_scope_status_idx
ON memories(room_id, scope, status)
WHERE room_id IS NOT NULL;

CREATE INDEX memories_bot_scope_status_idx
ON memories(bot_id, scope, status)
WHERE bot_id IS NOT NULL;

CREATE INDEX memories_supersedes_idx
ON memories(supersedes_memory_id)
WHERE supersedes_memory_id IS NOT NULL;

CREATE INDEX memories_expires_idx
ON memories(expires_at)
WHERE expires_at IS NOT NULL;

-- 10. SQLite FTS5 external-content index for authorized-before-ranking memory retrieval.
CREATE VIRTUAL TABLE memories_fts USING fts5(
    subject,
    content,
    content='memories',
    content_rowid='memory_rowid',
    tokenize='unicode61'
);

-- 11. Bot-proposed "Remember this?" memory suggestions awaiting explicit owner decision.
CREATE TABLE memory_suggestions (
    suggestion_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(suggestion_id) BETWEEN 3 AND 128
            AND instr(suggestion_id, char(0)) = 0
            AND instr(suggestion_id, '_') > 1
            AND suggestion_id GLOB '[a-z]*'
            AND suggestion_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    owner_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    proposing_bot_id TEXT NOT NULL
        CHECK (
            length(proposing_bot_id) BETWEEN 1 AND 128
            AND instr(proposing_bot_id, char(0)) = 0
            AND proposing_bot_id GLOB '[a-z]*'
            AND proposing_bot_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    proposing_bot_display_name TEXT NOT NULL
        CHECK (
            length(trim(proposing_bot_display_name, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(proposing_bot_display_name) <= 120
        ),
    room_id TEXT
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    source_run_id TEXT NOT NULL
        CHECK (
            length(source_run_id) BETWEEN 1 AND 128
            AND instr(source_run_id, char(0)) = 0
            AND source_run_id GLOB '[a-z]*'
            AND source_run_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    origin_evidence_ref TEXT
        CHECK (
            origin_evidence_ref IS NULL
            OR (
                length(origin_evidence_ref) BETWEEN 1 AND 128
                AND instr(origin_evidence_ref, char(0)) = 0
                AND origin_evidence_ref GLOB '[a-z]*'
                AND origin_evidence_ref NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    proposed_subject TEXT NOT NULL
        CHECK (
            length(trim(proposed_subject, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(proposed_subject) <= 200
        ),
    proposed_content TEXT NOT NULL
        CHECK (
            length(trim(proposed_content, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(proposed_content) <= 4000
        ),
    proposed_scope TEXT NOT NULL
        CHECK (proposed_scope IN ('user_private', 'user_bot', 'room_shared', 'room_bot')),
    confidence REAL NOT NULL
        CHECK (confidence >= 0.0 AND confidence <= 1.0),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'accepted', 'dismissed', 'expired')),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    created_memory_id TEXT
        REFERENCES memories(memory_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    decided_by_principal_id TEXT
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    expires_at TEXT
        CHECK (
            expires_at IS NULL
            OR (
                length(expires_at) >= 20
                AND substr(expires_at, 5, 1) = '-'
                AND substr(expires_at, 8, 1) = '-'
                AND substr(expires_at, 11, 1) = 'T'
                AND substr(expires_at, 14, 1) = ':'
                AND substr(expires_at, 17, 1) = ':'
                AND substr(expires_at, -1, 1) = 'Z'
            )
        ),
    created_at TEXT NOT NULL
        CHECK (
            length(created_at) >= 20
            AND substr(created_at, 5, 1) = '-'
            AND substr(created_at, 8, 1) = '-'
            AND substr(created_at, 11, 1) = 'T'
            AND substr(created_at, 14, 1) = ':'
            AND substr(created_at, 17, 1) = ':'
            AND substr(created_at, -1, 1) = 'Z'
        ),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND substr(updated_at, 5, 1) = '-'
            AND substr(updated_at, 8, 1) = '-'
            AND substr(updated_at, 11, 1) = 'T'
            AND substr(updated_at, 14, 1) = ':'
            AND substr(updated_at, 17, 1) = ':'
            AND substr(updated_at, -1, 1) = 'Z'
        ),
    CHECK (
        (status = 'pending' AND decided_by_principal_id IS NULL AND created_memory_id IS NULL)
        OR (status = 'accepted' AND decided_by_principal_id IS NOT NULL AND created_memory_id IS NOT NULL)
        OR (status = 'dismissed' AND decided_by_principal_id IS NOT NULL AND created_memory_id IS NULL)
        OR (status = 'expired' AND created_memory_id IS NULL)
    )
);

CREATE INDEX memory_suggestions_owner_status_idx
ON memory_suggestions(owner_principal_id, status, updated_at DESC);

-- 12. Append-only memory recall audit log (content-free identifiers and authorization outcome).
CREATE TABLE memory_recall_audit (
    recall_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(recall_id) BETWEEN 3 AND 128
            AND instr(recall_id, char(0)) = 0
            AND instr(recall_id, '_') > 1
            AND recall_id GLOB '[a-z]*'
            AND recall_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    memory_id TEXT NOT NULL
        CHECK (
            length(memory_id) BETWEEN 3 AND 128
            AND instr(memory_id, char(0)) = 0
            AND instr(memory_id, '_') > 1
            AND memory_id GLOB '[a-z]*'
            AND memory_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    owner_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    memory_version INTEGER NOT NULL
        CHECK (memory_version >= 1),
    consuming_bot_id TEXT
        CHECK (
            consuming_bot_id IS NULL
            OR (
                length(consuming_bot_id) BETWEEN 1 AND 128
                AND instr(consuming_bot_id, char(0)) = 0
                AND consuming_bot_id GLOB '[a-z]*'
                AND consuming_bot_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    execution_id TEXT
        CHECK (
            execution_id IS NULL
            OR (
                length(execution_id) BETWEEN 1 AND 128
                AND instr(execution_id, char(0)) = 0
                AND execution_id GLOB '[a-z]*'
                AND execution_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    room_id TEXT
        CHECK (
            room_id IS NULL
            OR (
                length(room_id) BETWEEN 1 AND 128
                AND instr(room_id, char(0)) = 0
                AND room_id GLOB '[a-z]*'
                AND room_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    authorization_outcome TEXT NOT NULL
        CHECK (authorization_outcome IN ('allowed', 'denied')),
    policy_version INTEGER NOT NULL
        CHECK (policy_version >= 1),
    recalled_at TEXT NOT NULL
        CHECK (
            length(recalled_at) >= 20
            AND substr(recalled_at, 5, 1) = '-'
            AND substr(recalled_at, 8, 1) = '-'
            AND substr(recalled_at, 11, 1) = 'T'
            AND substr(recalled_at, 14, 1) = ':'
            AND substr(recalled_at, 17, 1) = ':'
            AND substr(recalled_at, -1, 1) = 'Z'
        )
);

CREATE INDEX memory_recall_audit_memory_idx
ON memory_recall_audit(memory_id, recalled_at DESC);

CREATE INDEX memory_recall_audit_owner_idx
ON memory_recall_audit(owner_principal_id, recalled_at DESC);

-- 13. Content-free cross-surface deletion tracking jobs keyed by SHA-256 target digest.
CREATE TABLE deletion_jobs (
    deletion_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(deletion_id) BETWEEN 3 AND 128
            AND instr(deletion_id, char(0)) = 0
            AND instr(deletion_id, '_') > 1
            AND deletion_id GLOB '[a-z]*'
            AND deletion_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    owner_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    target_kind TEXT NOT NULL
        CHECK (target_kind IN ('saved_memory', 'temporary_room', 'service_binding', 'derived_artifact')),
    target_id_digest TEXT NOT NULL
        CHECK (
            length(target_id_digest) = 64
            AND target_id_digest NOT GLOB '*[^0-9a-f]*'
        ),
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'in_progress', 'completed', 'failed')),
    immediately_unavailable INTEGER NOT NULL DEFAULT 1
        CHECK (immediately_unavailable = 1),
    conversation_history_unaffected INTEGER NOT NULL DEFAULT 1
        CHECK (conversation_history_unaffected IN (0, 1)),
    purge_target_seconds INTEGER NOT NULL DEFAULT 3600
        CHECK (purge_target_seconds BETWEEN 1 AND 3600),
    backup_retention_days INTEGER NOT NULL DEFAULT 14
        CHECK (backup_retention_days >= 1),
    backup_retention_notice TEXT NOT NULL
        CHECK (
            length(trim(backup_retention_notice, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(backup_retention_notice) <= 300
        ),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    requested_at TEXT NOT NULL
        CHECK (
            length(requested_at) >= 20
            AND substr(requested_at, 5, 1) = '-'
            AND substr(requested_at, 8, 1) = '-'
            AND substr(requested_at, 11, 1) = 'T'
            AND substr(requested_at, 14, 1) = ':'
            AND substr(requested_at, 17, 1) = ':'
            AND substr(requested_at, -1, 1) = 'Z'
        ),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND substr(updated_at, 5, 1) = '-'
            AND substr(updated_at, 8, 1) = '-'
            AND substr(updated_at, 11, 1) = 'T'
            AND substr(updated_at, 14, 1) = ':'
            AND substr(updated_at, 17, 1) = ':'
            AND substr(updated_at, -1, 1) = 'Z'
        ),
    completed_at TEXT
        CHECK (
            completed_at IS NULL
            OR (
                length(completed_at) >= 20
                AND substr(completed_at, 5, 1) = '-'
                AND substr(completed_at, 8, 1) = '-'
                AND substr(completed_at, 11, 1) = 'T'
                AND substr(completed_at, 14, 1) = ':'
                AND substr(completed_at, 17, 1) = ':'
                AND substr(completed_at, -1, 1) = 'Z'
            )
        ),
    CHECK (
        (status = 'completed' AND completed_at IS NOT NULL)
        OR (status <> 'completed' AND completed_at IS NULL)
    )
);

CREATE INDEX deletion_jobs_owner_status_idx
ON deletion_jobs(owner_principal_id, status, requested_at DESC);

CREATE INDEX deletion_jobs_digest_idx
ON deletion_jobs(target_kind, target_id_digest);

-- 14. Per-surface purge progress for each tracked deletion job.
CREATE TABLE deletion_surface_progress (
    deletion_id TEXT NOT NULL
        REFERENCES deletion_jobs(deletion_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    surface TEXT NOT NULL
        CHECK (surface IN (
            'primary_store',
            'fts5_index',
            'embeddings',
            'summaries',
            'caches',
            'derived_artifacts',
            'replay_payloads'
        )),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'purged', 'not_applicable', 'failed')),
    updated_at TEXT NOT NULL
        CHECK (
            length(updated_at) >= 20
            AND substr(updated_at, 5, 1) = '-'
            AND substr(updated_at, 8, 1) = '-'
            AND substr(updated_at, 11, 1) = 'T'
            AND substr(updated_at, 14, 1) = ':'
            AND substr(updated_at, 17, 1) = ':'
            AND substr(updated_at, -1, 1) = 'Z'
        ),
    PRIMARY KEY (deletion_id, surface)
);

CREATE INDEX deletion_surface_progress_pending_idx
ON deletion_surface_progress(status, deletion_id);

-- 15. Content-free source-to-derivative dependency graph for resumable cross-surface purge.
CREATE TABLE deletion_dependency_links (
    source_kind TEXT NOT NULL
        CHECK (source_kind IN ('saved_memory', 'temporary_room', 'service_binding', 'derived_artifact')),
    source_id_digest TEXT NOT NULL
        CHECK (
            length(source_id_digest) = 64
            AND source_id_digest NOT GLOB '*[^0-9a-f]*'
        ),
    derivative_surface TEXT NOT NULL
        CHECK (derivative_surface IN (
            'primary_store',
            'fts5_index',
            'embeddings',
            'summaries',
            'caches',
            'derived_artifacts',
            'replay_payloads'
        )),
    derivative_ref TEXT NOT NULL
        CHECK (
            length(trim(derivative_ref, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(derivative_ref) <= 200
            AND instr(derivative_ref, char(0)) = 0
        ),
    created_at TEXT NOT NULL
        CHECK (
            length(created_at) >= 20
            AND substr(created_at, 5, 1) = '-'
            AND substr(created_at, 8, 1) = '-'
            AND substr(created_at, 11, 1) = 'T'
            AND substr(created_at, 14, 1) = ':'
            AND substr(created_at, 17, 1) = ':'
            AND substr(created_at, -1, 1) = 'Z'
        ),
    PRIMARY KEY (source_kind, source_id_digest, derivative_surface, derivative_ref)
);

CREATE INDEX deletion_dependency_links_source_idx
ON deletion_dependency_links(source_kind, source_id_digest);

-- Backfill default privacy policies for any existing rooms during upgrade.
INSERT OR IGNORE INTO room_privacy_policies (
    room_id,
    policy_version,
    memory_capture_mode,
    memory_recall_enabled,
    allow_service_invocations,
    allowed_service_providers_json,
    default_disclosure_requires_approval,
    local_only_processing,
    paid_ai_disabled_in_v1,
    updated_by_principal_id,
    updated_at
)
SELECT
    r.id,
    1,
    CASE WHEN COALESCE(rs.room_kind, 'persistent') = 'temporary' THEN 'disabled' ELSE 'explicit_only' END,
    1,
    0,
    '[]',
    1,
    1,
    1,
    r.owner_principal_id,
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
FROM rooms AS r
LEFT JOIN room_settings AS rs ON rs.room_id = r.id;

-- =============================================================================
-- Triggers enforcing ownership, read-only scopes, credential isolation,
-- non-upgrade/non-promotion, FTS5 sync and append-only audit invariants.
-- =============================================================================

-- Privacy policy epochs: human owner only, strictly monotonic, never deleted or replaced.
CREATE TRIGGER privacy_policy_epochs_owner_is_human_insert
BEFORE INSERT ON privacy_policy_epochs
WHEN (SELECT kind FROM principals WHERE id = NEW.owner_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'privacy policy epochs require a human owner principal');
END;

CREATE TRIGGER privacy_policy_epochs_monotonic_update
BEFORE UPDATE ON privacy_policy_epochs
WHEN NEW.owner_principal_id IS NOT OLD.owner_principal_id
    OR NEW.policy_version < OLD.policy_version
    OR NEW.revocation_epoch < OLD.revocation_epoch
BEGIN
    SELECT RAISE(ABORT, 'privacy policy and revocation epochs must be monotonic');
END;

CREATE TRIGGER privacy_policy_epochs_no_delete
BEFORE DELETE ON privacy_policy_epochs
BEGIN
    SELECT RAISE(ABORT, 'privacy policy epochs cannot be deleted');
END;

CREATE TRIGGER privacy_policy_epochs_no_replace_insert
BEFORE INSERT ON privacy_policy_epochs
WHEN EXISTS (
    SELECT 1 FROM privacy_policy_epochs WHERE owner_principal_id = NEW.owner_principal_id
)
BEGIN
    SELECT RAISE(ABORT, 'privacy policy epochs cannot be overwritten via INSERT OR REPLACE');
END;

-- Service bindings: human owner only, strict read-only provider-matched scopes,
-- credential-safe opaque handles/labels, immutable identity and monotonic revisions.
CREATE TRIGGER service_bindings_validate_insert
BEFORE INSERT ON service_bindings
WHEN (SELECT kind FROM principals WHERE id = NEW.owner_principal_id) IS NOT 'human'
    OR EXISTS (
        SELECT 1
        FROM json_each(NEW.granted_scopes_json)
        WHERE type <> 'text'
            OR (
                NEW.provider = 'portfolio'
                AND value NOT IN ('portfolio:read', 'portfolio:positions:read', 'portfolio:balances:read')
            )
            OR (NEW.provider = 'watchlist' AND value <> 'watchlist:read')
            OR (NEW.provider = 'market_data' AND value <> 'market_data:read')
    )
    OR (SELECT COUNT(*) FROM json_each(NEW.granted_scopes_json))
        <> (SELECT COUNT(DISTINCT value) FROM json_each(NEW.granted_scopes_json))
    OR instr(lower(NEW.vault_ref), 'secret') > 0
    OR instr(lower(NEW.vault_ref), 'token') > 0
    OR instr(lower(NEW.vault_ref), 'password') > 0
    OR instr(lower(NEW.vault_ref), 'apikey') > 0
    OR instr(lower(NEW.vault_ref), 'api_key') > 0
    OR instr(lower(NEW.vault_ref), 'bearer') > 0
    OR instr(lower(NEW.vault_ref), 'cookie') > 0
    OR instr(lower(NEW.vault_ref), 'jwt') > 0
    OR instr(lower(NEW.vault_ref), 'credential') > 0
    OR instr(lower(NEW.vault_ref), 'authorization:') > 0
    OR instr(lower(NEW.vault_ref), 'authorization=') > 0
    OR instr(lower(NEW.vault_ref), 'tq_session') > 0
    OR instr(lower(NEW.account_ref), 'secret') > 0
    OR instr(lower(NEW.account_ref), 'token') > 0
    OR instr(lower(NEW.account_ref), 'password') > 0
    OR instr(lower(NEW.account_ref), 'apikey') > 0
    OR instr(lower(NEW.account_ref), 'api_key') > 0
    OR instr(lower(NEW.account_ref), 'bearer') > 0
    OR instr(lower(NEW.account_ref), 'cookie') > 0
    OR instr(lower(NEW.account_ref), 'jwt') > 0
    OR instr(lower(NEW.account_ref), 'credential') > 0
    OR instr(lower(NEW.account_ref), 'authorization:') > 0
    OR instr(lower(NEW.account_ref), 'authorization=') > 0
    OR instr(lower(NEW.account_ref), 'tq_session') > 0
    OR instr(lower(NEW.account_label), 'secret') > 0
    OR instr(lower(NEW.account_label), 'token') > 0
    OR instr(lower(NEW.account_label), 'password') > 0
    OR instr(lower(NEW.account_label), 'apikey') > 0
    OR instr(lower(NEW.account_label), 'api_key') > 0
    OR instr(lower(NEW.account_label), 'bearer') > 0
    OR instr(lower(NEW.account_label), 'cookie') > 0
    OR instr(lower(NEW.account_label), 'jwt') > 0
    OR instr(lower(NEW.account_label), 'credential') > 0
    OR instr(lower(NEW.account_label), 'authorization:') > 0
    OR instr(lower(NEW.account_label), 'authorization=') > 0
    OR instr(lower(NEW.account_label), 'tq_session') > 0
BEGIN
    SELECT RAISE(ABORT, 'service bindings require human owner, provider-matched read-only scopes and credential-free handles');
END;

CREATE TRIGGER service_bindings_immutable_and_monotonic_update
BEFORE UPDATE ON service_bindings
WHEN NEW.binding_id IS NOT OLD.binding_id
    OR NEW.owner_principal_id IS NOT OLD.owner_principal_id
    OR NEW.provider IS NOT OLD.provider
    OR NEW.account_ref IS NOT OLD.account_ref
    OR NEW.vault_ref IS NOT OLD.vault_ref
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.revision < OLD.revision
    OR NEW.policy_version < OLD.policy_version
    OR NEW.revocation_epoch < OLD.revocation_epoch
    OR (
        OLD.status = 'revoked'
        AND (
            NEW.status IS NOT 'revoked'
            OR NEW.vault_status IS NOT 'revoked'
            OR NEW.revoked_at IS NOT OLD.revoked_at
            OR NEW.granted_scopes_json IS NOT OLD.granted_scopes_json
            OR NEW.account_label IS NOT OLD.account_label
            OR NEW.processing_policy_json IS NOT OLD.processing_policy_json
            OR NEW.expires_at IS NOT OLD.expires_at
            OR NEW.revocation_reason IS NOT OLD.revocation_reason
        )
    )
    OR EXISTS (
        SELECT 1
        FROM json_each(NEW.granted_scopes_json)
        WHERE type <> 'text'
            OR (
                NEW.provider = 'portfolio'
                AND value NOT IN ('portfolio:read', 'portfolio:positions:read', 'portfolio:balances:read')
            )
            OR (NEW.provider = 'watchlist' AND value <> 'watchlist:read')
            OR (NEW.provider = 'market_data' AND value <> 'market_data:read')
    )
    OR (SELECT COUNT(*) FROM json_each(NEW.granted_scopes_json))
        <> (SELECT COUNT(DISTINCT value) FROM json_each(NEW.granted_scopes_json))
    OR instr(lower(NEW.account_label), 'secret') > 0
    OR instr(lower(NEW.account_label), 'token') > 0
    OR instr(lower(NEW.account_label), 'password') > 0
    OR instr(lower(NEW.account_label), 'apikey') > 0
    OR instr(lower(NEW.account_label), 'api_key') > 0
    OR instr(lower(NEW.account_label), 'bearer') > 0
    OR instr(lower(NEW.account_label), 'cookie') > 0
    OR instr(lower(NEW.account_label), 'jwt') > 0
    OR instr(lower(NEW.account_label), 'credential') > 0
    OR instr(lower(NEW.account_label), 'authorization:') > 0
    OR instr(lower(NEW.account_label), 'authorization=') > 0
    OR instr(lower(NEW.account_label), 'tq_session') > 0
BEGIN
    SELECT RAISE(ABORT, 'service binding identity is immutable, scopes must remain read-only, revisions monotonic and revocation irreversible');
END;

CREATE TRIGGER service_bindings_no_replace_insert
BEFORE INSERT ON service_bindings
WHEN EXISTS (
    SELECT 1 FROM service_bindings
    WHERE binding_id = NEW.binding_id OR vault_ref = NEW.vault_ref
)
BEGIN
    SELECT RAISE(ABORT, 'service bindings cannot be overwritten via INSERT OR REPLACE');
END;

-- Explicit bot grants: only the human binding owner may grant, never on a revoked binding,
-- and granted scopes must be a strict subset of the parent binding's granted scopes.
CREATE TRIGGER service_binding_bot_grants_owner_and_scopes_insert
BEFORE INSERT ON service_binding_bot_grants
WHEN (SELECT kind FROM principals WHERE id = NEW.granted_by_principal_id) IS NOT 'human'
    OR NEW.granted_by_principal_id IS NOT (
        SELECT owner_principal_id FROM service_bindings WHERE binding_id = NEW.binding_id
    )
    OR (SELECT status FROM service_bindings WHERE binding_id = NEW.binding_id) = 'revoked'
    OR EXISTS (
        SELECT 1
        FROM json_each(NEW.granted_scopes_json) AS g
        WHERE g.type <> 'text'
            OR NOT EXISTS (
                SELECT 1
                FROM json_each((SELECT granted_scopes_json FROM service_bindings WHERE binding_id = NEW.binding_id)) AS b
                WHERE b.value = g.value
            )
    )
    OR (SELECT COUNT(*) FROM json_each(NEW.granted_scopes_json))
        <> (SELECT COUNT(DISTINCT value) FROM json_each(NEW.granted_scopes_json))
BEGIN
    SELECT RAISE(ABORT, 'service binding bot grants require human owner authorization and scopes within the parent binding');
END;

CREATE TRIGGER service_binding_bot_grants_owner_and_scopes_update
BEFORE UPDATE ON service_binding_bot_grants
WHEN NEW.binding_id IS NOT OLD.binding_id
    OR NEW.bot_id IS NOT OLD.bot_id
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.policy_version < OLD.policy_version
    OR (SELECT kind FROM principals WHERE id = NEW.granted_by_principal_id) IS NOT 'human'
    OR NEW.granted_by_principal_id IS NOT (
        SELECT owner_principal_id FROM service_bindings WHERE binding_id = NEW.binding_id
    )
    OR (SELECT status FROM service_bindings WHERE binding_id = NEW.binding_id) = 'revoked'
    OR EXISTS (
        SELECT 1
        FROM json_each(NEW.granted_scopes_json) AS g
        WHERE g.type <> 'text'
            OR NOT EXISTS (
                SELECT 1
                FROM json_each((SELECT granted_scopes_json FROM service_bindings WHERE binding_id = NEW.binding_id)) AS b
                WHERE b.value = g.value
            )
    )
    OR (SELECT COUNT(*) FROM json_each(NEW.granted_scopes_json))
        <> (SELECT COUNT(DISTINCT value) FROM json_each(NEW.granted_scopes_json))
BEGIN
    SELECT RAISE(ABORT, 'service binding bot grant updates require human owner authorization, monotonic policy version and scopes within the parent binding');
END;

CREATE TRIGGER service_binding_bot_grants_no_replace_insert
BEFORE INSERT ON service_binding_bot_grants
WHEN EXISTS (
    SELECT 1 FROM service_binding_bot_grants
    WHERE binding_id = NEW.binding_id AND bot_id = NEW.bot_id
)
BEGIN
    SELECT RAISE(ABORT, 'service binding bot grants cannot be overwritten via INSERT OR REPLACE');
END;

-- Explicit room grants: only the human binding owner may grant, never on a revoked binding.
CREATE TRIGGER service_binding_room_grants_owner_insert
BEFORE INSERT ON service_binding_room_grants
WHEN (SELECT kind FROM principals WHERE id = NEW.granted_by_principal_id) IS NOT 'human'
    OR NEW.granted_by_principal_id IS NOT (
        SELECT owner_principal_id FROM service_bindings WHERE binding_id = NEW.binding_id
    )
    OR (SELECT status FROM service_bindings WHERE binding_id = NEW.binding_id) = 'revoked'
BEGIN
    SELECT RAISE(ABORT, 'service binding room grants require human owner authorization on an unrevoked binding');
END;

CREATE TRIGGER service_binding_room_grants_owner_update
BEFORE UPDATE ON service_binding_room_grants
WHEN NEW.binding_id IS NOT OLD.binding_id
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.policy_version < OLD.policy_version
    OR (SELECT kind FROM principals WHERE id = NEW.granted_by_principal_id) IS NOT 'human'
    OR NEW.granted_by_principal_id IS NOT (
        SELECT owner_principal_id FROM service_bindings WHERE binding_id = NEW.binding_id
    )
    OR (SELECT status FROM service_bindings WHERE binding_id = NEW.binding_id) = 'revoked'
BEGIN
    SELECT RAISE(ABORT, 'service binding room grant updates require human owner authorization and immutable binding/room identity');
END;

CREATE TRIGGER service_binding_room_grants_no_replace_insert
BEFORE INSERT ON service_binding_room_grants
WHEN EXISTS (
    SELECT 1 FROM service_binding_room_grants
    WHERE binding_id = NEW.binding_id AND room_id = NEW.room_id
)
BEGIN
    SELECT RAISE(ABORT, 'service binding room grants cannot be overwritten via INSERT OR REPLACE');
END;

-- Sanitized service activity: strictly append-only (no updates, deletes or replace).
CREATE TRIGGER service_binding_activity_append_only_update
BEFORE UPDATE ON service_binding_activity
BEGIN
    SELECT RAISE(ABORT, 'service binding activity records are append-only and cannot be modified');
END;

CREATE TRIGGER service_binding_activity_append_only_delete
BEFORE DELETE ON service_binding_activity
BEGIN
    SELECT RAISE(ABORT, 'service binding activity records are append-only and cannot be deleted');
END;

CREATE TRIGGER service_binding_activity_no_replace_insert
BEFORE INSERT ON service_binding_activity
WHEN EXISTS (
    SELECT 1 FROM service_binding_activity WHERE activity_id = NEW.activity_id
)
BEGIN
    SELECT RAISE(ABORT, 'service binding activity records cannot be overwritten via INSERT OR REPLACE');
END;

-- Disclosure proposals: human owner/initiator, immutable content/audience/destination binding,
-- human owner decider only (no bot self-approval), monotonic revision and terminal states.
CREATE TRIGGER disclosure_proposals_human_owner_insert
BEFORE INSERT ON disclosure_proposals
WHEN NEW.status <> 'pending'
    OR (SELECT kind FROM principals WHERE id = NEW.owner_principal_id) IS NOT 'human'
    OR (SELECT kind FROM principals WHERE id = NEW.initiating_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'disclosure proposals require human owner/initiator and pending initial status');
END;

CREATE TRIGGER disclosure_proposals_immutable_binding_and_human_decider_update
BEFORE UPDATE ON disclosure_proposals
WHEN NEW.disclosure_id IS NOT OLD.disclosure_id
    OR NEW.owner_principal_id IS NOT OLD.owner_principal_id
    OR NEW.requester_bot_id IS NOT OLD.requester_bot_id
    OR NEW.requester_display_name IS NOT OLD.requester_display_name
    OR NEW.initiating_principal_id IS NOT OLD.initiating_principal_id
    OR NEW.source_binding_id IS NOT OLD.source_binding_id
    OR NEW.source_run_id IS NOT OLD.source_run_id
    OR NEW.destination_room_id IS NOT OLD.destination_room_id
    OR NEW.audience_scope IS NOT OLD.audience_scope
    OR NEW.proposed_summary IS NOT OLD.proposed_summary
    OR NEW.content_sha256 IS NOT OLD.content_sha256
    OR NEW.non_recallable_notice IS NOT OLD.non_recallable_notice
    OR NEW.processing_destination_json IS NOT OLD.processing_destination_json
    OR NEW.expires_at IS NOT OLD.expires_at
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.revision < OLD.revision
    OR OLD.status IN ('approved', 'denied', 'expired', 'invalidated')
    OR (
        NEW.decider_principal_id IS NOT NULL
        AND (
            (SELECT kind FROM principals WHERE id = NEW.decider_principal_id) IS NOT 'human'
            OR NEW.decider_principal_id IS NOT OLD.owner_principal_id
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'disclosure proposal content/audience binding is immutable, decider must be the human owner and terminal decisions are irreversible');
END;

CREATE TRIGGER disclosure_proposals_no_replace_insert
BEFORE INSERT ON disclosure_proposals
WHEN EXISTS (
    SELECT 1 FROM disclosure_proposals WHERE disclosure_id = NEW.disclosure_id
)
BEGIN
    SELECT RAISE(ABORT, 'disclosure proposals cannot be overwritten via INSERT OR REPLACE');
END;

-- Room privacy policies: human updater, valid provider allowlist, monotonic policy version,
-- plus automatic default creation when new rooms are inserted.
CREATE TRIGGER room_privacy_policies_validate_insert
BEFORE INSERT ON room_privacy_policies
WHEN (SELECT kind FROM principals WHERE id = NEW.updated_by_principal_id) IS NOT 'human'
    OR EXISTS (
        SELECT 1
        FROM json_each(NEW.allowed_service_providers_json)
        WHERE type <> 'text' OR value NOT IN ('portfolio', 'watchlist', 'market_data')
    )
BEGIN
    SELECT RAISE(ABORT, 'room privacy policies require a human updater and valid read-only service providers');
END;

CREATE TRIGGER room_privacy_policies_validate_update
BEFORE UPDATE ON room_privacy_policies
WHEN NEW.room_id IS NOT OLD.room_id
    OR NEW.policy_version < OLD.policy_version
    OR (SELECT kind FROM principals WHERE id = NEW.updated_by_principal_id) IS NOT 'human'
    OR EXISTS (
        SELECT 1
        FROM json_each(NEW.allowed_service_providers_json)
        WHERE type <> 'text' OR value NOT IN ('portfolio', 'watchlist', 'market_data')
    )
BEGIN
    SELECT RAISE(ABORT, 'room privacy policy updates require a human updater, monotonic policy version and valid service providers');
END;

CREATE TRIGGER room_privacy_policies_no_replace_insert
BEFORE INSERT ON room_privacy_policies
WHEN EXISTS (
    SELECT 1 FROM room_privacy_policies WHERE room_id = NEW.room_id
)
BEGIN
    SELECT RAISE(ABORT, 'room privacy policies cannot be overwritten via INSERT OR REPLACE');
END;

CREATE TRIGGER rooms_default_privacy_policy
AFTER INSERT ON rooms
WHEN NOT EXISTS (
    SELECT 1 FROM room_privacy_policies WHERE room_id = NEW.id
)
BEGIN
    INSERT INTO room_privacy_policies (
        room_id,
        policy_version,
        memory_capture_mode,
        memory_recall_enabled,
        allow_service_invocations,
        allowed_service_providers_json,
        default_disclosure_requires_approval,
        local_only_processing,
        paid_ai_disabled_in_v1,
        updated_by_principal_id,
        updated_at
    ) VALUES (
        NEW.id,
        1,
        'explicit_only',
        1,
        0,
        '[]',
        1,
        1,
        1,
        NEW.owner_principal_id,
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

CREATE TRIGGER room_promotion_confirmations_owner_is_human_insert
BEFORE INSERT ON room_promotion_confirmations
WHEN (SELECT kind FROM principals WHERE id = NEW.confirmed_by_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'temporary room promotion confirmations require a human principal');
END;

-- Memories: human owner, bots may only author inferred items, bots cannot upgrade
-- inferred -> confirmed or promote user_private/user_bot -> room_shared/room_bot.
CREATE TRIGGER memories_enforce_author_and_owner_insert
BEFORE INSERT ON memories
WHEN (SELECT kind FROM principals WHERE id = NEW.owner_principal_id) IS NOT 'human'
    OR (
        (SELECT kind FROM principals WHERE id = NEW.author_principal_id) = 'bot'
        AND (
            NEW.confirmation_status <> 'inferred'
            OR NEW.capture_method <> 'bot_inferred'
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'memories require a human owner and bots may only create inferred memories');
END;

CREATE TRIGGER memories_enforce_no_bot_upgrade_or_promotion_update
BEFORE UPDATE ON memories
WHEN NEW.memory_rowid IS NOT OLD.memory_rowid
    OR NEW.memory_id IS NOT OLD.memory_id
    OR NEW.owner_principal_id IS NOT OLD.owner_principal_id
    OR NEW.author_principal_id IS NOT OLD.author_principal_id
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.version IS NOT OLD.version
    OR NEW.supersedes_memory_id IS NOT OLD.supersedes_memory_id
    OR NEW.revision < OLD.revision
    OR NEW.policy_version < OLD.policy_version
    OR NEW.recall_count < OLD.recall_count
    OR (
        OLD.confirmation_status = 'inferred'
        AND NEW.confirmation_status = 'confirmed'
        AND (
            (SELECT kind FROM principals WHERE id = NEW.updated_by_principal_id) IS NOT 'human'
            OR NEW.updated_by_principal_id IS NOT OLD.owner_principal_id
        )
    )
    OR (
        (
            (OLD.scope IN ('user_private', 'user_bot') AND NEW.scope IN ('room_shared', 'room_bot'))
            OR (OLD.visibility = 'owner_private' AND NEW.visibility = 'room_shared')
        )
        AND (
            (SELECT kind FROM principals WHERE id = NEW.updated_by_principal_id) IS NOT 'human'
            OR NEW.updated_by_principal_id IS NOT OLD.owner_principal_id
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'bots cannot upgrade inferred memory to confirmed or promote private memory to shared scopes');
END;

CREATE TRIGGER memories_no_replace_insert
BEFORE INSERT ON memories
WHEN EXISTS (
    SELECT 1 FROM memories
    WHERE memory_id = NEW.memory_id OR memory_rowid = NEW.memory_rowid
)
BEGIN
    SELECT RAISE(ABORT, 'memories cannot be overwritten via INSERT OR REPLACE');
END;

-- FTS5 external-content synchronization triggers for memories.
-- Immediately removes entries from FTS5 once a memory enters forgetting/forgotten.
CREATE TRIGGER memories_fts_insert
AFTER INSERT ON memories
WHEN NEW.status NOT IN ('forgetting', 'forgotten')
BEGIN
    INSERT INTO memories_fts (rowid, subject, content)
    VALUES (NEW.memory_rowid, NEW.subject, NEW.content);
END;

CREATE TRIGGER memories_fts_delete
AFTER DELETE ON memories
WHEN OLD.status NOT IN ('forgetting', 'forgotten')
BEGIN
    INSERT INTO memories_fts (memories_fts, rowid, subject, content)
    VALUES ('delete', OLD.memory_rowid, OLD.subject, OLD.content);
END;

CREATE TRIGGER memories_fts_update
AFTER UPDATE OF subject, content, status ON memories
BEGIN
    INSERT INTO memories_fts (memories_fts, rowid, subject, content)
    SELECT 'delete', OLD.memory_rowid, OLD.subject, OLD.content
    WHERE OLD.status NOT IN ('forgetting', 'forgotten');
    INSERT INTO memories_fts (rowid, subject, content)
    SELECT NEW.memory_rowid, NEW.subject, NEW.content
    WHERE NEW.status NOT IN ('forgetting', 'forgotten');
END;

-- Memory suggestions: human owner only, pending initially, owner-only human decision.
CREATE TRIGGER memory_suggestions_owner_is_human_insert
BEFORE INSERT ON memory_suggestions
WHEN NEW.status <> 'pending'
    OR (SELECT kind FROM principals WHERE id = NEW.owner_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'memory suggestions require a human owner and pending initial status');
END;

CREATE TRIGGER memory_suggestions_human_decision_update
BEFORE UPDATE ON memory_suggestions
WHEN NEW.suggestion_id IS NOT OLD.suggestion_id
    OR NEW.owner_principal_id IS NOT OLD.owner_principal_id
    OR NEW.proposing_bot_id IS NOT OLD.proposing_bot_id
    OR NEW.source_run_id IS NOT OLD.source_run_id
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.revision < OLD.revision
    OR OLD.status IN ('accepted', 'dismissed', 'expired')
    OR (
        NEW.decided_by_principal_id IS NOT NULL
        AND (
            (SELECT kind FROM principals WHERE id = NEW.decided_by_principal_id) IS NOT 'human'
            OR NEW.decided_by_principal_id IS NOT OLD.owner_principal_id
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'memory suggestion decisions require the human owner and terminal decisions are immutable');
END;

CREATE TRIGGER memory_suggestions_no_replace_insert
BEFORE INSERT ON memory_suggestions
WHEN EXISTS (
    SELECT 1 FROM memory_suggestions WHERE suggestion_id = NEW.suggestion_id
)
BEGIN
    SELECT RAISE(ABORT, 'memory suggestions cannot be overwritten via INSERT OR REPLACE');
END;

-- Memory recall audit: strictly append-only.
CREATE TRIGGER memory_recall_audit_append_only_update
BEFORE UPDATE ON memory_recall_audit
BEGIN
    SELECT RAISE(ABORT, 'memory recall audit records are append-only and cannot be modified');
END;

CREATE TRIGGER memory_recall_audit_append_only_delete
BEFORE DELETE ON memory_recall_audit
BEGIN
    SELECT RAISE(ABORT, 'memory recall audit records are append-only and cannot be deleted');
END;

CREATE TRIGGER memory_recall_audit_no_replace_insert
BEFORE INSERT ON memory_recall_audit
WHEN EXISTS (
    SELECT 1 FROM memory_recall_audit WHERE recall_id = NEW.recall_id
)
BEGIN
    SELECT RAISE(ABORT, 'memory recall audit records cannot be overwritten via INSERT OR REPLACE');
END;

-- Deletion jobs and surface progress: human owner, immutable target digest, monotonic progress, never deleted.
CREATE TRIGGER deletion_jobs_owner_is_human_insert
BEFORE INSERT ON deletion_jobs
WHEN (SELECT kind FROM principals WHERE id = NEW.owner_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'deletion jobs require a human owner principal');
END;

CREATE TRIGGER deletion_jobs_immutable_target_and_monotonic_update
BEFORE UPDATE ON deletion_jobs
WHEN NEW.deletion_id IS NOT OLD.deletion_id
    OR NEW.owner_principal_id IS NOT OLD.owner_principal_id
    OR NEW.target_kind IS NOT OLD.target_kind
    OR NEW.target_id_digest IS NOT OLD.target_id_digest
    OR NEW.requested_at IS NOT OLD.requested_at
    OR NEW.revision < OLD.revision
    OR (OLD.status = 'completed' AND NEW.status IS NOT 'completed')
BEGIN
    SELECT RAISE(ABORT, 'deletion job target identity is immutable and progress must be monotonic');
END;

CREATE TRIGGER deletion_jobs_no_delete
BEFORE DELETE ON deletion_jobs
BEGIN
    SELECT RAISE(ABORT, 'deletion job records cannot be deleted');
END;

CREATE TRIGGER deletion_jobs_no_replace_insert
BEFORE INSERT ON deletion_jobs
WHEN EXISTS (
    SELECT 1 FROM deletion_jobs WHERE deletion_id = NEW.deletion_id
)
BEGIN
    SELECT RAISE(ABORT, 'deletion jobs cannot be overwritten via INSERT OR REPLACE');
END;

CREATE TRIGGER deletion_surface_progress_no_regress_update
BEFORE UPDATE ON deletion_surface_progress
WHEN NEW.deletion_id IS NOT OLD.deletion_id
    OR NEW.surface IS NOT OLD.surface
    OR (
        OLD.status IN ('purged', 'not_applicable')
        AND NEW.status IS NOT OLD.status
    )
BEGIN
    SELECT RAISE(ABORT, 'completed deletion surface progress cannot regress');
END;

CREATE TRIGGER deletion_surface_progress_no_delete
BEFORE DELETE ON deletion_surface_progress
BEGIN
    SELECT RAISE(ABORT, 'deletion surface progress records cannot be deleted');
END;

CREATE TRIGGER deletion_surface_progress_no_replace_insert
BEFORE INSERT ON deletion_surface_progress
WHEN EXISTS (
    SELECT 1 FROM deletion_surface_progress
    WHERE deletion_id = NEW.deletion_id AND surface = NEW.surface
)
BEGIN
    SELECT RAISE(ABORT, 'deletion surface progress records cannot be overwritten via INSERT OR REPLACE');
END;
