-- TerminalQ consolidated runtime schema (version 5, additive over 0001-0004).
-- Leaves 0001_initial.sql through 0004_rooms_multi_bot.sql strictly immutable.
-- Adds versioned bots and room grants, durable bot_runs/leases/generations,
-- operator-approved tool_manifests and sanitized tool_calls, single-use
-- invocation-bound approvals, and separate append-only redacted runtime_audit_records.

-- 1. Registered bots (stable identity, lifecycle status, current version pointer).
CREATE TABLE bots (
    bot_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(bot_id) BETWEEN 1 AND 128
            AND instr(bot_id, char(0)) = 0
            AND bot_id GLOB '[a-z]*'
            AND bot_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    principal_id TEXT NOT NULL UNIQUE
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    operator_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    status TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'disabled')),
    current_version INTEGER NOT NULL DEFAULT 1
        CHECK (current_version >= 1),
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
    disabled_at TEXT
        CHECK (
            disabled_at IS NULL
            OR (
                length(disabled_at) >= 20
                AND substr(disabled_at, 5, 1) = '-'
                AND substr(disabled_at, 8, 1) = '-'
                AND substr(disabled_at, 11, 1) = 'T'
                AND substr(disabled_at, 14, 1) = ':'
                AND substr(disabled_at, 17, 1) = ':'
                AND substr(disabled_at, -1, 1) = 'Z'
            )
        ),
    CHECK (
        (status = 'disabled' AND disabled_at IS NOT NULL)
        OR (status = 'active' AND disabled_at IS NULL)
    )
);

CREATE INDEX bots_status_idx
ON bots(status, updated_at);

CREATE INDEX bots_operator_idx
ON bots(operator_principal_id);

