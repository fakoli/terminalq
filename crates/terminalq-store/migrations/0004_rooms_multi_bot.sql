-- TerminalQ additive multi-bot rooms schema (version 4).
-- Keeps migrations 0001-0003 immutable while adding room settings and
-- non-content tombstones, membership details and invitations, threaded
-- messages, turns/runs/handoffs, mandate versions and re-brief links,
-- FTS5 search index, pins, read state and drafts.

CREATE TABLE room_settings (
    room_id TEXT NOT NULL PRIMARY KEY
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    profile TEXT NOT NULL DEFAULT 'general'
        CHECK (profile IN ('night_wire', 'general')),
    purpose TEXT
        CHECK (purpose IS NULL OR length(purpose) <= 500),
    preset_id TEXT
        CHECK (
            preset_id IS NULL
            OR (
                length(preset_id) > 0
                AND instr(preset_id, char(0)) = 0
                AND preset_id GLOB '[a-z]*'
                AND preset_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    room_kind TEXT NOT NULL DEFAULT 'persistent'
        CHECK (room_kind IN ('persistent', 'temporary')),
    room_status TEXT NOT NULL DEFAULT 'active'
        CHECK (room_status IN ('active', 'archived', 'expired')),
    reply_policy_mode TEXT NOT NULL DEFAULT 'explicit_only'
        CHECK (reply_policy_mode IN ('explicit_only', 'coordinator_opt_in')),
    coordinator_principal_id TEXT
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    allow_broadcast INTEGER NOT NULL DEFAULT 1
        CHECK (allow_broadcast IN (0, 1)),
    allow_handoffs INTEGER NOT NULL DEFAULT 1
        CHECK (allow_handoffs IN (0, 1)),
    max_active_turns_per_bot INTEGER NOT NULL DEFAULT 1
        CHECK (max_active_turns_per_bot = 1),
    max_bot_replies_per_message INTEGER NOT NULL DEFAULT 3
        CHECK (max_bot_replies_per_message BETWEEN 1 AND 3),
    max_handoff_hops INTEGER NOT NULL DEFAULT 2
        CHECK (max_handoff_hops BETWEEN 0 AND 2),
    max_runs_per_turn INTEGER NOT NULL DEFAULT 6
        CHECK (max_runs_per_turn BETWEEN 1 AND 12),
    max_tool_calls_per_turn INTEGER NOT NULL DEFAULT 16
        CHECK (max_tool_calls_per_turn BETWEEN 0 AND 64),
    token_budget INTEGER NOT NULL DEFAULT 32000
        CHECK (token_budget BETWEEN 256 AND 200000),
    run_timeout_seconds INTEGER NOT NULL DEFAULT 60
        CHECK (run_timeout_seconds BETWEEN 5 AND 60),
    policy_revision INTEGER NOT NULL DEFAULT 0
        CHECK (policy_revision >= 0),
    roster_revision INTEGER NOT NULL DEFAULT 0
        CHECK (roster_revision >= 0),
    durable_memory_enabled INTEGER NOT NULL DEFAULT 0
        CHECK (durable_memory_enabled IN (0, 1)),
    backup_excluded INTEGER NOT NULL DEFAULT 1
        CHECK (backup_excluded IN (0, 1)),
    shared_human_rooms_enabled INTEGER NOT NULL DEFAULT 0
        CHECK (shared_human_rooms_enabled IN (0, 1)),
    temporary_ttl_hours INTEGER
        CHECK (temporary_ttl_hours IS NULL OR temporary_ttl_hours BETWEEN 1 AND 168),
    purge_within_minutes INTEGER
        CHECK (purge_within_minutes IS NULL OR purge_within_minutes BETWEEN 1 AND 60),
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
    archived_at TEXT
        CHECK (
            archived_at IS NULL
            OR (
                length(archived_at) >= 20
                AND substr(archived_at, 5, 1) = '-'
                AND substr(archived_at, 8, 1) = '-'
                AND substr(archived_at, 11, 1) = 'T'
                AND substr(archived_at, 14, 1) = ':'
                AND substr(archived_at, 17, 1) = ':'
                AND substr(archived_at, -1, 1) = 'Z'
            )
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
        (reply_policy_mode = 'explicit_only' AND coordinator_principal_id IS NULL)
        OR (reply_policy_mode = 'coordinator_opt_in' AND coordinator_principal_id IS NOT NULL)
    ),
    CHECK (
        (
            room_kind = 'persistent'
            AND expires_at IS NULL
            AND temporary_ttl_hours IS NULL
            AND purge_within_minutes IS NULL
            AND room_status <> 'expired'
        )
        OR (
            room_kind = 'temporary'
            AND expires_at IS NOT NULL
            AND backup_excluded = 1
            AND durable_memory_enabled = 0
        )
    ),
    CHECK (
        (room_status = 'archived' AND archived_at IS NOT NULL)
        OR (room_status <> 'archived' AND archived_at IS NULL)
    )
);

CREATE INDEX room_settings_status_expires_idx
ON room_settings(room_status, expires_at)
WHERE expires_at IS NOT NULL;

CREATE INDEX room_settings_coordinator_idx
ON room_settings(coordinator_principal_id)
WHERE coordinator_principal_id IS NOT NULL;

-- Non-content tombstone retained after temporary room expiry and purge.
CREATE TABLE room_tombstones (
    room_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(room_id) > 0
            AND instr(room_id, char(0)) = 0
            AND room_id GLOB '[a-z]*'
            AND room_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    expired_at TEXT NOT NULL
        CHECK (
            length(expired_at) >= 20
            AND substr(expired_at, 5, 1) = '-'
            AND substr(expired_at, 8, 1) = '-'
            AND substr(expired_at, 11, 1) = 'T'
            AND substr(expired_at, 14, 1) = ':'
            AND substr(expired_at, 17, 1) = ':'
            AND substr(expired_at, -1, 1) = 'Z'
        ),
    purged_at TEXT
        CHECK (
            purged_at IS NULL
            OR (
                length(purged_at) >= 20
                AND substr(purged_at, 5, 1) = '-'
                AND substr(purged_at, 8, 1) = '-'
                AND substr(purged_at, 11, 1) = 'T'
                AND substr(purged_at, 14, 1) = ':'
                AND substr(purged_at, 17, 1) = ':'
                AND substr(purged_at, -1, 1) = 'Z'
            )
        ),
    policy_reason TEXT NOT NULL
        CHECK (
            length(trim(policy_reason, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(policy_reason) <= 240
        )
);

CREATE INDEX room_tombstones_pending_purge_idx
ON room_tombstones(expired_at)
WHERE purged_at IS NULL;

CREATE TABLE room_member_details (
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    room_role TEXT NOT NULL
        CHECK (room_role IN ('owner', 'member', 'viewer')),
    status TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'invited', 'removed')),
    history_visible_from_seq INTEGER NOT NULL DEFAULT 0
        CHECK (history_visible_from_seq >= 0),
    handle TEXT
        CHECK (
            handle IS NULL
            OR (
                length(handle) BETWEEN 2 AND 64
                AND instr(handle, char(0)) = 0
                AND handle GLOB '@[A-Za-z0-9]*'
                AND handle NOT GLOB '@*[^A-Za-z0-9_.-]*'
            )
        ),
    specialty TEXT
        CHECK (
            specialty IS NULL
            OR length(trim(specialty, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
        ),
    availability_status TEXT
        CHECK (
            availability_status IS NULL
            OR availability_status IN (
                'available',
                'queued',
                'working',
                'awaiting_approval',
                'paused',
                'unavailable'
            )
        ),
    availability_label TEXT
        CHECK (
            availability_label IS NULL
            OR (
                length(trim(availability_label, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
                AND length(availability_label) <= 80
            )
        ),
    operator_name TEXT
        CHECK (
            operator_name IS NULL
            OR (
                length(trim(operator_name, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
                AND length(operator_name) <= 120
            )
        ),
    processing_destination TEXT
        CHECK (
            processing_destination IS NULL
            OR (
                length(trim(processing_destination, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
                AND length(processing_destination) <= 160
            )
        ),
    requested_capabilities_json TEXT
        CHECK (
            requested_capabilities_json IS NULL
            OR (
                json_valid(requested_capabilities_json)
                AND json_type(requested_capabilities_json) = 'array'
            )
        ),
    effective_permissions_json TEXT
        CHECK (
            effective_permissions_json IS NULL
            OR (
                json_valid(effective_permissions_json)
                AND json_type(effective_permissions_json) = 'array'
            )
        ),
    personal_resource_access_granted INTEGER NOT NULL DEFAULT 0
        CHECK (personal_resource_access_granted = 0),
    private_publish_permission_granted INTEGER NOT NULL DEFAULT 0
        CHECK (private_publish_permission_granted = 0),
    joined_at TEXT NOT NULL
        CHECK (
            length(joined_at) >= 20
            AND substr(joined_at, 5, 1) = '-'
            AND substr(joined_at, 8, 1) = '-'
            AND substr(joined_at, 11, 1) = 'T'
            AND substr(joined_at, 14, 1) = ':'
            AND substr(joined_at, 17, 1) = ':'
            AND substr(joined_at, -1, 1) = 'Z'
        ),
    removed_at TEXT
        CHECK (
            removed_at IS NULL
            OR (
                length(removed_at) >= 20
                AND substr(removed_at, 5, 1) = '-'
                AND substr(removed_at, 8, 1) = '-'
                AND substr(removed_at, 11, 1) = 'T'
                AND substr(removed_at, 14, 1) = ':'
                AND substr(removed_at, 17, 1) = ':'
                AND substr(removed_at, -1, 1) = 'Z'
            )
        ),
    PRIMARY KEY (room_id, principal_id),
    CHECK (
        (status = 'removed' AND removed_at IS NOT NULL)
        OR (status <> 'removed' AND removed_at IS NULL)
    )
);

CREATE INDEX room_member_details_principal_idx
ON room_member_details(principal_id);

CREATE INDEX room_member_details_room_status_idx
ON room_member_details(room_id, status);

CREATE INDEX room_member_details_room_handle_idx
ON room_member_details(room_id, handle)
WHERE handle IS NOT NULL;

CREATE TABLE room_invitations (
    invitation_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(invitation_id) > 0
            AND instr(invitation_id, char(0)) = 0
            AND invitation_id GLOB '[a-z]*'
            AND invitation_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    invitation_code TEXT NOT NULL UNIQUE
        CHECK (
            length(invitation_code) BETWEEN 8 AND 64
            AND instr(invitation_code, char(0)) = 0
            AND invitation_code GLOB '[A-Za-z0-9]*'
            AND invitation_code NOT GLOB '*[^A-Za-z0-9_-]*'
        ),
    invitee_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    invited_by_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    room_role TEXT NOT NULL
        CHECK (room_role IN ('member', 'viewer')),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'accepted', 'revoked', 'expired')),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    history_mode TEXT NOT NULL DEFAULT 'future_only'
        CHECK (history_mode IN ('future_only', 'explicit_range')),
    history_visible_from_seq INTEGER NOT NULL DEFAULT 0
        CHECK (history_visible_from_seq >= 0),
    history_visible_through_seq INTEGER
        CHECK (
            history_visible_through_seq IS NULL
            OR history_visible_through_seq >= history_visible_from_seq
        ),
    history_boundary_summary TEXT NOT NULL
        CHECK (
            length(trim(history_boundary_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(history_boundary_summary) <= 240
        ),
    included_context_summary TEXT NOT NULL
        CHECK (
            length(trim(included_context_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(included_context_summary) <= 400
        ),
    bot_disclosure_json TEXT
        CHECK (
            bot_disclosure_json IS NULL
            OR (
                json_valid(bot_disclosure_json)
                AND json_type(bot_disclosure_json) = 'object'
            )
        ),
    owner_confirmed_disclosure INTEGER NOT NULL DEFAULT 0
        CHECK (owner_confirmed_disclosure IN (0, 1)),
    revoke_reason TEXT
        CHECK (revoke_reason IS NULL OR length(revoke_reason) <= 240),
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
    resolved_at TEXT
        CHECK (
            resolved_at IS NULL
            OR (
                length(resolved_at) >= 20
                AND substr(resolved_at, 5, 1) = '-'
                AND substr(resolved_at, 8, 1) = '-'
                AND substr(resolved_at, 11, 1) = 'T'
                AND substr(resolved_at, 14, 1) = ':'
                AND substr(resolved_at, 17, 1) = ':'
                AND substr(resolved_at, -1, 1) = 'Z'
            )
        ),
    CHECK (
        (status = 'pending' AND resolved_at IS NULL)
        OR (status <> 'pending' AND resolved_at IS NOT NULL)
    )
);

CREATE INDEX room_invitations_room_status_idx
ON room_invitations(room_id, status);

CREATE INDEX room_invitations_invitee_status_idx
ON room_invitations(invitee_principal_id, status);

CREATE TABLE room_messages (
    contribution_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(contribution_id) > 0
            AND instr(contribution_id, char(0)) = 0
            AND contribution_id GLOB '[a-z]*'
            AND contribution_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    room_seq INTEGER NOT NULL
        CHECK (room_seq >= 1),
    message_order INTEGER NOT NULL
        CHECK (message_order >= 1),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    author_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    contribution_kind TEXT NOT NULL
        CHECK (contribution_kind IN ('message', 'dispatch', 'synthesis')),
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL
        CHECK (length(body) BETWEEN 1 AND 8000),
    summary TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'filed'
        CHECK (status IN ('filing', 'filed', 'superseded')),
    stance TEXT
        CHECK (stance IS NULL OR stance IN ('supports', 'challenges', 'neutral')),
    root_contribution_id TEXT,
    parent_contribution_id TEXT,
    addressing_mode TEXT NOT NULL DEFAULT 'default_policy'
        CHECK (addressing_mode IN ('default_policy', 'explicit_selection', 'broadcast')),
    audience_json TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(audience_json) AND json_type(audience_json) = 'array'),
    addressed_principal_ids_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(addressed_principal_ids_json)
            AND json_type(addressed_principal_ids_json) = 'array'
        ),
    turn_id TEXT
        CHECK (
            turn_id IS NULL
            OR (
                length(turn_id) > 0
                AND instr(turn_id, char(0)) = 0
                AND turn_id GLOB '[a-z]*'
                AND turn_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    bot_run_id TEXT
        CHECK (
            bot_run_id IS NULL
            OR (
                length(bot_run_id) > 0
                AND instr(bot_run_id, char(0)) = 0
                AND bot_run_id GLOB '[a-z]*'
                AND bot_run_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    handoff_id TEXT
        CHECK (
            handoff_id IS NULL
            OR (
                length(handoff_id) > 0
                AND instr(handoff_id, char(0)) = 0
                AND handoff_id GLOB '[a-z]*'
                AND handoff_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    starter_id TEXT
        CHECK (
            starter_id IS NULL
            OR (
                length(starter_id) > 0
                AND instr(starter_id, char(0)) = 0
                AND starter_id GLOB '[a-z]*'
                AND starter_id NOT GLOB '*[^a-z0-9._-]*'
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
    UNIQUE (room_id, message_order),
    UNIQUE (contribution_id, room_id),
    FOREIGN KEY (root_contribution_id, room_id)
        REFERENCES room_messages(contribution_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (parent_contribution_id, room_id)
        REFERENCES room_messages(contribution_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    CHECK (
        (root_contribution_id IS NULL AND parent_contribution_id IS NULL)
        OR (root_contribution_id IS NOT NULL AND parent_contribution_id IS NOT NULL)
    ),
    CHECK (root_contribution_id IS NULL OR root_contribution_id <> contribution_id),
    CHECK (parent_contribution_id IS NULL OR parent_contribution_id <> contribution_id)
);

CREATE INDEX room_messages_room_seq_idx
ON room_messages(room_id, room_seq);

CREATE INDEX room_messages_room_root_idx
ON room_messages(room_id, root_contribution_id)
WHERE root_contribution_id IS NOT NULL;

CREATE INDEX room_messages_room_turn_idx
ON room_messages(room_id, turn_id)
WHERE turn_id IS NOT NULL;

CREATE TABLE room_mandate_versions (
    artifact_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(artifact_id) > 0
            AND instr(artifact_id, char(0)) = 0
            AND artifact_id GLOB '[a-z]*'
            AND artifact_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    version INTEGER NOT NULL
        CHECK (version >= 1),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    status TEXT NOT NULL
        CHECK (status IN ('current', 'superseded')),
    risk_band TEXT NOT NULL
        CHECK (
            length(trim(risk_band, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(risk_band) <= 64
        ),
    horizon TEXT
        CHECK (
            horizon IS NULL
            OR (
                length(trim(horizon, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
                AND length(horizon) <= 64
            )
        ),
    coverage TEXT
        CHECK (
            coverage IS NULL
            OR (
                length(trim(coverage, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
                AND length(coverage) <= 64
            )
        ),
    summary TEXT NOT NULL
        CHECK (length(trim(summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0),
    supersedes_artifact_id TEXT,
    linked_briefing_artifact_id TEXT
        CHECK (
            linked_briefing_artifact_id IS NULL
            OR (
                length(linked_briefing_artifact_id) > 0
                AND instr(linked_briefing_artifact_id, char(0)) = 0
                AND linked_briefing_artifact_id GLOB '[a-z]*'
                AND linked_briefing_artifact_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    changed_fields_json TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(changed_fields_json) AND json_type(changed_fields_json) = 'array'),
    created_by_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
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
    UNIQUE (room_id, version),
    UNIQUE (artifact_id, room_id),
    FOREIGN KEY (supersedes_artifact_id, room_id)
        REFERENCES room_mandate_versions(artifact_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    CHECK (supersedes_artifact_id IS NULL OR supersedes_artifact_id <> artifact_id)
);

CREATE UNIQUE INDEX room_mandate_versions_current_idx
ON room_mandate_versions(room_id)
WHERE status = 'current';

CREATE INDEX room_mandate_versions_room_version_idx
ON room_mandate_versions(room_id, version);

CREATE TABLE room_turns (
    turn_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(turn_id) > 0
            AND instr(turn_id, char(0)) = 0
            AND turn_id GLOB '[a-z]*'
            AND turn_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    initiator_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    trigger_contribution_id TEXT NOT NULL,
    root_contribution_id TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK (
            status IN (
                'queued',
                'running',
                'awaiting_approval',
                'complete',
                'partial',
                'failed',
                'cancelled'
            )
        ),
    input_cutoff_seq INTEGER NOT NULL
        CHECK (input_cutoff_seq >= 0),
    policy_revision INTEGER NOT NULL
        CHECK (policy_revision >= 0),
    roster_revision INTEGER NOT NULL
        CHECK (roster_revision >= 0),
    mandate_version_id TEXT,
    rebrief_of_artifact_id TEXT
        CHECK (
            rebrief_of_artifact_id IS NULL
            OR (
                length(rebrief_of_artifact_id) > 0
                AND instr(rebrief_of_artifact_id, char(0)) = 0
                AND rebrief_of_artifact_id GLOB '[a-z]*'
                AND rebrief_of_artifact_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    planned_bot_principal_ids_json TEXT NOT NULL
        CHECK (
            json_valid(planned_bot_principal_ids_json)
            AND json_type(planned_bot_principal_ids_json) = 'array'
        ),
    missing_contributions_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(missing_contributions_json)
            AND json_type(missing_contributions_json) = 'array'
        ),
    max_bot_replies INTEGER NOT NULL
        CHECK (max_bot_replies BETWEEN 1 AND 3),
    max_handoff_hops INTEGER NOT NULL
        CHECK (max_handoff_hops BETWEEN 0 AND 2),
    max_runs INTEGER NOT NULL
        CHECK (max_runs BETWEEN 1 AND 12),
    max_tool_calls INTEGER NOT NULL
        CHECK (max_tool_calls BETWEEN 0 AND 64),
    token_budget INTEGER NOT NULL
        CHECK (token_budget BETWEEN 256 AND 200000),
    run_timeout_seconds INTEGER NOT NULL
        CHECK (run_timeout_seconds BETWEEN 5 AND 60),
    bot_replies_used INTEGER NOT NULL DEFAULT 0
        CHECK (bot_replies_used >= 0),
    max_hop_depth_used INTEGER NOT NULL DEFAULT 0
        CHECK (max_hop_depth_used >= 0),
    runs_used INTEGER NOT NULL DEFAULT 0
        CHECK (runs_used >= 0),
    tool_calls_used INTEGER NOT NULL DEFAULT 0
        CHECK (tool_calls_used >= 0),
    tokens_used INTEGER NOT NULL DEFAULT 0
        CHECK (tokens_used >= 0),
    elapsed_ms INTEGER NOT NULL DEFAULT 0
        CHECK (elapsed_ms >= 0),
    coordinator_synthesis_contribution_id TEXT,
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
    settled_at TEXT
        CHECK (
            settled_at IS NULL
            OR (
                length(settled_at) >= 20
                AND substr(settled_at, 5, 1) = '-'
                AND substr(settled_at, 8, 1) = '-'
                AND substr(settled_at, 11, 1) = 'T'
                AND substr(settled_at, 14, 1) = ':'
                AND substr(settled_at, 17, 1) = ':'
                AND substr(settled_at, -1, 1) = 'Z'
            )
        ),
    UNIQUE (turn_id, room_id),
    FOREIGN KEY (trigger_contribution_id, room_id)
        REFERENCES room_messages(contribution_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (root_contribution_id, room_id)
        REFERENCES room_messages(contribution_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (mandate_version_id, room_id)
        REFERENCES room_mandate_versions(artifact_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (coordinator_synthesis_contribution_id, room_id)
        REFERENCES room_messages(contribution_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    CHECK (bot_replies_used <= max_bot_replies),
    CHECK (max_hop_depth_used <= max_handoff_hops),
    CHECK (runs_used <= max_runs),
    CHECK (tool_calls_used <= max_tool_calls),
    CHECK (tokens_used <= token_budget),
    CHECK (
        (status IN ('complete', 'partial', 'failed', 'cancelled') AND settled_at IS NOT NULL)
        OR (status IN ('queued', 'running', 'awaiting_approval') AND settled_at IS NULL)
    )
);

CREATE INDEX room_turns_room_status_idx
ON room_turns(room_id, status, created_at);

CREATE INDEX room_turns_room_trigger_idx
ON room_turns(room_id, trigger_contribution_id);

CREATE TABLE room_bot_runs (
    run_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(run_id) > 0
            AND instr(run_id, char(0)) = 0
            AND run_id GLOB '[a-z]*'
            AND run_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    turn_id TEXT NOT NULL,
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    bot_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK (
            status IN (
                'queued',
                'running',
                'awaiting_approval',
                'completed',
                'failed',
                'timed_out',
                'cancelled',
                'rejected_stale_generation'
            )
        ),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    execution_generation INTEGER NOT NULL DEFAULT 1
        CHECK (execution_generation >= 1),
    queue_position INTEGER
        CHECK (queue_position IS NULL OR queue_position >= 1),
    parent_run_id TEXT,
    hop_depth INTEGER NOT NULL DEFAULT 0
        CHECK (hop_depth BETWEEN 0 AND 2),
    input_cutoff_seq INTEGER NOT NULL
        CHECK (input_cutoff_seq >= 0),
    contribution_id TEXT,
    failure_reason TEXT
        CHECK (failure_reason IS NULL OR length(failure_reason) <= 240),
    tool_calls_used INTEGER NOT NULL DEFAULT 0
        CHECK (tool_calls_used >= 0),
    tokens_used INTEGER NOT NULL DEFAULT 0
        CHECK (tokens_used >= 0),
    started_at TEXT
        CHECK (
            started_at IS NULL
            OR (
                length(started_at) >= 20
                AND substr(started_at, 5, 1) = '-'
                AND substr(started_at, 8, 1) = '-'
                AND substr(started_at, 11, 1) = 'T'
                AND substr(started_at, 14, 1) = ':'
                AND substr(started_at, 17, 1) = ':'
                AND substr(started_at, -1, 1) = 'Z'
            )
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
    UNIQUE (run_id, room_id),
    UNIQUE (run_id, turn_id, room_id),
    FOREIGN KEY (turn_id, room_id)
        REFERENCES room_turns(turn_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (parent_run_id, turn_id, room_id)
        REFERENCES room_bot_runs(run_id, turn_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (contribution_id, room_id)
        REFERENCES room_messages(contribution_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    CHECK (parent_run_id IS NULL OR parent_run_id <> run_id),
    CHECK (
        (parent_run_id IS NULL AND hop_depth = 0)
        OR (parent_run_id IS NOT NULL AND hop_depth >= 1)
    ),
    CHECK (
        (
            status IN (
                'completed',
                'failed',
                'timed_out',
                'cancelled',
                'rejected_stale_generation'
            )
            AND completed_at IS NOT NULL
        )
        OR (status IN ('queued', 'running', 'awaiting_approval') AND completed_at IS NULL)
    ),
    CHECK (status = 'queued' OR queue_position IS NULL)
);

CREATE UNIQUE INDEX room_bot_runs_one_active_per_bot_room_idx
ON room_bot_runs(room_id, bot_principal_id)
WHERE status IN ('running', 'awaiting_approval');

CREATE INDEX room_bot_runs_turn_idx
ON room_bot_runs(turn_id, created_at);

CREATE INDEX room_bot_runs_queue_idx
ON room_bot_runs(room_id, bot_principal_id, status, queue_position, created_at);

CREATE TABLE room_handoffs (
    handoff_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(handoff_id) > 0
            AND instr(handoff_id, char(0)) = 0
            AND handoff_id GLOB '[a-z]*'
            AND handoff_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    turn_id TEXT NOT NULL,
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    requester_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    target_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    task TEXT NOT NULL
        CHECK (
            length(trim(task, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(task) <= 500
        ),
    parent_run_id TEXT NOT NULL,
    originating_message_id TEXT NOT NULL,
    child_run_id TEXT,
    result_contribution_id TEXT,
    hop_depth INTEGER NOT NULL
        CHECK (hop_depth BETWEEN 1 AND 2),
    status TEXT NOT NULL
        CHECK (status IN ('accepted', 'completed', 'failed', 'cancelled', 'rejected')),
    rejection_reason TEXT
        CHECK (rejection_reason IS NULL OR length(rejection_reason) <= 240),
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
    FOREIGN KEY (turn_id, room_id)
        REFERENCES room_turns(turn_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (parent_run_id, turn_id, room_id)
        REFERENCES room_bot_runs(run_id, turn_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (child_run_id, turn_id, room_id)
        REFERENCES room_bot_runs(run_id, turn_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (originating_message_id, room_id)
        REFERENCES room_messages(contribution_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (result_contribution_id, room_id)
        REFERENCES room_messages(contribution_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    CHECK (requester_principal_id <> target_principal_id),
    CHECK (child_run_id IS NULL OR child_run_id <> parent_run_id),
    CHECK (
        (status = 'rejected' AND rejection_reason IS NOT NULL AND child_run_id IS NULL)
        OR (status <> 'rejected' AND rejection_reason IS NULL)
    )
);

CREATE INDEX room_handoffs_turn_idx
ON room_handoffs(turn_id, created_at);

CREATE INDEX room_handoffs_room_parent_run_idx
ON room_handoffs(room_id, parent_run_id);

CREATE TABLE room_rebrief_links (
    rebrief_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(rebrief_id) > 0
            AND instr(rebrief_id, char(0)) = 0
            AND rebrief_id GLOB '[a-z]*'
            AND rebrief_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    source_briefing_artifact_id TEXT NOT NULL
        CHECK (
            length(source_briefing_artifact_id) > 0
            AND instr(source_briefing_artifact_id, char(0)) = 0
            AND source_briefing_artifact_id GLOB '[a-z]*'
            AND source_briefing_artifact_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    mandate_artifact_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    result_briefing_artifact_id TEXT
        CHECK (
            result_briefing_artifact_id IS NULL
            OR (
                length(result_briefing_artifact_id) > 0
                AND instr(result_briefing_artifact_id, char(0)) = 0
                AND result_briefing_artifact_id GLOB '[a-z]*'
                AND result_briefing_artifact_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    changed_inputs_json TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(changed_inputs_json) AND json_type(changed_inputs_json) = 'array'),
    created_by_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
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
    UNIQUE (room_id, turn_id),
    FOREIGN KEY (mandate_artifact_id, room_id)
        REFERENCES room_mandate_versions(artifact_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (turn_id, room_id)
        REFERENCES room_turns(turn_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT
);

CREATE INDEX room_rebrief_links_room_source_idx
ON room_rebrief_links(room_id, source_briefing_artifact_id, created_at);

CREATE INDEX room_rebrief_links_room_mandate_idx
ON room_rebrief_links(room_id, mandate_artifact_id);

CREATE TABLE room_search_documents (
    doc_id INTEGER PRIMARY KEY,
    hit_id TEXT NOT NULL UNIQUE
        CHECK (
            length(hit_id) > 0
            AND instr(hit_id, char(0)) = 0
            AND hit_id GLOB '[a-z]*'
            AND hit_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    kind TEXT NOT NULL
        CHECK (kind IN ('message', 'artifact')),
    entity_id TEXT NOT NULL
        CHECK (
            length(entity_id) > 0
            AND instr(entity_id, char(0)) = 0
            AND entity_id GLOB '[a-z]*'
            AND entity_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_seq INTEGER NOT NULL
        CHECK (room_seq >= 1),
    author_principal_id TEXT
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    author_display_name TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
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
    UNIQUE (room_id, kind, entity_id)
);

CREATE INDEX room_search_documents_room_seq_idx
ON room_search_documents(room_id, room_seq, created_at);

CREATE INDEX room_search_documents_room_author_idx
ON room_search_documents(room_id, author_principal_id)
WHERE author_principal_id IS NOT NULL;

CREATE VIRTUAL TABLE room_search_fts USING fts5(
    title,
    body,
    author_display_name,
    content='room_search_documents',
    content_rowid='doc_id',
    tokenize='unicode61'
);

CREATE TABLE room_pins (
    pin_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(pin_id) > 0
            AND instr(pin_id, char(0)) = 0
            AND pin_id GLOB '[a-z]*'
            AND pin_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    scope TEXT NOT NULL
        CHECK (scope IN ('personal', 'room')),
    owner_principal_id TEXT
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    target_kind TEXT NOT NULL
        CHECK (target_kind IN ('contribution', 'artifact')),
    target_id TEXT NOT NULL
        CHECK (
            length(target_id) > 0
            AND instr(target_id, char(0)) = 0
            AND target_id GLOB '[a-z]*'
            AND target_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    target_seq INTEGER NOT NULL
        CHECK (target_seq >= 1),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    label TEXT
        CHECK (
            label IS NULL
            OR (
                length(trim(label, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
                AND length(label) <= 120
            )
        ),
    created_by_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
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
    CHECK (
        (scope = 'personal' AND owner_principal_id IS NOT NULL AND owner_principal_id = created_by_principal_id)
        OR (scope = 'room' AND owner_principal_id IS NULL)
    )
);

CREATE UNIQUE INDEX room_pins_personal_target_idx
ON room_pins(room_id, owner_principal_id, target_kind, target_id)
WHERE scope = 'personal';

CREATE UNIQUE INDEX room_pins_room_target_idx
ON room_pins(room_id, target_kind, target_id)
WHERE scope = 'room';

CREATE INDEX room_pins_room_scope_seq_idx
ON room_pins(room_id, scope, target_seq);

CREATE TABLE room_read_states (
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    last_read_seq INTEGER NOT NULL DEFAULT 0
        CHECK (last_read_seq >= 0),
    reading_position_contribution_id TEXT,
    unread_replies INTEGER NOT NULL DEFAULT 0
        CHECK (unread_replies >= 0),
    unread_mentions INTEGER NOT NULL DEFAULT 0
        CHECK (unread_mentions >= 0),
    unread_approvals INTEGER NOT NULL DEFAULT 0
        CHECK (unread_approvals >= 0),
    revision INTEGER NOT NULL DEFAULT 0
        CHECK (revision >= 0),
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
    PRIMARY KEY (room_id, principal_id),
    FOREIGN KEY (reading_position_contribution_id, room_id)
        REFERENCES room_messages(contribution_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT
);

CREATE INDEX room_read_states_principal_idx
ON room_read_states(principal_id);

CREATE TABLE room_drafts (
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    body TEXT NOT NULL
        CHECK (length(body) <= 8000),
    parent_contribution_id TEXT,
    addressing_json TEXT NOT NULL
        CHECK (json_valid(addressing_json) AND json_type(addressing_json) = 'object'),
    starter_id TEXT
        CHECK (
            starter_id IS NULL
            OR (
                length(starter_id) > 0
                AND instr(starter_id, char(0)) = 0
                AND starter_id GLOB '[a-z]*'
                AND starter_id NOT GLOB '*[^a-z0-9._-]*'
            )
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
    PRIMARY KEY (room_id, principal_id),
    FOREIGN KEY (parent_contribution_id, room_id)
        REFERENCES room_messages(contribution_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT
);

CREATE INDEX room_drafts_principal_idx
ON room_drafts(principal_id);

-- Backfill existing foundation rooms and memberships non-destructively.
INSERT OR IGNORE INTO room_settings (
    room_id,
    profile,
    room_kind,
    room_status,
    durable_memory_enabled,
    backup_excluded,
    updated_at
)
SELECT
    id,
    CASE WHEN id = 'room_night_wire' THEN 'night_wire' ELSE 'general' END,
    'persistent',
    'active',
    1,
    0,
    CASE
        WHEN length(created_at) >= 20
            AND substr(created_at, 5, 1) = '-'
            AND substr(created_at, 8, 1) = '-'
            AND substr(created_at, 11, 1) = 'T'
            AND substr(created_at, 14, 1) = ':'
            AND substr(created_at, 17, 1) = ':'
            AND substr(created_at, -1, 1) = 'Z'
        THEN created_at
        ELSE '1970-01-01T00:00:00Z'
    END
FROM rooms;

INSERT OR IGNORE INTO room_member_details (
    room_id,
    principal_id,
    room_role,
    status,
    history_visible_from_seq,
    joined_at
)
SELECT
    rm.room_id,
    rm.principal_id,
    rm.role,
    'active',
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
FROM room_members AS rm
JOIN rooms AS r ON r.id = rm.room_id;

-- Auto-populate defaults when foundation callers insert into rooms or room_members.
CREATE TRIGGER rooms_default_settings
AFTER INSERT ON rooms
BEGIN
    INSERT OR IGNORE INTO room_settings (
        room_id,
        profile,
        room_kind,
        room_status,
        durable_memory_enabled,
        backup_excluded,
        updated_at
    ) VALUES (
        NEW.id,
        CASE WHEN NEW.id = 'room_night_wire' THEN 'night_wire' ELSE 'general' END,
        'persistent',
        'active',
        1,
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

CREATE TRIGGER room_members_default_details
AFTER INSERT ON room_members
BEGIN
    INSERT OR IGNORE INTO room_member_details (
        room_id,
        principal_id,
        room_role,
        status,
        history_visible_from_seq,
        joined_at
    ) VALUES (
        NEW.room_id,
        NEW.principal_id,
        NEW.role,
        'active',
        0,
        COALESCE(
            (
                SELECT CASE
                    WHEN length(created_at) >= 20
                        AND substr(created_at, 5, 1) = '-'
                        AND substr(created_at, 8, 1) = '-'
                        AND substr(created_at, 11, 1) = 'T'
                        AND substr(created_at, 14, 1) = ':'
                        AND substr(created_at, 17, 1) = ':'
                        AND substr(created_at, -1, 1) = 'Z'
                    THEN created_at
                    ELSE '1970-01-01T00:00:00Z'
                END
                FROM rooms
                WHERE id = NEW.room_id
            ),
            '1970-01-01T00:00:00Z'
        )
    );
END;

-- Room settings invariants.
CREATE TRIGGER room_settings_coordinator_is_bot_insert
BEFORE INSERT ON room_settings
WHEN NEW.coordinator_principal_id IS NOT NULL
    AND (SELECT kind FROM principals WHERE id = NEW.coordinator_principal_id) IS NOT 'bot'
BEGIN
    SELECT RAISE(ABORT, 'room coordinator must be a bot principal');
END;

CREATE TRIGGER room_settings_coordinator_is_bot_update
BEFORE UPDATE OF coordinator_principal_id ON room_settings
WHEN NEW.coordinator_principal_id IS NOT NULL
    AND (SELECT kind FROM principals WHERE id = NEW.coordinator_principal_id) IS NOT 'bot'
BEGIN
    SELECT RAISE(ABORT, 'room coordinator must be a bot principal');
END;

CREATE TRIGGER room_settings_revisions_monotonic
BEFORE UPDATE OF policy_revision, roster_revision ON room_settings
WHEN NEW.policy_revision < OLD.policy_revision
    OR NEW.roster_revision < OLD.roster_revision
BEGIN
    SELECT RAISE(ABORT, 'room policy and roster revisions must not regress');
END;

-- Tombstone metadata immutability.
CREATE TRIGGER room_tombstones_immutable_metadata
BEFORE UPDATE ON room_tombstones
WHEN NEW.room_id IS NOT OLD.room_id
    OR NEW.expired_at IS NOT OLD.expired_at
    OR (OLD.purged_at IS NOT NULL AND NEW.purged_at IS NULL)
BEGIN
    SELECT RAISE(ABORT, 'room tombstone identity, expiry and purge completion are immutable');
END;

-- Room member details role, owner and human/bot separation invariants.
CREATE TRIGGER room_member_details_owner_invariants_insert
BEFORE INSERT ON room_member_details
WHEN (
        NEW.room_role = 'owner'
        AND (
            NEW.principal_id IS NOT (SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id)
            OR (SELECT kind FROM principals WHERE id = NEW.principal_id) IS NOT 'human'
        )
    )
    OR (
        NEW.principal_id IS (SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id)
        AND (NEW.room_role IS NOT 'owner' OR NEW.status IS NOT 'active')
    )
BEGIN
    SELECT RAISE(ABORT, 'only the human room owner may hold the active owner role');
END;

CREATE TRIGGER room_member_details_owner_invariants_update
BEFORE UPDATE ON room_member_details
WHEN (
        NEW.room_role = 'owner'
        AND (
            NEW.principal_id IS NOT (SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id)
            OR (SELECT kind FROM principals WHERE id = NEW.principal_id) IS NOT 'human'
        )
    )
    OR (
        NEW.principal_id IS (SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id)
        AND (NEW.room_role IS NOT 'owner' OR NEW.status IS NOT 'active')
    )
    OR (
        OLD.principal_id IS (SELECT owner_principal_id FROM rooms WHERE id = OLD.room_id)
        AND (NEW.room_id IS NOT OLD.room_id OR NEW.principal_id IS NOT OLD.principal_id)
    )
BEGIN
    SELECT RAISE(ABORT, 'only the human room owner may hold the active owner role');
END;

CREATE TRIGGER room_member_details_protect_owner_delete
BEFORE DELETE ON room_member_details
WHEN OLD.principal_id IS (SELECT owner_principal_id FROM rooms WHERE id = OLD.room_id)
BEGIN
    SELECT RAISE(ABORT, 'room owner membership details cannot be removed');
END;

CREATE TRIGGER room_member_details_human_no_bot_fields_insert
BEFORE INSERT ON room_member_details
WHEN (SELECT kind FROM principals WHERE id = NEW.principal_id) = 'human'
    AND (
        NEW.availability_status IS NOT NULL
        OR NEW.availability_label IS NOT NULL
        OR NEW.operator_name IS NOT NULL
        OR NEW.processing_destination IS NOT NULL
        OR NEW.requested_capabilities_json IS NOT NULL
        OR NEW.effective_permissions_json IS NOT NULL
    )
BEGIN
    SELECT RAISE(ABORT, 'human room members cannot carry bot availability or disclosure metadata');
END;

CREATE TRIGGER room_member_details_human_no_bot_fields_update
BEFORE UPDATE ON room_member_details
WHEN (SELECT kind FROM principals WHERE id = NEW.principal_id) = 'human'
    AND (
        NEW.availability_status IS NOT NULL
        OR NEW.availability_label IS NOT NULL
        OR NEW.operator_name IS NOT NULL
        OR NEW.processing_destination IS NOT NULL
        OR NEW.requested_capabilities_json IS NOT NULL
        OR NEW.effective_permissions_json IS NOT NULL
    )
BEGIN
    SELECT RAISE(ABORT, 'human room members cannot carry bot availability or disclosure metadata');
END;

-- Room invitation authority and bot disclosure invariants.
CREATE TRIGGER room_invitations_inviter_is_human_owner
BEFORE INSERT ON room_invitations
WHEN NEW.invited_by_principal_id IS NOT (SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id)
    OR (SELECT kind FROM principals WHERE id = NEW.invited_by_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'only the human room owner may issue invitations');
END;

CREATE TRIGGER room_invitations_bot_disclosure_insert
BEFORE INSERT ON room_invitations
WHEN (
        (SELECT kind FROM principals WHERE id = NEW.invitee_principal_id) = 'bot'
        AND (NEW.bot_disclosure_json IS NULL OR NEW.owner_confirmed_disclosure <> 1)
    )
    OR (
        (SELECT kind FROM principals WHERE id = NEW.invitee_principal_id) = 'human'
        AND NEW.bot_disclosure_json IS NOT NULL
    )
BEGIN
    SELECT RAISE(ABORT, 'bot invitations require confirmed disclosure; human invitations forbid bot disclosure');
END;

CREATE TRIGGER room_invitations_bot_disclosure_update
BEFORE UPDATE ON room_invitations
WHEN (
        (SELECT kind FROM principals WHERE id = NEW.invitee_principal_id) = 'bot'
        AND (NEW.bot_disclosure_json IS NULL OR NEW.owner_confirmed_disclosure <> 1)
    )
    OR (
        (SELECT kind FROM principals WHERE id = NEW.invitee_principal_id) = 'human'
        AND NEW.bot_disclosure_json IS NOT NULL
    )
BEGIN
    SELECT RAISE(ABORT, 'bot invitations require confirmed disclosure; human invitations forbid bot disclosure');
END;

CREATE TRIGGER room_invitations_revision_monotonic
BEFORE UPDATE ON room_invitations
WHEN NEW.invitation_id IS NOT OLD.invitation_id
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.invitee_principal_id IS NOT OLD.invitee_principal_id
    OR NEW.invited_by_principal_id IS NOT OLD.invited_by_principal_id
    OR NEW.revision < OLD.revision
BEGIN
    SELECT RAISE(ABORT, 'room invitation identity is immutable and revision must not regress');
END;

-- Message one-level threading, authorship immutability and same-room linkage invariants.
CREATE TRIGGER room_messages_one_level_thread_root
BEFORE INSERT ON room_messages
WHEN NEW.parent_contribution_id IS NOT NULL
    AND NEW.root_contribution_id IS NOT COALESCE(
        (
            SELECT root_contribution_id
            FROM room_messages
            WHERE contribution_id = NEW.parent_contribution_id
              AND room_id = NEW.room_id
        ),
        NEW.parent_contribution_id
    )
BEGIN
    SELECT RAISE(ABORT, 'reply must preserve original thread root under one-level threading');
END;

CREATE TRIGGER room_messages_same_room_links_insert
BEFORE INSERT ON room_messages
WHEN (
        NEW.turn_id IS NOT NULL
        AND NOT EXISTS (
            SELECT 1 FROM room_turns WHERE turn_id = NEW.turn_id AND room_id = NEW.room_id
        )
    )
    OR (
        NEW.bot_run_id IS NOT NULL
        AND NOT EXISTS (
            SELECT 1 FROM room_bot_runs WHERE run_id = NEW.bot_run_id AND room_id = NEW.room_id
        )
    )
    OR (
        NEW.handoff_id IS NOT NULL
        AND NOT EXISTS (
            SELECT 1 FROM room_handoffs WHERE handoff_id = NEW.handoff_id AND room_id = NEW.room_id
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'message turn, run and handoff references must belong to the same room');
END;

CREATE TRIGGER room_messages_same_room_links_update
BEFORE UPDATE OF turn_id, bot_run_id, handoff_id ON room_messages
WHEN (
        NEW.turn_id IS NOT NULL
        AND NOT EXISTS (
            SELECT 1 FROM room_turns WHERE turn_id = NEW.turn_id AND room_id = NEW.room_id
        )
    )
    OR (
        NEW.bot_run_id IS NOT NULL
        AND NOT EXISTS (
            SELECT 1 FROM room_bot_runs WHERE run_id = NEW.bot_run_id AND room_id = NEW.room_id
        )
    )
    OR (
        NEW.handoff_id IS NOT NULL
        AND NOT EXISTS (
            SELECT 1 FROM room_handoffs WHERE handoff_id = NEW.handoff_id AND room_id = NEW.room_id
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'message turn, run and handoff references must belong to the same room');
END;

CREATE TRIGGER room_messages_immutable_identity_and_author
BEFORE UPDATE ON room_messages
WHEN NEW.contribution_id IS NOT OLD.contribution_id
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.author_principal_id IS NOT OLD.author_principal_id
    OR NEW.root_contribution_id IS NOT OLD.root_contribution_id
    OR NEW.parent_contribution_id IS NOT OLD.parent_contribution_id
    OR NEW.revision < OLD.revision
BEGIN
    SELECT RAISE(ABORT, 'message identity, authorship and thread ancestry are immutable');
END;

-- Mandate version immutability.
CREATE TRIGGER room_mandate_versions_immutable_content
BEFORE UPDATE ON room_mandate_versions
WHEN NEW.artifact_id IS NOT OLD.artifact_id
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.version IS NOT OLD.version
    OR NEW.risk_band IS NOT OLD.risk_band
    OR NEW.horizon IS NOT OLD.horizon
    OR NEW.coverage IS NOT OLD.coverage
    OR NEW.summary IS NOT OLD.summary
    OR NEW.supersedes_artifact_id IS NOT OLD.supersedes_artifact_id
    OR NEW.changed_fields_json IS NOT OLD.changed_fields_json
    OR NEW.created_by_principal_id IS NOT OLD.created_by_principal_id
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.revision < OLD.revision
BEGIN
    SELECT RAISE(ABORT, 'mandate version content is immutable after commit');
END;

-- Turn initiation and frozen policy/budget invariants.
CREATE TRIGGER room_turns_initiator_is_human
BEFORE INSERT ON room_turns
WHEN (SELECT kind FROM principals WHERE id = NEW.initiator_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'only a human principal may initiate a room turn');
END;

CREATE TRIGGER room_turns_immutable_plan_and_monotonic_rev
BEFORE UPDATE ON room_turns
WHEN NEW.turn_id IS NOT OLD.turn_id
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.initiator_principal_id IS NOT OLD.initiator_principal_id
    OR NEW.trigger_contribution_id IS NOT OLD.trigger_contribution_id
    OR NEW.root_contribution_id IS NOT OLD.root_contribution_id
    OR NEW.input_cutoff_seq IS NOT OLD.input_cutoff_seq
    OR NEW.policy_revision IS NOT OLD.policy_revision
    OR NEW.roster_revision IS NOT OLD.roster_revision
    OR NEW.mandate_version_id IS NOT OLD.mandate_version_id
    OR NEW.rebrief_of_artifact_id IS NOT OLD.rebrief_of_artifact_id
    OR NEW.max_bot_replies IS NOT OLD.max_bot_replies
    OR NEW.max_handoff_hops IS NOT OLD.max_handoff_hops
    OR NEW.max_runs IS NOT OLD.max_runs
    OR NEW.max_tool_calls IS NOT OLD.max_tool_calls
    OR NEW.token_budget IS NOT OLD.token_budget
    OR NEW.run_timeout_seconds IS NOT OLD.run_timeout_seconds
    OR NEW.revision < OLD.revision
BEGIN
    SELECT RAISE(ABORT, 'turn identity, recorded policy/budget limits and cutoff are immutable');
END;

-- Bot run principal, hop depth and monotonic revision/generation invariants.
CREATE TRIGGER room_bot_runs_bot_is_bot_insert
BEFORE INSERT ON room_bot_runs
WHEN (SELECT kind FROM principals WHERE id = NEW.bot_principal_id) IS NOT 'bot'
    OR NEW.hop_depth > (
        SELECT max_handoff_hops
        FROM room_turns
        WHERE turn_id = NEW.turn_id AND room_id = NEW.room_id
    )
BEGIN
    SELECT RAISE(ABORT, 'bot run must target a bot principal within the turn hop depth limit');
END;

CREATE TRIGGER room_bot_runs_immutable_and_monotonic_update
BEFORE UPDATE ON room_bot_runs
WHEN NEW.run_id IS NOT OLD.run_id
    OR NEW.turn_id IS NOT OLD.turn_id
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.bot_principal_id IS NOT OLD.bot_principal_id
    OR NEW.parent_run_id IS NOT OLD.parent_run_id
    OR NEW.hop_depth IS NOT OLD.hop_depth
    OR NEW.input_cutoff_seq IS NOT OLD.input_cutoff_seq
    OR NEW.revision < OLD.revision
    OR NEW.execution_generation < OLD.execution_generation
BEGIN
    SELECT RAISE(ABORT, 'bot run identity is immutable and revision/generation must be monotonic');
END;

-- Handoff bot-only and immutability invariants.
CREATE TRIGGER room_handoffs_principals_are_bots
BEFORE INSERT ON room_handoffs
WHEN (SELECT kind FROM principals WHERE id = NEW.requester_principal_id) IS NOT 'bot'
    OR (SELECT kind FROM principals WHERE id = NEW.target_principal_id) IS NOT 'bot'
    OR NEW.hop_depth > (
        SELECT max_handoff_hops
        FROM room_turns
        WHERE turn_id = NEW.turn_id AND room_id = NEW.room_id
    )
BEGIN
    SELECT RAISE(ABORT, 'handoffs require bot requester and target within the turn hop depth limit');
END;

CREATE TRIGGER room_handoffs_immutable_identity_and_bounds
BEFORE UPDATE ON room_handoffs
WHEN NEW.handoff_id IS NOT OLD.handoff_id
    OR NEW.turn_id IS NOT OLD.turn_id
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.requester_principal_id IS NOT OLD.requester_principal_id
    OR NEW.target_principal_id IS NOT OLD.target_principal_id
    OR NEW.parent_run_id IS NOT OLD.parent_run_id
    OR NEW.originating_message_id IS NOT OLD.originating_message_id
    OR NEW.hop_depth IS NOT OLD.hop_depth
BEGIN
    SELECT RAISE(ABORT, 'handoff identity, principals, lineage and hop depth are immutable');
END;

-- FTS5 external-content synchronization triggers.
CREATE TRIGGER room_search_documents_fts_insert
AFTER INSERT ON room_search_documents
BEGIN
    INSERT INTO room_search_fts (rowid, title, body, author_display_name)
    VALUES (NEW.doc_id, NEW.title, NEW.body, NEW.author_display_name);
END;

CREATE TRIGGER room_search_documents_fts_delete
AFTER DELETE ON room_search_documents
BEGIN
    INSERT INTO room_search_fts (room_search_fts, rowid, title, body, author_display_name)
    VALUES ('delete', OLD.doc_id, OLD.title, OLD.body, OLD.author_display_name);
END;

CREATE TRIGGER room_search_documents_fts_update
AFTER UPDATE ON room_search_documents
BEGIN
    INSERT INTO room_search_fts (room_search_fts, rowid, title, body, author_display_name)
    VALUES ('delete', OLD.doc_id, OLD.title, OLD.body, OLD.author_display_name);
    INSERT INTO room_search_fts (rowid, title, body, author_display_name)
    VALUES (NEW.doc_id, NEW.title, NEW.body, NEW.author_display_name);
END;

-- Pin ownership authority invariant.
CREATE TRIGGER room_pins_room_scope_requires_owner_insert
BEFORE INSERT ON room_pins
WHEN NEW.scope = 'room'
    AND NEW.created_by_principal_id IS NOT (
        SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id
    )
BEGIN
    SELECT RAISE(ABORT, 'only the room owner may curate shared room pins');
END;

CREATE TRIGGER room_pins_room_scope_requires_owner_update
BEFORE UPDATE ON room_pins
WHEN NEW.scope = 'room'
    AND NEW.created_by_principal_id IS NOT (
        SELECT owner_principal_id FROM rooms WHERE id = NEW.room_id
    )
BEGIN
    SELECT RAISE(ABORT, 'only the room owner may curate shared room pins');
END;

-- Monotonic read cursor invariant.
CREATE TRIGGER room_read_states_monotonic_cursor
BEFORE UPDATE ON room_read_states
WHEN NEW.last_read_seq < OLD.last_read_seq
    OR NEW.revision < OLD.revision
BEGIN
    SELECT RAISE(ABORT, 'room read cursor and revision must be monotonic');
END;