-- 2. Immutable versioned bot definitions. Historical rows may never be modified or deleted.
CREATE TABLE bot_versions (
    bot_id TEXT NOT NULL
        REFERENCES bots(bot_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    version INTEGER NOT NULL
        CHECK (version >= 1),
    operator_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    display_name TEXT NOT NULL
        CHECK (
            length(trim(display_name, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(display_name) <= 120
        ),
    role TEXT NOT NULL
        CHECK (
            length(trim(role, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(role) <= 240
        ),
    instructions TEXT NOT NULL
        CHECK (
            length(trim(instructions, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(instructions) <= 16000
        ),
    instructions_summary TEXT NOT NULL
        CHECK (
            length(trim(instructions_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(instructions_summary) <= 500
        ),
    instructions_digest TEXT NOT NULL
        CHECK (
            length(instructions_digest) = 64
            AND instructions_digest NOT GLOB '*[^0-9a-f]*'
        ),
    harness_id TEXT NOT NULL
        CHECK (
            length(harness_id) BETWEEN 1 AND 128
            AND instr(harness_id, char(0)) = 0
            AND harness_id GLOB '[a-z]*'
            AND harness_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    model_provider_alias TEXT NOT NULL
        CHECK (
            length(trim(model_provider_alias, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(model_provider_alias) <= 128
        ),
    model_id TEXT NOT NULL
        CHECK (
            length(trim(model_id, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(model_id) <= 128
        ),
    declared_capabilities_json TEXT NOT NULL
        CHECK (
            json_valid(declared_capabilities_json)
            AND json_type(declared_capabilities_json) = 'array'
        ),
    required_tools_json TEXT NOT NULL
        CHECK (
            json_valid(required_tools_json)
            AND json_type(required_tools_json) = 'array'
        ),
    supported_output_types_json TEXT NOT NULL
        CHECK (
            json_valid(supported_output_types_json)
            AND json_type(supported_output_types_json) = 'array'
            AND json_array_length(supported_output_types_json) >= 1
        ),
    processing_policy_json TEXT NOT NULL
        CHECK (
            json_valid(processing_policy_json)
            AND json_type(processing_policy_json) = 'object'
        ),
    default_destination_kind TEXT NOT NULL DEFAULT 'local'
        CHECK (default_destination_kind IN ('local', 'external', 'paid_api')),
    paid_api_disabled_in_v1 INTEGER NOT NULL DEFAULT 1
        CHECK (paid_api_disabled_in_v1 = 1),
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
    PRIMARY KEY (bot_id, version)
);

-- 3. Room-narrowed effective bot grants, distinct from bot declared capabilities.
CREATE TABLE bot_room_grants (
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    bot_id TEXT NOT NULL
        REFERENCES bots(bot_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    policy_revision INTEGER NOT NULL DEFAULT 0
        CHECK (policy_revision >= 0),
    granted_capabilities_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(granted_capabilities_json)
            AND json_type(granted_capabilities_json) = 'array'
        ),
    denied_capabilities_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(denied_capabilities_json)
            AND json_type(denied_capabilities_json) = 'array'
        ),
    allowed_tool_ids_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(allowed_tool_ids_json)
            AND json_type(allowed_tool_ids_json) = 'array'
        ),
    effective_processing_policy_json TEXT NOT NULL
        CHECK (
            json_valid(effective_processing_policy_json)
            AND json_type(effective_processing_policy_json) = 'object'
        ),
    personal_resource_access_granted INTEGER NOT NULL DEFAULT 0
        CHECK (personal_resource_access_granted IN (0, 1)),
    private_publish_permission_granted INTEGER NOT NULL DEFAULT 0
        CHECK (private_publish_permission_granted IN (0, 1)),
    granted_by_principal_id TEXT NOT NULL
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
        ),
    PRIMARY KEY (room_id, bot_id)
);

CREATE INDEX bot_room_grants_bot_idx
ON bot_room_grants(bot_id, room_id);

-- 4. Durable runtime BotRuns with monotonic execution generations, budgets and recovery state.
CREATE TABLE bot_runs (
    run_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(run_id) BETWEEN 1 AND 128
            AND instr(run_id, char(0)) = 0
            AND run_id GLOB '[a-z]*'
            AND run_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    turn_id TEXT NOT NULL
        CHECK (
            length(turn_id) BETWEEN 1 AND 128
            AND instr(turn_id, char(0)) = 0
            AND turn_id GLOB '[a-z]*'
            AND turn_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    bot_id TEXT NOT NULL,
    bot_version INTEGER NOT NULL
        CHECK (bot_version >= 1),
    bot_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    initiating_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    parent_run_id TEXT
        CHECK (
            parent_run_id IS NULL
            OR (
                length(parent_run_id) BETWEEN 1 AND 128
                AND instr(parent_run_id, char(0)) = 0
                AND parent_run_id GLOB '[a-z]*'
                AND parent_run_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    root_run_id TEXT NOT NULL
        CHECK (
            length(root_run_id) BETWEEN 1 AND 128
            AND instr(root_run_id, char(0)) = 0
            AND root_run_id GLOB '[a-z]*'
            AND root_run_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK (
            status IN (
                'queued',
                'running',
                'awaiting_approval',
                'completed',
                'failed',
                'cancelled',
                'timed_out',
                'interrupted'
            )
        ),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    execution_generation INTEGER NOT NULL DEFAULT 1
        CHECK (execution_generation >= 1),
    execution_mode TEXT NOT NULL DEFAULT 'synthetic'
        CHECK (execution_mode IN ('synthetic', 'live')),
    selected_harness_id TEXT NOT NULL
        CHECK (
            length(selected_harness_id) BETWEEN 1 AND 128
            AND instr(selected_harness_id, char(0)) = 0
            AND selected_harness_id GLOB '[a-z]*'
            AND selected_harness_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    actual_harness_id TEXT
        CHECK (
            actual_harness_id IS NULL
            OR (
                length(actual_harness_id) BETWEEN 1 AND 128
                AND instr(actual_harness_id, char(0)) = 0
                AND actual_harness_id GLOB '[a-z]*'
                AND actual_harness_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    selected_model_id TEXT NOT NULL
        CHECK (
            length(trim(selected_model_id, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(selected_model_id) <= 128
        ),
    actual_model_id TEXT
        CHECK (
            actual_model_id IS NULL
            OR (
                length(trim(actual_model_id, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
                AND length(actual_model_id) <= 128
            )
        ),
    destination_kind TEXT NOT NULL DEFAULT 'local'
        CHECK (destination_kind IN ('local', 'external', 'paid_api')),
    destination_json TEXT NOT NULL
        CHECK (
            json_valid(destination_json)
            AND json_type(destination_json) = 'object'
        ),
    policy_revision INTEGER NOT NULL DEFAULT 0
        CHECK (policy_revision >= 0),
    remaining_time_ms INTEGER NOT NULL
        CHECK (remaining_time_ms BETWEEN 0 AND 120000),
    remaining_tokens INTEGER NOT NULL
        CHECK (remaining_tokens >= 0),
    remaining_tool_calls INTEGER NOT NULL
        CHECK (remaining_tool_calls >= 0),
    remaining_handoffs INTEGER NOT NULL
        CHECK (remaining_handoffs >= 0),
    elapsed_ms INTEGER NOT NULL DEFAULT 0
        CHECK (elapsed_ms >= 0),
    tokens_used INTEGER NOT NULL DEFAULT 0
        CHECK (tokens_used >= 0),
    tool_calls_used INTEGER NOT NULL DEFAULT 0
        CHECK (tool_calls_used >= 0),
    has_uncertain_external_effect INTEGER NOT NULL DEFAULT 0
        CHECK (has_uncertain_external_effect IN (0, 1)),
    completion_outcome TEXT
        CHECK (
            completion_outcome IS NULL
            OR completion_outcome IN (
                'complete',
                'partial',
                'failed_missing_evidence',
                'failed_missing_synthesis',
                'failed_provider',
                'failed_authorization',
                'failed_invalid_output',
                'failed_unavailable_selection',
                'cancelled',
                'timed_out',
                'interrupted_uncertain'
            )
        ),
    context_receipt_json TEXT
        CHECK (
            context_receipt_json IS NULL
            OR (
                json_valid(context_receipt_json)
                AND json_type(context_receipt_json) = 'object'
            )
        ),
    contribution_id TEXT
        CHECK (
            contribution_id IS NULL
            OR (
                length(contribution_id) BETWEEN 1 AND 128
                AND instr(contribution_id, char(0)) = 0
                AND contribution_id GLOB '[a-z]*'
                AND contribution_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    failure_code TEXT
        CHECK (
            failure_code IS NULL
            OR (
                length(failure_code) > 0
                AND failure_code GLOB '[a-z]*'
                AND failure_code NOT GLOB '*[^a-z0-9_.]*'
            )
        ),
    failure_detail TEXT
        CHECK (failure_detail IS NULL OR length(failure_detail) <= 240),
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
    UNIQUE (run_id, room_id),
    UNIQUE (run_id, turn_id, room_id),
    FOREIGN KEY (bot_id, bot_version)
        REFERENCES bot_versions(bot_id, version) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (parent_run_id, turn_id, room_id)
        REFERENCES bot_runs(run_id, turn_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (root_run_id, turn_id, room_id)
        REFERENCES bot_runs(run_id, turn_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    CHECK (
        (parent_run_id IS NULL AND root_run_id = run_id)
        OR (parent_run_id IS NOT NULL AND parent_run_id <> run_id)
    ),
    CHECK (
        (
            status IN ('completed', 'failed', 'cancelled', 'timed_out', 'interrupted')
            AND completed_at IS NOT NULL
        )
        OR (
            status IN ('queued', 'running', 'awaiting_approval')
            AND completed_at IS NULL
        )
    )
);

CREATE INDEX bot_runs_room_status_idx
ON bot_runs(room_id, status, updated_at);

CREATE INDEX bot_runs_turn_idx
ON bot_runs(turn_id, created_at);

CREATE INDEX bot_runs_root_idx
ON bot_runs(root_run_id, created_at);

CREATE INDEX bot_runs_bot_room_idx
ON bot_runs(room_id, bot_id, status);

-- 5. Durable execution leases fenced by BotRun execution_generation.
CREATE TABLE bot_run_leases (
    run_id TEXT NOT NULL PRIMARY KEY
        REFERENCES bot_runs(run_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    lease_owner TEXT NOT NULL
        CHECK (
            length(trim(lease_owner, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(lease_owner) <= 128
        ),
    execution_generation INTEGER NOT NULL
        CHECK (execution_generation >= 1),
    acquired_at TEXT NOT NULL
        CHECK (
            length(acquired_at) >= 20
            AND substr(acquired_at, 5, 1) = '-'
            AND substr(acquired_at, 8, 1) = '-'
            AND substr(acquired_at, 11, 1) = 'T'
            AND substr(acquired_at, 14, 1) = ':'
            AND substr(acquired_at, 17, 1) = ':'
            AND substr(acquired_at, -1, 1) = 'Z'
        ),
    heartbeat_at TEXT NOT NULL
        CHECK (
            length(heartbeat_at) >= 20
            AND substr(heartbeat_at, 5, 1) = '-'
            AND substr(heartbeat_at, 8, 1) = '-'
            AND substr(heartbeat_at, 11, 1) = 'T'
            AND substr(heartbeat_at, 14, 1) = ':'
            AND substr(heartbeat_at, 17, 1) = ':'
            AND substr(heartbeat_at, -1, 1) = 'Z'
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
    FOREIGN KEY (run_id, room_id)
        REFERENCES bot_runs(run_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT
);

CREATE INDEX bot_run_leases_expires_idx
ON bot_run_leases(expires_at);

CREATE INDEX bot_run_leases_room_idx
ON bot_run_leases(room_id, expires_at);

-- 6. Operator-approved versioned tool manifests (immutable contract; disablement preserves receipts).
CREATE TABLE tool_manifests (
    tool_id TEXT NOT NULL
        CHECK (
            length(tool_id) BETWEEN 1 AND 128
            AND instr(tool_id, char(0)) = 0
            AND tool_id GLOB '[a-z]*'
            AND tool_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    version TEXT NOT NULL
        CHECK (
            length(version) BETWEEN 1 AND 64
            AND instr(version, char(0)) = 0
            AND version GLOB '[A-Za-z0-9]*'
            AND version NOT GLOB '*[^A-Za-z0-9._+-]*'
        ),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    status TEXT NOT NULL DEFAULT 'enabled'
        CHECK (status IN ('enabled', 'disabled')),
    display_name TEXT NOT NULL
        CHECK (
            length(trim(display_name, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(display_name) <= 120
        ),
    description TEXT NOT NULL
        CHECK (
            length(trim(description, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(description) <= 500
        ),
    effect_class TEXT NOT NULL
        CHECK (effect_class IN ('read_only', 'derived_calculation')),
    required_scopes_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(required_scopes_json)
            AND json_type(required_scopes_json) = 'array'
        ),
    service_dependencies_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(service_dependencies_json)
            AND json_type(service_dependencies_json) = 'array'
        ),
    allowed_destinations_json TEXT NOT NULL
        CHECK (
            json_valid(allowed_destinations_json)
            AND json_type(allowed_destinations_json) = 'array'
            AND json_array_length(allowed_destinations_json) >= 1
        ),
    approval_required INTEGER NOT NULL DEFAULT 0
        CHECK (approval_required IN (0, 1)),
    input_schema_digest TEXT NOT NULL
        CHECK (
            length(input_schema_digest) = 64
            AND input_schema_digest NOT GLOB '*[^0-9a-f]*'
        ),
    output_schema_digest TEXT NOT NULL
        CHECK (
            length(output_schema_digest) = 64
            AND output_schema_digest NOT GLOB '*[^0-9a-f]*'
        ),
    input_schema_summary TEXT NOT NULL
        CHECK (
            length(trim(input_schema_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(input_schema_summary) <= 1000
        ),
    output_schema_summary TEXT NOT NULL
        CHECK (
            length(trim(output_schema_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(output_schema_summary) <= 1000
        ),
    resource_limits_json TEXT NOT NULL
        CHECK (
            json_valid(resource_limits_json)
            AND json_type(resource_limits_json) = 'object'
        ),
    container_isolation_required INTEGER NOT NULL DEFAULT 1
        CHECK (container_isolation_required = 1),
    approved_by_principal_id TEXT NOT NULL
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
    disabled_at TEXT
        CHECK (
            disabled_at IS NULL
            OR (
                length(disabled_at) >= 20
                AND substr(disabled_at, 5, 1) = '-'
                AND substr(disabled_at, 8, 1) = '-'
                AND substr(disabled_at, 11, 1) = 'T'
                AND substr(disabled_at, 14, 1) = ':'
                AND substr(disabled_at, 17, 1) = ':'
                AND substr(disabled_at, -1, 1) = 'Z'
            )
        ),
    PRIMARY KEY (tool_id, version),
    CHECK (
        (status = 'disabled' AND disabled_at IS NOT NULL)
        OR (status = 'enabled' AND disabled_at IS NULL)
    )
);

CREATE INDEX tool_manifests_status_idx
ON tool_manifests(status, tool_id, version);

-- 7. Sanitized brokered tool-call receipts (no raw streams, credentials or private reasoning).
CREATE TABLE tool_calls (
    tool_call_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(tool_call_id) BETWEEN 1 AND 128
            AND instr(tool_call_id, char(0)) = 0
            AND tool_call_id GLOB '[a-z]*'
            AND tool_call_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    run_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    bot_id TEXT NOT NULL,
    bot_version INTEGER NOT NULL
        CHECK (bot_version >= 1),
    tool_id TEXT NOT NULL,
    tool_version TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'requested'
        CHECK (
            status IN (
                'requested',
                'awaiting_approval',
                'authorized',
                'running',
                'completed',
                'denied',
                'failed',
                'cancelled',
                'timed_out',
                'uncertain'
            )
        ),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    execution_generation INTEGER NOT NULL
        CHECK (execution_generation >= 1),
    execution_mode TEXT NOT NULL DEFAULT 'synthetic'
        CHECK (execution_mode IN ('synthetic', 'live')),
    canonical_args_digest TEXT NOT NULL
        CHECK (
            length(canonical_args_digest) = 64
            AND canonical_args_digest NOT GLOB '*[^0-9a-f]*'
        ),
    safe_input_summary TEXT NOT NULL
        CHECK (
            length(trim(safe_input_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(safe_input_summary) <= 500
        ),
    outcome_summary TEXT
        CHECK (outcome_summary IS NULL OR length(outcome_summary) <= 500),
    approval_id TEXT
        CHECK (
            approval_id IS NULL
            OR (
                length(approval_id) BETWEEN 1 AND 128
                AND instr(approval_id, char(0)) = 0
                AND approval_id GLOB '[a-z]*'
                AND approval_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    evidence_ids_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(evidence_ids_json)
            AND json_type(evidence_ids_json) = 'array'
        ),
    calculation_lineage_json TEXT
        CHECK (
            calculation_lineage_json IS NULL
            OR (
                json_valid(calculation_lineage_json)
                AND json_type(calculation_lineage_json) = 'object'
            )
        ),
    isolation_json TEXT NOT NULL
        CHECK (
            json_valid(isolation_json)
            AND json_type(isolation_json) = 'object'
        ),
    tokens_used INTEGER NOT NULL DEFAULT 0
        CHECK (tokens_used >= 0),
    duration_ms INTEGER NOT NULL DEFAULT 0
        CHECK (duration_ms >= 0),
    estimated_cost_micros INTEGER NOT NULL DEFAULT 0
        CHECK (estimated_cost_micros >= 0),
    currency TEXT NOT NULL DEFAULT 'USD'
        CHECK (length(currency) = 3 AND currency NOT GLOB '*[^A-Z]*'),
    quota_bucket TEXT
        CHECK (quota_bucket IS NULL OR length(quota_bucket) <= 64),
    post_revocation_redacted INTEGER NOT NULL DEFAULT 0
        CHECK (post_revocation_redacted IN (0, 1)),
    warnings_json TEXT NOT NULL DEFAULT '[]'
        CHECK (
            json_valid(warnings_json)
            AND json_type(warnings_json) = 'array'
        ),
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
    UNIQUE (tool_call_id, run_id, room_id),
    FOREIGN KEY (run_id, turn_id, room_id)
        REFERENCES bot_runs(run_id, turn_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (bot_id, bot_version)
        REFERENCES bot_versions(bot_id, version) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (tool_id, tool_version)
        REFERENCES tool_manifests(tool_id, version) ON UPDATE RESTRICT ON DELETE RESTRICT,
    CHECK (
        (
            status IN ('completed', 'denied', 'failed', 'cancelled', 'timed_out', 'uncertain')
            AND completed_at IS NOT NULL
        )
        OR (
            status IN ('requested', 'awaiting_approval', 'authorized', 'running')
            AND completed_at IS NULL
        )
    )
);

CREATE INDEX tool_calls_run_idx
ON tool_calls(run_id, requested_at);

CREATE INDEX tool_calls_room_status_idx
ON tool_calls(room_id, status, requested_at);

CREATE INDEX tool_calls_tool_version_idx
ON tool_calls(tool_id, tool_version);

-- 8. Single-use invocation-bound tool-execution approvals (max_uses = 1; human authorizers only).
CREATE TABLE approvals (
    approval_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(approval_id) BETWEEN 1 AND 128
            AND instr(approval_id, char(0)) = 0
            AND approval_id GLOB '[a-z]*'
            AND approval_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    binding_ref TEXT NOT NULL UNIQUE
        CHECK (
            length(binding_ref) BETWEEN 1 AND 128
            AND instr(binding_ref, char(0)) = 0
            AND binding_ref GLOB '[a-z]*'
            AND binding_ref NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT NOT NULL
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    turn_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    tool_call_id TEXT NOT NULL,
    requester_bot_id TEXT NOT NULL,
    requester_bot_version INTEGER NOT NULL
        CHECK (requester_bot_version >= 1),
    requester_display_name TEXT NOT NULL
        CHECK (
            length(trim(requester_display_name, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(requester_display_name) <= 120
        ),
    owner_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    acting_principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    tool_id TEXT NOT NULL,
    tool_version TEXT NOT NULL,
    canonical_args_digest TEXT NOT NULL
        CHECK (
            length(canonical_args_digest) = 64
            AND canonical_args_digest NOT GLOB '*[^0-9a-f]*'
        ),
    target_resource_id TEXT NOT NULL
        CHECK (
            length(target_resource_id) BETWEEN 1 AND 128
            AND instr(target_resource_id, char(0)) = 0
            AND target_resource_id GLOB '[a-z]*'
            AND target_resource_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    disclosure_audience_kind TEXT NOT NULL
        CHECK (disclosure_audience_kind IN ('private_owner', 'room')),
    disclosure_principal_id TEXT
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    disclosure_room_id TEXT
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    destination_kind TEXT NOT NULL
        CHECK (destination_kind IN ('local', 'external', 'paid_api')),
    destination_json TEXT NOT NULL
        CHECK (
            json_valid(destination_json)
            AND json_type(destination_json) = 'object'
        ),
    policy_revision INTEGER NOT NULL
        CHECK (policy_revision >= 0),
    max_uses INTEGER NOT NULL DEFAULT 1
        CHECK (max_uses = 1),
    uses_consumed INTEGER NOT NULL DEFAULT 0
        CHECK (uses_consumed IN (0, 1)),
    purpose TEXT NOT NULL
        CHECK (
            length(trim(purpose, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(purpose) <= 400
        ),
    action_summary TEXT NOT NULL
        CHECK (
            length(trim(action_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(action_summary) <= 240
        ),
    affected_resource_summary TEXT NOT NULL
        CHECK (
            length(trim(affected_resource_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(affected_resource_summary) <= 240
        ),
    safe_input_summary TEXT NOT NULL
        CHECK (
            length(trim(safe_input_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(safe_input_summary) <= 500
        ),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'approved', 'denied', 'cancelled', 'expired', 'consumed')),
    revision INTEGER NOT NULL DEFAULT 1
        CHECK (revision >= 1),
    authorizer_principal_id TEXT
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    decision TEXT
        CHECK (decision IS NULL OR decision IN ('approve', 'deny')),
    decision_policy_revision INTEGER
        CHECK (decision_policy_revision IS NULL OR decision_policy_revision >= 0),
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
    FOREIGN KEY (run_id, turn_id, room_id)
        REFERENCES bot_runs(run_id, turn_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (tool_call_id, run_id, room_id)
        REFERENCES tool_calls(tool_call_id, run_id, room_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (requester_bot_id, requester_bot_version)
        REFERENCES bot_versions(bot_id, version) ON UPDATE RESTRICT ON DELETE RESTRICT,
    FOREIGN KEY (tool_id, tool_version)
        REFERENCES tool_manifests(tool_id, version) ON UPDATE RESTRICT ON DELETE RESTRICT,
    CHECK (
        (
            disclosure_audience_kind = 'private_owner'
            AND disclosure_principal_id IS NOT NULL
            AND disclosure_room_id IS NULL
        )
        OR (
            disclosure_audience_kind = 'room'
            AND disclosure_room_id IS NOT NULL
            AND disclosure_principal_id IS NULL
        )
    ),
    CHECK (
        (
            status = 'pending'
            AND uses_consumed = 0
            AND authorizer_principal_id IS NULL
            AND decision IS NULL
            AND decision_policy_revision IS NULL
            AND decided_at IS NULL
        )
        OR (
            status = 'approved'
            AND uses_consumed = 0
            AND authorizer_principal_id IS NOT NULL
            AND decision IS NOT NULL
            AND decision = 'approve'
            AND decision_policy_revision IS NOT NULL
            AND decision_policy_revision = policy_revision
            AND decided_at IS NOT NULL
        )
        OR (
            status = 'denied'
            AND uses_consumed = 0
            AND authorizer_principal_id IS NOT NULL
            AND decision IS NOT NULL
            AND decision = 'deny'
            AND decision_policy_revision IS NOT NULL
            AND decision_policy_revision = policy_revision
            AND decided_at IS NOT NULL
        )
        OR (
            status = 'consumed'
            AND uses_consumed = 1
            AND authorizer_principal_id IS NOT NULL
            AND decision IS NOT NULL
            AND decision = 'approve'
            AND decision_policy_revision IS NOT NULL
            AND decision_policy_revision = policy_revision
            AND decided_at IS NOT NULL
        )
        OR (
            status IN ('cancelled', 'expired')
            AND uses_consumed = 0
            AND (
                (
                    authorizer_principal_id IS NULL
                    AND decision IS NULL
                    AND decision_policy_revision IS NULL
                    AND decided_at IS NULL
                )
                OR (
                    authorizer_principal_id IS NOT NULL
                    AND decision IS NOT NULL
                    AND decision = 'approve'
                    AND decision_policy_revision IS NOT NULL
                    AND decision_policy_revision = policy_revision
                    AND decided_at IS NOT NULL
                )
            )
        )
    )
);

CREATE INDEX approvals_owner_status_idx
ON approvals(owner_principal_id, status, expires_at);

CREATE INDEX approvals_room_run_idx
ON approvals(room_id, run_id, status);

CREATE INDEX approvals_tool_call_idx
ON approvals(tool_call_id);

-- 9. Separate append-only redacted runtime audit records.
CREATE TABLE runtime_audit_records (
    audit_event_id TEXT NOT NULL PRIMARY KEY
        CHECK (
            length(audit_event_id) BETWEEN 1 AND 128
            AND instr(audit_event_id, char(0)) = 0
            AND audit_event_id GLOB '[a-z]*'
            AND audit_event_id NOT GLOB '*[^a-z0-9._-]*'
        ),
    room_id TEXT
        REFERENCES rooms(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    principal_id TEXT NOT NULL
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    authorizer_principal_id TEXT
        REFERENCES principals(id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    bot_id TEXT
        REFERENCES bots(bot_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    bot_version INTEGER
        CHECK (bot_version IS NULL OR bot_version >= 1),
    run_id TEXT
        REFERENCES bot_runs(run_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    execution_generation INTEGER
        CHECK (execution_generation IS NULL OR execution_generation >= 1),
    tool_id TEXT
        CHECK (
            tool_id IS NULL
            OR (
                length(tool_id) BETWEEN 1 AND 128
                AND instr(tool_id, char(0)) = 0
                AND tool_id GLOB '[a-z]*'
                AND tool_id NOT GLOB '*[^a-z0-9._-]*'
            )
        ),
    tool_version TEXT
        CHECK (
            tool_version IS NULL
            OR (
                length(tool_version) BETWEEN 1 AND 64
                AND instr(tool_version, char(0)) = 0
                AND tool_version GLOB '[A-Za-z0-9]*'
                AND tool_version NOT GLOB '*[^A-Za-z0-9._+-]*'
            )
        ),
    tool_call_id TEXT
        REFERENCES tool_calls(tool_call_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    approval_id TEXT
        REFERENCES approvals(approval_id) ON UPDATE RESTRICT ON DELETE RESTRICT,
    action_kind TEXT NOT NULL
        CHECK (
            action_kind IN (
                'bot_registered',
                'bot_version_published',
                'bot_status_changed',
                'run_started',
                'run_transitioned',
                'run_cancelled',
                'run_recovered',
                'tool_manifest_registered',
                'tool_manifest_status_changed',
                'tool_call_requested',
                'tool_call_authorized',
                'tool_call_denied',
                'tool_call_completed',
                'tool_call_failed',
                'approval_requested',
                'approval_decided',
                'approval_consumed',
                'approval_rejected',
                'disclosure_checked',
                'output_validated',
                'output_rejected'
            )
        ),
    policy_decision TEXT NOT NULL
        CHECK (policy_decision IN ('allow', 'deny', 'require_approval', 'redact', 'fail_closed')),
    policy_revision INTEGER NOT NULL
        CHECK (policy_revision >= 0),
    outcome_code TEXT NOT NULL
        CHECK (
            length(outcome_code) > 0
            AND outcome_code GLOB '[a-z]*'
            AND outcome_code NOT GLOB '*[^a-z0-9_.]*'
        ),
    outcome_summary TEXT NOT NULL
        CHECK (
            length(trim(outcome_summary, ' ' || char(9) || char(10) || char(11) || char(12) || char(13))) > 0
            AND length(outcome_summary) <= 240
        ),
    redacted INTEGER NOT NULL DEFAULT 1
        CHECK (redacted = 1),
    occurred_at TEXT NOT NULL
        CHECK (
            length(occurred_at) >= 20
            AND substr(occurred_at, 5, 1) = '-'
            AND substr(occurred_at, 8, 1) = '-'
            AND substr(occurred_at, 11, 1) = 'T'
            AND substr(occurred_at, 14, 1) = ':'
            AND substr(occurred_at, 17, 1) = ':'
            AND substr(occurred_at, -1, 1) = 'Z'
        ),
    CHECK (bot_version IS NULL OR bot_id IS NOT NULL),
    CHECK (tool_version IS NULL OR tool_id IS NOT NULL),
    FOREIGN KEY (bot_id, bot_version)
        REFERENCES bot_versions(bot_id, version) ON UPDATE RESTRICT ON DELETE RESTRICT
);

CREATE INDEX runtime_audit_records_occurred_idx
ON runtime_audit_records(occurred_at, audit_event_id);

CREATE INDEX runtime_audit_records_room_idx
ON runtime_audit_records(room_id, occurred_at);

CREATE INDEX runtime_audit_records_run_idx
ON runtime_audit_records(run_id, occurred_at);

CREATE INDEX runtime_audit_records_principal_idx
ON runtime_audit_records(principal_id, occurred_at);

-- ============================================================================
-- Check & Immutability Triggers
-- ============================================================================

-- Bots: principal must be bot, operator must be human, identity immutable, monotonic versions/revisions.
CREATE TRIGGER bots_principals_kind_insert
BEFORE INSERT ON bots
WHEN (SELECT kind FROM principals WHERE id = NEW.principal_id) IS NOT 'bot'
    OR (SELECT kind FROM principals WHERE id = NEW.operator_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'bot requires a bot principal and a human operator principal');
END;

CREATE TRIGGER bots_immutable_identity_and_monotonic_update
BEFORE UPDATE ON bots
WHEN NEW.bot_id IS NOT OLD.bot_id
    OR NEW.principal_id IS NOT OLD.principal_id
    OR NEW.created_at IS NOT OLD.created_at
    OR (SELECT kind FROM principals WHERE id = NEW.operator_principal_id) IS NOT 'human'
    OR NEW.current_version < OLD.current_version
    OR NEW.revision < OLD.revision
    OR (
        NEW.current_version > OLD.current_version
        AND NOT EXISTS (
            SELECT 1
            FROM bot_versions
            WHERE bot_id = NEW.bot_id AND version = NEW.current_version
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'bot identity is immutable, operator must be human and version/revision must be monotonic');
END;

CREATE TRIGGER bots_no_delete
BEFORE DELETE ON bots
BEGIN
    SELECT RAISE(ABORT, 'bots cannot be deleted; disable them to preserve historical receipts');
END;

CREATE TRIGGER bots_no_replace_insert
BEFORE INSERT ON bots
WHEN EXISTS (
    SELECT 1 FROM bots WHERE bot_id = NEW.bot_id OR principal_id = NEW.principal_id
)
BEGIN
    SELECT RAISE(ABORT, 'bots cannot be overwritten via INSERT OR REPLACE');
END;

-- Bot versions: operator must be human; historical versions are strictly immutable and undeletable.
CREATE TRIGGER bot_versions_operator_is_human_insert
BEFORE INSERT ON bot_versions
WHEN (SELECT kind FROM principals WHERE id = NEW.operator_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'bot version operator must be a human principal');
END;

CREATE TRIGGER bot_versions_immutable_update
BEFORE UPDATE ON bot_versions
BEGIN
    SELECT RAISE(ABORT, 'historical bot versions are immutable and cannot be overwritten');
END;

CREATE TRIGGER bot_versions_immutable_delete
BEFORE DELETE ON bot_versions
BEGIN
    SELECT RAISE(ABORT, 'historical bot versions cannot be deleted');
END;

CREATE TRIGGER bot_versions_no_replace_insert
BEFORE INSERT ON bot_versions
WHEN EXISTS (
    SELECT 1 FROM bot_versions WHERE bot_id = NEW.bot_id AND version = NEW.version
)
BEGIN
    SELECT RAISE(ABORT, 'historical bot versions are immutable and cannot be replaced');
END;

-- Room bot grants: only a human principal may grant or narrow permissions; policy_revision monotonic.
CREATE TRIGGER bot_room_grants_granter_is_human_insert
BEFORE INSERT ON bot_room_grants
WHEN (SELECT kind FROM principals WHERE id = NEW.granted_by_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'bot room grants require a human granter principal');
END;

CREATE TRIGGER bot_room_grants_granter_is_human_update
BEFORE UPDATE ON bot_room_grants
WHEN NEW.room_id IS NOT OLD.room_id
    OR NEW.bot_id IS NOT OLD.bot_id
    OR NEW.policy_revision < OLD.policy_revision
    OR (SELECT kind FROM principals WHERE id = NEW.granted_by_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'bot room grant identity is immutable, granter must be human and policy_revision monotonic');
END;

CREATE TRIGGER bot_room_grants_no_replace_insert
BEFORE INSERT ON bot_room_grants
WHEN EXISTS (
    SELECT 1 FROM bot_room_grants WHERE room_id = NEW.room_id AND bot_id = NEW.bot_id
)
BEGIN
    SELECT RAISE(ABORT, 'bot room grants cannot be overwritten via INSERT OR REPLACE');
END;

-- Bot runs: verify bot/human principals, parent/root lineage, monotonic generations/revisions,
-- non-expanding remaining budgets and strict finite-state transitions.
CREATE TRIGGER bot_runs_principals_and_bot_match_insert
BEFORE INSERT ON bot_runs
WHEN (SELECT principal_id FROM bots WHERE bot_id = NEW.bot_id) IS NOT NEW.bot_principal_id
    OR (SELECT kind FROM principals WHERE id = NEW.bot_principal_id) IS NOT 'bot'
    OR (SELECT kind FROM principals WHERE id = NEW.initiating_principal_id) IS NOT 'human'
    OR (
        NEW.parent_run_id IS NOT NULL
        AND NEW.root_run_id IS NOT (
            SELECT root_run_id
            FROM bot_runs
            WHERE run_id = NEW.parent_run_id
              AND turn_id = NEW.turn_id
              AND room_id = NEW.room_id
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'bot run must reference a matching bot principal, human initiator and valid root lineage');
END;

CREATE TRIGGER bot_runs_immutable_and_monotonic_update
BEFORE UPDATE ON bot_runs
WHEN NEW.run_id IS NOT OLD.run_id
    OR NEW.turn_id IS NOT OLD.turn_id
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.bot_id IS NOT OLD.bot_id
    OR NEW.bot_version IS NOT OLD.bot_version
    OR NEW.bot_principal_id IS NOT OLD.bot_principal_id
    OR NEW.initiating_principal_id IS NOT OLD.initiating_principal_id
    OR NEW.parent_run_id IS NOT OLD.parent_run_id
    OR NEW.root_run_id IS NOT OLD.root_run_id
    OR NEW.execution_mode IS NOT OLD.execution_mode
    OR NEW.selected_harness_id IS NOT OLD.selected_harness_id
    OR NEW.selected_model_id IS NOT OLD.selected_model_id
    OR NEW.destination_kind IS NOT OLD.destination_kind
    OR NEW.destination_json IS NOT OLD.destination_json
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.policy_revision < OLD.policy_revision
    OR NEW.revision < OLD.revision
    OR NEW.execution_generation < OLD.execution_generation
    OR NEW.elapsed_ms < OLD.elapsed_ms
    OR NEW.tokens_used < OLD.tokens_used
    OR NEW.tool_calls_used < OLD.tool_calls_used
    OR NEW.remaining_time_ms > OLD.remaining_time_ms
    OR NEW.remaining_tokens > OLD.remaining_tokens
    OR NEW.remaining_tool_calls > OLD.remaining_tool_calls
    OR NEW.remaining_handoffs > OLD.remaining_handoffs
    OR NEW.has_uncertain_external_effect < OLD.has_uncertain_external_effect
    OR (
        OLD.status IN ('completed', 'failed', 'cancelled', 'timed_out', 'interrupted')
        AND (
            NEW.status IS NOT OLD.status
            OR NEW.completed_at IS NOT OLD.completed_at
            OR NEW.completion_outcome IS NOT OLD.completion_outcome
            OR NEW.failure_code IS NOT OLD.failure_code
            OR NEW.failure_detail IS NOT OLD.failure_detail
            OR NEW.context_receipt_json IS NOT OLD.context_receipt_json
            OR NEW.contribution_id IS NOT OLD.contribution_id
            OR NEW.actual_harness_id IS NOT OLD.actual_harness_id
            OR NEW.actual_model_id IS NOT OLD.actual_model_id
            OR NEW.started_at IS NOT OLD.started_at
            OR NEW.remaining_time_ms IS NOT OLD.remaining_time_ms
            OR NEW.remaining_tokens IS NOT OLD.remaining_tokens
            OR NEW.remaining_tool_calls IS NOT OLD.remaining_tool_calls
            OR NEW.remaining_handoffs IS NOT OLD.remaining_handoffs
            OR NEW.elapsed_ms IS NOT OLD.elapsed_ms
            OR NEW.tokens_used IS NOT OLD.tokens_used
            OR NEW.tool_calls_used IS NOT OLD.tool_calls_used
            OR NEW.has_uncertain_external_effect IS NOT OLD.has_uncertain_external_effect
            OR NEW.policy_revision IS NOT OLD.policy_revision
        )
    )
    OR (
        OLD.status = 'queued'
        AND NEW.status IN ('awaiting_approval', 'completed')
    )
    OR (
        OLD.status = 'running'
        AND NEW.status = 'queued'
    )
    OR (
        OLD.status = 'awaiting_approval'
        AND NEW.status IN ('queued', 'completed')
    )
    OR (
        OLD.status IN ('queued', 'running', 'awaiting_approval')
        AND NEW.status IN ('cancelled', 'timed_out', 'interrupted')
        AND NEW.execution_generation <= OLD.execution_generation
    )
BEGIN
    SELECT RAISE(ABORT, 'bot run identity and terminal outcomes are immutable, budgets cannot expand and transitions/generations must be monotonic');
END;

CREATE TRIGGER bot_runs_no_replace_insert
BEFORE INSERT ON bot_runs
WHEN EXISTS (
    SELECT 1 FROM bot_runs WHERE run_id = NEW.run_id
)
BEGIN
    SELECT RAISE(ABORT, 'bot runs cannot be overwritten via INSERT OR REPLACE');
END;

-- Execution leases: must match active BotRun generation and never regress.
CREATE TRIGGER bot_run_leases_generation_match_insert
BEFORE INSERT ON bot_run_leases
WHEN NEW.execution_generation IS NOT (
        SELECT execution_generation FROM bot_runs WHERE run_id = NEW.run_id
    )
    OR (SELECT status FROM bot_runs WHERE run_id = NEW.run_id)
        NOT IN ('queued', 'running', 'awaiting_approval')
BEGIN
    SELECT RAISE(ABORT, 'bot run lease must match the current execution_generation of an active run');
END;

CREATE TRIGGER bot_run_leases_generation_monotonic_update
BEFORE UPDATE ON bot_run_leases
WHEN NEW.run_id IS NOT OLD.run_id
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.execution_generation < OLD.execution_generation
    OR NEW.execution_generation IS NOT (
        SELECT execution_generation FROM bot_runs WHERE run_id = NEW.run_id
    )
    OR (SELECT status FROM bot_runs WHERE run_id = NEW.run_id)
        NOT IN ('queued', 'running', 'awaiting_approval')
BEGIN
    SELECT RAISE(ABORT, 'bot run lease must remain bound to an active run at its current execution_generation');
END;

CREATE TRIGGER bot_run_leases_no_replace_insert
BEFORE INSERT ON bot_run_leases
WHEN EXISTS (
    SELECT 1 FROM bot_run_leases WHERE run_id = NEW.run_id
)
BEGIN
    SELECT RAISE(ABORT, 'bot run leases cannot be overwritten via INSERT OR REPLACE');
END;

-- Tool manifests: human operator approval; contract fields immutable; undeletable.
CREATE TRIGGER tool_manifests_approver_is_human_insert
BEFORE INSERT ON tool_manifests
WHEN (SELECT kind FROM principals WHERE id = NEW.approved_by_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'tool manifest approval requires a human principal');
END;

CREATE TRIGGER tool_manifests_immutable_contract_update
BEFORE UPDATE ON tool_manifests
WHEN NEW.tool_id IS NOT OLD.tool_id
    OR NEW.version IS NOT OLD.version
    OR NEW.display_name IS NOT OLD.display_name
    OR NEW.description IS NOT OLD.description
    OR NEW.effect_class IS NOT OLD.effect_class
    OR NEW.required_scopes_json IS NOT OLD.required_scopes_json
    OR NEW.service_dependencies_json IS NOT OLD.service_dependencies_json
    OR NEW.allowed_destinations_json IS NOT OLD.allowed_destinations_json
    OR NEW.approval_required IS NOT OLD.approval_required
    OR NEW.input_schema_digest IS NOT OLD.input_schema_digest
    OR NEW.output_schema_digest IS NOT OLD.output_schema_digest
    OR NEW.input_schema_summary IS NOT OLD.input_schema_summary
    OR NEW.output_schema_summary IS NOT OLD.output_schema_summary
    OR NEW.resource_limits_json IS NOT OLD.resource_limits_json
    OR NEW.container_isolation_required IS NOT OLD.container_isolation_required
    OR NEW.approved_by_principal_id IS NOT OLD.approved_by_principal_id
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.revision < OLD.revision
BEGIN
    SELECT RAISE(ABORT, 'tool manifest contract fields are immutable and revision must be monotonic');
END;

CREATE TRIGGER tool_manifests_immutable_delete
BEFORE DELETE ON tool_manifests
BEGIN
    SELECT RAISE(ABORT, 'tool manifests cannot be deleted; disable them to preserve historical receipts');
END;

CREATE TRIGGER tool_manifests_no_replace_insert
BEFORE INSERT ON tool_manifests
WHEN EXISTS (
    SELECT 1 FROM tool_manifests WHERE tool_id = NEW.tool_id AND version = NEW.version
)
BEGIN
    SELECT RAISE(ABORT, 'tool manifests are immutable and cannot be overwritten via INSERT OR REPLACE');
END;

-- Tool calls: bot version, execution mode, active run and current generation must match owning BotRun;
-- immutable identity/args and locked terminal receipts (except monotonic post-revocation redaction).
CREATE TRIGGER tool_calls_bot_matches_run_insert
BEFORE INSERT ON tool_calls
WHEN NEW.bot_id IS NOT (
        SELECT bot_id FROM bot_runs WHERE run_id = NEW.run_id AND turn_id = NEW.turn_id AND room_id = NEW.room_id
    )
    OR NEW.bot_version IS NOT (
        SELECT bot_version FROM bot_runs WHERE run_id = NEW.run_id AND turn_id = NEW.turn_id AND room_id = NEW.room_id
    )
    OR NEW.execution_mode IS NOT (
        SELECT execution_mode FROM bot_runs WHERE run_id = NEW.run_id AND turn_id = NEW.turn_id AND room_id = NEW.room_id
    )
    OR NEW.execution_generation IS NOT (
        SELECT execution_generation FROM bot_runs WHERE run_id = NEW.run_id AND turn_id = NEW.turn_id AND room_id = NEW.room_id
    )
    OR (
        SELECT status FROM bot_runs WHERE run_id = NEW.run_id AND turn_id = NEW.turn_id AND room_id = NEW.room_id
    ) NOT IN ('queued', 'running', 'awaiting_approval')
BEGIN
    SELECT RAISE(ABORT, 'tool call must match an active owning bot run at its current execution_generation');
END;

CREATE TRIGGER tool_calls_immutable_and_monotonic_update
BEFORE UPDATE ON tool_calls
WHEN NEW.tool_call_id IS NOT OLD.tool_call_id
    OR NEW.run_id IS NOT OLD.run_id
    OR NEW.turn_id IS NOT OLD.turn_id
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.bot_id IS NOT OLD.bot_id
    OR NEW.bot_version IS NOT OLD.bot_version
    OR NEW.tool_id IS NOT OLD.tool_id
    OR NEW.tool_version IS NOT OLD.tool_version
    OR NEW.execution_generation IS NOT OLD.execution_generation
    OR NEW.execution_mode IS NOT OLD.execution_mode
    OR NEW.canonical_args_digest IS NOT OLD.canonical_args_digest
    OR NEW.requested_at IS NOT OLD.requested_at
    OR NEW.revision < OLD.revision
    OR NEW.post_revocation_redacted < OLD.post_revocation_redacted
    OR (
        OLD.status IN ('completed', 'denied', 'failed', 'cancelled', 'timed_out', 'uncertain')
        AND (
            NEW.status IS NOT OLD.status
            OR NEW.safe_input_summary IS NOT OLD.safe_input_summary
            OR NEW.outcome_summary IS NOT OLD.outcome_summary
            OR NEW.approval_id IS NOT OLD.approval_id
            OR NEW.evidence_ids_json IS NOT OLD.evidence_ids_json
            OR NEW.calculation_lineage_json IS NOT OLD.calculation_lineage_json
            OR NEW.isolation_json IS NOT OLD.isolation_json
            OR NEW.tokens_used IS NOT OLD.tokens_used
            OR NEW.duration_ms IS NOT OLD.duration_ms
            OR NEW.estimated_cost_micros IS NOT OLD.estimated_cost_micros
            OR NEW.currency IS NOT OLD.currency
            OR NEW.quota_bucket IS NOT OLD.quota_bucket
            OR NEW.warnings_json IS NOT OLD.warnings_json
            OR NEW.started_at IS NOT OLD.started_at
            OR NEW.completed_at IS NOT OLD.completed_at
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'tool call binding and terminal receipt fields are immutable and revision/redaction must be monotonic');
END;

CREATE TRIGGER tool_calls_no_replace_insert
BEFORE INSERT ON tool_calls
WHEN EXISTS (
    SELECT 1 FROM tool_calls WHERE tool_call_id = NEW.tool_call_id
)
BEGIN
    SELECT RAISE(ABORT, 'tool calls cannot be overwritten via INSERT OR REPLACE');
END;

-- Approvals: human owner/authorizer/private-disclosure principals only, exact invocation binding,
-- immutable binding and review summaries, single-use monotonic transitions, and no deletion/replace.
CREATE TRIGGER approvals_human_principals_insert
BEFORE INSERT ON approvals
WHEN NEW.status = 'consumed'
    OR (SELECT kind FROM principals WHERE id = NEW.owner_principal_id) IS NOT 'human'
    OR (
        NEW.authorizer_principal_id IS NOT NULL
        AND (SELECT kind FROM principals WHERE id = NEW.authorizer_principal_id) IS NOT 'human'
    )
    OR (
        NEW.disclosure_principal_id IS NOT NULL
        AND (SELECT kind FROM principals WHERE id = NEW.disclosure_principal_id) IS NOT 'human'
    )
    OR (
        NEW.disclosure_audience_kind = 'private_owner'
        AND NEW.disclosure_principal_id IS NOT NEW.owner_principal_id
    )
    OR (
        NEW.disclosure_audience_kind = 'room'
        AND NEW.disclosure_room_id IS NOT NEW.room_id
    )
    OR NEW.requester_bot_id IS NOT (
        SELECT bot_id
        FROM tool_calls
        WHERE tool_call_id = NEW.tool_call_id AND run_id = NEW.run_id AND room_id = NEW.room_id
    )
    OR NEW.requester_bot_version IS NOT (
        SELECT bot_version
        FROM tool_calls
        WHERE tool_call_id = NEW.tool_call_id AND run_id = NEW.run_id AND room_id = NEW.room_id
    )
    OR NEW.tool_id IS NOT (
        SELECT tool_id
        FROM tool_calls
        WHERE tool_call_id = NEW.tool_call_id AND run_id = NEW.run_id AND room_id = NEW.room_id
    )
    OR NEW.tool_version IS NOT (
        SELECT tool_version
        FROM tool_calls
        WHERE tool_call_id = NEW.tool_call_id AND run_id = NEW.run_id AND room_id = NEW.room_id
    )
    OR NEW.canonical_args_digest IS NOT (
        SELECT canonical_args_digest
        FROM tool_calls
        WHERE tool_call_id = NEW.tool_call_id AND run_id = NEW.run_id AND room_id = NEW.room_id
    )
BEGIN
    SELECT RAISE(ABORT, 'approvals require human owner/authorizer, non-consumed initial state and exact tool-call invocation binding');
END;

CREATE TRIGGER approvals_human_authorizer_and_immutable_binding_update
BEFORE UPDATE ON approvals
WHEN (
        NEW.authorizer_principal_id IS NOT NULL
        AND (SELECT kind FROM principals WHERE id = NEW.authorizer_principal_id) IS NOT 'human'
    )
    OR NEW.approval_id IS NOT OLD.approval_id
    OR NEW.binding_ref IS NOT OLD.binding_ref
    OR NEW.room_id IS NOT OLD.room_id
    OR NEW.turn_id IS NOT OLD.turn_id
    OR NEW.run_id IS NOT OLD.run_id
    OR NEW.tool_call_id IS NOT OLD.tool_call_id
    OR NEW.requester_bot_id IS NOT OLD.requester_bot_id
    OR NEW.requester_bot_version IS NOT OLD.requester_bot_version
    OR NEW.requester_display_name IS NOT OLD.requester_display_name
    OR NEW.owner_principal_id IS NOT OLD.owner_principal_id
    OR NEW.acting_principal_id IS NOT OLD.acting_principal_id
    OR NEW.tool_id IS NOT OLD.tool_id
    OR NEW.tool_version IS NOT OLD.tool_version
    OR NEW.canonical_args_digest IS NOT OLD.canonical_args_digest
    OR NEW.target_resource_id IS NOT OLD.target_resource_id
    OR NEW.disclosure_audience_kind IS NOT OLD.disclosure_audience_kind
    OR NEW.disclosure_principal_id IS NOT OLD.disclosure_principal_id
    OR NEW.disclosure_room_id IS NOT OLD.disclosure_room_id
    OR NEW.destination_kind IS NOT OLD.destination_kind
    OR NEW.destination_json IS NOT OLD.destination_json
    OR NEW.policy_revision IS NOT OLD.policy_revision
    OR NEW.max_uses IS NOT OLD.max_uses
    OR NEW.purpose IS NOT OLD.purpose
    OR NEW.action_summary IS NOT OLD.action_summary
    OR NEW.affected_resource_summary IS NOT OLD.affected_resource_summary
    OR NEW.safe_input_summary IS NOT OLD.safe_input_summary
    OR NEW.expires_at IS NOT OLD.expires_at
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.revision < OLD.revision
    OR NEW.uses_consumed < OLD.uses_consumed
    OR (
        OLD.authorizer_principal_id IS NOT NULL
        AND (
            NEW.authorizer_principal_id IS NOT OLD.authorizer_principal_id
            OR NEW.decision IS NOT OLD.decision
            OR NEW.decision_policy_revision IS NOT OLD.decision_policy_revision
            OR NEW.decided_at IS NOT OLD.decided_at
        )
    )
    OR (
        OLD.status IN ('denied', 'cancelled', 'expired', 'consumed')
        AND NEW.status IS NOT OLD.status
    )
    OR (
        OLD.status = 'pending'
        AND NEW.status = 'consumed'
    )
    OR (
        OLD.status = 'approved'
        AND NEW.status IN ('pending', 'denied')
    )
BEGIN
    SELECT RAISE(ABORT, 'approval binding and decision are immutable, authorizer must be human and transitions monotonic');
END;

CREATE TRIGGER approvals_no_delete
BEFORE DELETE ON approvals
BEGIN
    SELECT RAISE(ABORT, 'approval records cannot be deleted');
END;

CREATE TRIGGER approvals_no_replace_insert
BEFORE INSERT ON approvals
WHEN EXISTS (
    SELECT 1 FROM approvals WHERE approval_id = NEW.approval_id OR binding_ref = NEW.binding_ref
)
BEGIN
    SELECT RAISE(ABORT, 'approval records cannot be overwritten via INSERT OR REPLACE');
END;

-- Runtime audit records: human authorizer when present; strictly append-only.
CREATE TRIGGER runtime_audit_records_authorizer_is_human_insert
BEFORE INSERT ON runtime_audit_records
WHEN NEW.authorizer_principal_id IS NOT NULL
    AND (SELECT kind FROM principals WHERE id = NEW.authorizer_principal_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'runtime audit authorizer must be a human principal');
END;

CREATE TRIGGER runtime_audit_records_append_only_update
BEFORE UPDATE ON runtime_audit_records
BEGIN
    SELECT RAISE(ABORT, 'runtime audit records are append-only and cannot be modified');
END;

CREATE TRIGGER runtime_audit_records_append_only_delete
BEFORE DELETE ON runtime_audit_records
BEGIN
    SELECT RAISE(ABORT, 'runtime audit records are append-only and cannot be deleted');
END;

CREATE TRIGGER runtime_audit_records_no_replace_insert
BEFORE INSERT ON runtime_audit_records
WHEN EXISTS (
    SELECT 1 FROM runtime_audit_records WHERE audit_event_id = NEW.audit_event_id
)
BEGIN
    SELECT RAISE(ABORT, 'runtime audit records are append-only and cannot be overwritten via INSERT OR REPLACE');
END;
