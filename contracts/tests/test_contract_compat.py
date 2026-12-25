#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "pyyaml>=6.0",
#   "pytest>=9.0",
#   "jsonschema>=4.20",
#   "openapi-spec-validator>=0.7",
#   "referencing>=0.35",
#   "rfc3339-validator>=0.1.2",
# ]
# ///
"""Acceptance and rejection tests for v1 additive compatibility & major-version rules."""

from __future__ import annotations

import contextlib
import io
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any
from unittest import mock

import pytest
import yaml

CONTRACTS_DIR = Path(__file__).resolve().parents[1]
REPOSITORY_ROOT = CONTRACTS_DIR.parent
if str(CONTRACTS_DIR) not in sys.path:
    sys.path.insert(0, str(CONTRACTS_DIR))

import check_compat  # noqa: E402
import validate  # noqa: E402


def _make_fixture_repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    contracts = root / "contracts"
    contracts.mkdir(parents=True)
    for name in ("openapi.yaml", "events.yaml", "v1-baseline.json"):
        shutil.copyfile(CONTRACTS_DIR / name, contracts / name)
    return root


def _load_openapi(root: Path) -> dict[str, Any]:
    return yaml.safe_load((root / "contracts" / "openapi.yaml").read_text(encoding="utf-8"))


def _save_openapi(root: Path, doc: dict[str, Any]) -> None:
    (root / "contracts" / "openapi.yaml").write_text(
        yaml.safe_dump(doc, sort_keys=False), encoding="utf-8"
    )


def _load_events(root: Path) -> dict[str, Any]:
    return yaml.safe_load((root / "contracts" / "events.yaml").read_text(encoding="utf-8"))


def _save_events(root: Path, doc: dict[str, Any]) -> None:
    (root / "contracts" / "events.yaml").write_text(
        yaml.safe_dump(doc, sort_keys=False), encoding="utf-8"
    )


def _run_cli(args: list[str]) -> tuple[int, str, str]:
    stdout = io.StringIO()
    stderr = io.StringIO()
    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
        code = check_compat.main(args)
    return code, stdout.getvalue(), stderr.getvalue()


def _migrate_to_v2(root: Path) -> tuple[dict[str, Any], dict[str, Any]]:
    """Migrate a fixture repo's OpenAPI + SSE specs cleanly from v1 to v2."""
    openapi_text = (root / "contracts" / "openapi.yaml").read_text(encoding="utf-8")
    openapi_text = (
        openapi_text.replace("/api/v1", "/api/v2")
        .replace("terminalq-sse-v1", "terminalq-sse-v2")
    )
    openapi_doc = yaml.safe_load(openapi_text)
    openapi_doc["info"]["version"] = "2.0.0"

    events_text = (root / "contracts" / "events.yaml").read_text(encoding="utf-8")
    events_text = (
        events_text.replace("/api/v1", "/api/v2")
        .replace("terminalq-sse-v1", "terminalq-sse-v2")
    )
    events_doc = yaml.safe_load(events_text)
    events_doc["version"] = 2

    _save_openapi(root, openapi_doc)
    _save_events(root, events_doc)
    return openapi_doc, events_doc


# ---------------------------------------------------------------------------
# Baseline unchanged and CLI shell script execution
# ---------------------------------------------------------------------------


EXPECTED_REPO_ADDITIVE_COUNT = 397


def test_repository_baseline_is_compatible_and_additive() -> None:
    report = check_compat.check_compatibility(REPOSITORY_ROOT)

    assert report["compatible"] is True
    assert report["status"] == "compatible-additive"
    assert report["baseline_version"] == "1.0.0"
    assert report["candidate_version"] == "1.0.0"
    assert report["baseline_digest"] == validate.BASELINE_DIGEST
    assert report["requires_major_bump"] is False
    assert report["major_version_guidance"] is None
    assert report["breaking_changes"] == []
    assert report["summary"]["additive_count"] == EXPECTED_REPO_ADDITIVE_COUNT
    targets = {entry["target"] for entry in report["additive_changes"]}
    assert "roomMandateUpdate" in targets
    assert "sse:event:mandate.updated" in targets
    assert "roomsCreate" in targets
    assert "roomTurnGet" in targets
    assert "sse:event:room.archived" in targets
    assert "sse:event:bot.run.updated" in targets
    assert "sse:event:read.state.updated" in targets
    assert "botsCreate" in targets
    assert "roomRunsList" in targets
    assert "roomRunGet" in targets
    assert "toolsCreate" in targets
    assert "roomToolCallGet" in targets
    assert "meApprovalsList" in targets
    assert "meApprovalDecide" in targets
    assert "auditEventsList" in targets
    assert "sse:event:botrun.status" in targets
    assert "sse:event:toolcall.status" in targets
    assert "sse:event:approval.requested" in targets
    assert "sse:event:approval.resolved" in targets
    assert "servicesList" in targets
    assert "serviceConnect" in targets
    assert "serviceRevoke" in targets
    assert "disclosuresList" in targets
    assert "disclosureDecide" in targets
    assert "memoriesList" in targets
    assert "memoryCreate" in targets
    assert "memoryCorrect" in targets
    assert "memoryForget" in targets
    assert "memorySuggestionsList" in targets
    assert "memorySuggestionDecide" in targets
    assert "privacyExportCreate" in targets
    assert "deletionsList" in targets
    assert "roomPrivacyPolicyGet" in targets
    assert "roomPrivacyPolicyUpdate" in targets
    assert "sse:event:service.revoked" in targets
    assert "sse:event:disclosure.requested" in targets
    assert "sse:event:disclosure.resolved" in targets
    assert "sse:event:memory.updated" in targets
    assert "sse:event:deletion.progressed" in targets
    assert "portfolioImportCreate" in targets
    assert "portfolioImportLatestGet" in targets
    assert "liveProvidersStatusGet" in targets
    assert "sse:event:portfolio.imported" in targets


def test_shell_script_executes_and_supports_json_and_record(tmp_path: Path) -> None:
    script = REPOSITORY_ROOT / "scripts" / "check-contract-compat"
    record_file = tmp_path / "compat-record.json"

    proc = subprocess.run(
        [str(script), "--json", "--record", str(record_file)],
        capture_output=True,
        text=True,
        check=False,
    )

    assert proc.returncode == 0, proc.stderr
    payload = json.loads(proc.stdout)
    assert payload["compatible"] is True
    assert payload["status"] == "compatible-additive"
    assert payload["breaking_changes"] == []
    assert record_file.is_file()
    recorded = json.loads(record_file.read_text(encoding="utf-8"))
    assert recorded == payload


# ---------------------------------------------------------------------------
# Additive backward-compatible v1 changes (accepted & recorded)
# ---------------------------------------------------------------------------


def test_accepts_and_records_additive_optional_schema_field_and_minor_bump(
    tmp_path: Path,
) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    openapi_doc["info"]["version"] = "1.1.0"
    openapi_doc["components"]["schemas"]["RoomSummary"]["properties"]["topic_hint"] = {
        "type": "string",
        "description": "Optional short hint describing the room topic.",
    }
    _save_openapi(root, openapi_doc)

    record_file = tmp_path / "additive-record.json"
    code, stdout, stderr = _run_cli(["--root", str(root), "--record", str(record_file)])

    assert code == 0, stderr
    assert "status=compatible-additive" in stdout
    assert "additive [schema/added_optional_property] schema:RoomSummary.topic_hint" in stdout
    assert "additive [version/minor_or_patch_bump] openapi.info.version: 1.0.0 -> 1.1.0" in stdout

    recorded = json.loads(record_file.read_text(encoding="utf-8"))
    assert recorded["compatible"] is True
    assert recorded["status"] == "compatible-additive"
    assert recorded["summary"]["additive_count"] == EXPECTED_REPO_ADDITIVE_COUNT + 2
    targets = {entry["target"] for entry in recorded["additive_changes"]}
    assert "schema:RoomSummary.topic_hint" in targets
    assert "openapi.info.version" in targets


def test_accepts_and_records_additive_operation_schema_parameter_and_header(
    tmp_path: Path,
) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)

    # New closed component schema
    openapi_doc["components"]["schemas"]["RoomArchiveStatus"] = {
        "type": "object",
        "additionalProperties": False,
        "required": ["room_id", "archived"],
        "properties": {
            "room_id": {"$ref": "#/components/schemas/Identifier"},
            "archived": {"type": "boolean"},
        },
    }
    # New protected v1 operation conforming to cookieAuth, no-store, and Problem contract
    openapi_doc["paths"]["/api/v1/rooms/{room_id}/archive-status"] = {
        "get": {
            "operationId": "roomArchiveStatusGet",
            "summary": "Return archive status for one authorized room.",
            "security": [{"cookieAuth": []}],
            "parameters": [{"$ref": "#/components/parameters/RoomId"}],
            "responses": {
                "200": {
                    "description": "Archive status.",
                    "headers": {
                        "Cache-Control": {"$ref": "#/components/headers/CacheControlNoStore"},
                    },
                    "content": {
                        "application/json": {
                            "schema": {"$ref": "#/components/schemas/RoomArchiveStatus"},
                        }
                    },
                },
                "401": {"$ref": "#/components/responses/Unauthorized"},
                "403": {"$ref": "#/components/responses/Forbidden"},
                "404": {"$ref": "#/components/responses/NotFound"},
                "500": {"$ref": "#/components/responses/InternalError"},
                "503": {"$ref": "#/components/responses/Unavailable"},
            },
        }
    }
    # New optional query parameter on existing operation
    openapi_doc["paths"]["/api/v1/rooms"]["get"]["parameters"] = [
        {
            "name": "include_archived",
            "in": "query",
            "required": False,
            "schema": {"type": "boolean"},
        }
    ]
    # New optional response header on existing operation
    openapi_doc["paths"]["/api/v1/health"]["get"]["responses"]["200"]["headers"][
        "X-Request-Id"
    ] = {
        "required": False,
        "description": "Optional local diagnostic correlation id.",
        "schema": {"type": "string"},
    }
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is True, report["breaking_changes"]
    assert report["status"] == "compatible-additive"
    kinds_targets = {(item["kind"], item["target"]) for item in report["additive_changes"]}
    assert ("added_schema", "schema:RoomArchiveStatus") in kinds_targets
    assert ("added_operation", "roomArchiveStatusGet") in kinds_targets
    assert ("added_optional_parameter", "operation:roomsList") in kinds_targets
    assert ("added_optional_response_header", "operation:healthGet.responses.200") in kinds_targets


def test_accepts_and_records_additive_sse_event_and_optional_event_fields(
    tmp_path: Path,
) -> None:
    root = _make_fixture_repo(tmp_path)
    events_doc = _load_events(root)

    # New durable event with matching entity_bindings
    events_doc["events"].append(
        {
            "name": "room.digest.created",
            "durable": True,
            "description": "Synthetic room digest created for additive compatibility testing.",
            "payload_schema": {
                "type": "object",
                "required": ["room_id", "archived"],
                "properties": {
                    "room_id": {
                        "type": "string",
                        "pattern": "^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
                    },
                    "archived": {"type": "boolean"},
                },
                "additionalProperties": False,
            },
        }
    )
    events_doc["entity_bindings"]["room.digest.created"] = {
        "entity_id_field": "room_id",
        "revision_field": None,
        "rule": "entity_id equals payload.room_id and entity_revision is the room revision.",
    }
    # Optional field on existing event payload and nested object
    for entry in events_doc["events"]:
        if entry["name"] == "submission.filing":
            entry["payload_schema"]["properties"]["trace_note"] = {"type": "string"}
        if entry["name"] == "contribution.created":
            entry["payload_schema"]["properties"]["author"]["properties"]["badge"] = {
                "type": "string"
            }
    # Optional field on heartbeat data_schema
    events_doc["heartbeat"]["data_schema"]["properties"]["sequence_hint"] = {
        "type": "integer",
        "minimum": 0,
    }
    _save_events(root, events_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is True, report["breaking_changes"]
    assert report["status"] == "compatible-additive"
    kinds_targets = {(item["kind"], item["target"]) for item in report["additive_changes"]}
    assert ("added_event", "sse:event:room.digest.created") in kinds_targets
    assert (
        "added_event_optional_property",
        "sse:event:submission.filing.trace_note",
    ) in kinds_targets
    assert (
        "added_event_optional_property",
        "sse:event:contribution.created.author.badge",
    ) in kinds_targets
    assert (
        "added_event_optional_property",
        "sse:heartbeat.sequence_hint",
    ) in kinds_targets


# ---------------------------------------------------------------------------
# Breaking SCHEMA changes (rejected in v1, require major version)
# ---------------------------------------------------------------------------


def test_rejects_breaking_schema_removed_property(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    del openapi_doc["components"]["schemas"]["RoomSummary"]["properties"]["last_selected"]
    openapi_doc["components"]["schemas"]["RoomSummary"]["required"].remove("last_selected")
    _save_openapi(root, openapi_doc)

    code, _, stderr = _run_cli(["--root", str(root)])

    assert code == 1
    assert "compat breaking [schema]:" in stderr
    assert "last_selected" in stderr
    assert "/api/v2" in stderr


def test_rejects_breaking_schema_added_required_field(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    schema = openapi_doc["components"]["schemas"]["SubmissionRequest"]
    schema["properties"]["priority"] = {"type": "string"}
    schema["required"].append("priority")
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert report["summary"]["breaking_by_category"].get("schema", 0) >= 1


def test_rejects_breaking_schema_type_and_enum_changes(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    openapi_doc["components"]["schemas"]["Health"]["properties"]["schema_version"]["type"] = (
        "string"
    )
    openapi_doc["components"]["schemas"]["Preferences"]["properties"]["last_selected_status"][
        "enum"
    ].append("archived")
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    messages = "\n".join(item["message"] for item in report["breaking_changes"])
    assert "Health.schema_version" in messages
    assert "Preferences.last_selected_status" in messages
    assert report["summary"]["breaking_by_category"].get("schema", 0) >= 2


def test_rejects_breaking_anyof_branch_count_change() -> None:
    errors: list[str] = []
    base = {"anyOf": [{"type": "string"}, {"type": "integer"}]}
    current = {"anyOf": [{"type": "string"}, {"type": "integer"}, {"type": "boolean"}]}
    check_compat._check_anyof_branch_counts(base, current, "v1 baseline schema Sample", errors)

    assert len(errors) == 1
    assert "breaking anyOf branch count change 2 -> 3" in errors[0]
    assert check_compat.classify_error(errors[0]) == "schema"


# ---------------------------------------------------------------------------
# Breaking EVENT changes (rejected in v1, require major version)
# ---------------------------------------------------------------------------


def test_rejects_breaking_event_removal_and_payload_drift(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    events_doc = _load_events(root)
    events_doc["events"] = [e for e in events_doc["events"] if e["name"] != "artifact.published"]
    del events_doc["entity_bindings"]["artifact.published"]
    _save_events(root, events_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert report["summary"]["breaking_by_category"].get("event", 0) >= 1


def test_rejects_breaking_event_required_field_and_retention_change(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    events_doc = _load_events(root)
    events_doc["retention"]["min_hours"] = 48
    for entry in events_doc["events"]:
        if entry["name"] == "submission.filing":
            entry["payload_schema"]["properties"]["attempt"] = {"type": "integer", "minimum": 1}
            entry["payload_schema"]["required"].append("attempt")
    _save_events(root, events_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert report["summary"]["breaking_by_category"].get("event", 0) >= 2


def test_rejects_breaking_event_entity_binding_change(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    events_doc = _load_events(root)
    events_doc["entity_bindings"]["artifact.published"]["revision_field"] = None
    _save_events(root, events_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert any(
        item["category"] == "event" and "entity binding" in item["message"]
        for item in report["breaking_changes"]
    )


# ---------------------------------------------------------------------------
# Breaking AUTHORIZATION / SECURITY changes (rejected in v1, require major)
# ---------------------------------------------------------------------------


def test_rejects_breaking_authorization_dropped_cookie_auth(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    openapi_doc["paths"]["/api/v1/rooms"]["get"]["security"] = []
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert report["summary"]["breaking_by_category"].get("authorization", 0) >= 1


def test_rejects_breaking_authorization_cookie_name_and_weak_scope(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    openapi_doc["components"]["securitySchemes"]["cookieAuth"]["name"] = "alt_session"
    openapi_doc["components"]["securitySchemes"]["cookieAuth"]["description"] = (
        "SameSite=Lax session cookie scoped to Path=/;"
    )
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert report["summary"]["breaking_by_category"].get("authorization", 0) >= 2


def test_rejects_breaking_authorization_top_level_security_and_cookie_param(
    tmp_path: Path,
) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    openapi_doc["security"] = []
    openapi_doc["paths"]["/api/v1/rooms"]["get"]["parameters"] = [
        {
            "name": "room_pref",
            "in": "cookie",
            "required": False,
            "schema": {"type": "string"},
        }
    ]
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    auth_messages = [
        item["message"]
        for item in report["breaking_changes"]
        if item["category"] == "authorization"
    ]
    assert any("top-level security" in msg for msg in auth_messages)
    assert any("in: cookie" in msg for msg in auth_messages)


def test_rejects_breaking_authorization_credential_field_addition(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    openapi_doc["components"]["schemas"]["Health"]["properties"]["access_token"] = {
        "type": "string"
    }
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert report["summary"]["breaking_by_category"].get("authorization", 0) >= 1


def test_rejects_breaking_authorization_sse_auth_drift(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    events_doc = _load_events(root)
    events_doc["auth"]["authorized_only"] = False
    _save_events(root, events_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert report["summary"]["breaking_by_category"].get("authorization", 0) >= 1


# ---------------------------------------------------------------------------
# Breaking BEHAVIORAL changes (headers, status codes, problem codes, ops)
# ---------------------------------------------------------------------------


def test_rejects_breaking_behavioral_problem_code_change(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    branches = openapi_doc["components"]["schemas"]["ValidationProblem"]["allOf"]
    for branch in branches:
        if isinstance(branch, dict) and "properties" in branch and "code" in branch["properties"]:
            branch["properties"]["code"]["const"] = "bad_request"
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert report["summary"]["breaking_by_category"].get("behavioral", 0) >= 1


def test_rejects_breaking_behavioral_added_required_param_and_required_header(
    tmp_path: Path,
) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    openapi_doc["paths"]["/api/v1/rooms"]["get"]["parameters"] = [
        {
            "name": "tenant",
            "in": "query",
            "required": True,
            "schema": {"type": "string"},
        }
    ]
    openapi_doc["paths"]["/api/v1/health"]["get"]["responses"]["200"]["headers"][
        "X-Required-Trace"
    ] = {
        "required": True,
        "description": "Required header added without major bump.",
        "schema": {"type": "string"},
    }
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    beh_messages = [
        item["message"]
        for item in report["breaking_changes"]
        if item["category"] == "behavioral"
    ]
    assert any("breaking added required parameter" in msg for msg in beh_messages)
    assert any("breaking added required response header" in msg for msg in beh_messages)


def test_rejects_breaking_behavioral_status_code_and_non_problem_failure_media(
    tmp_path: Path,
) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    # Remove 409 status on preferencesUpdate
    del openapi_doc["paths"]["/api/v1/preferences"]["put"]["responses"]["409"]
    # Add non-problem media type to ValidationProblem component response
    openapi_doc["components"]["responses"]["ValidationProblem"]["content"]["text/plain"] = {
        "schema": {"type": "string"}
    }
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    beh_messages = [
        item["message"]
        for item in report["breaking_changes"]
        if item["category"] == "behavioral"
    ]
    assert any("breaking removed response status 409" in msg for msg in beh_messages)
    assert any("non-problem media type" in msg for msg in beh_messages)


def test_rejects_breaking_behavioral_extra_media_type_on_fixed_sse_content_type(
    tmp_path: Path,
) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    openapi_doc["paths"]["/api/v1/rooms/{room_id}/events"]["get"]["responses"]["200"][
        "content"
    ]["application/json"] = {"schema": {"type": "string"}}
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert any(
        item["category"] == "behavioral" and "fixed Content-Type" in item["message"]
        for item in report["breaking_changes"]
    )


def test_rejects_breaking_behavioral_removed_operation(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    del openapi_doc["paths"]["/api/v1/preferences"]["put"]
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert report["summary"]["breaking_by_category"].get("behavioral", 0) >= 1


# ---------------------------------------------------------------------------
# Major-version bump rules (/api/v2 + terminalq-sse-v2)
# ---------------------------------------------------------------------------


def test_accepts_breaking_changes_under_valid_v2_major_version(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc, events_doc = _migrate_to_v2(root)

    # Apply genuine breaking schema + event changes that fail under v1
    del openapi_doc["components"]["schemas"]["RoomSummary"]["properties"]["last_selected"]
    openapi_doc["components"]["schemas"]["RoomSummary"]["required"].remove("last_selected")
    openapi_doc["components"]["schemas"]["RoomSummary"]["properties"]["workspace_id"] = {
        "type": "string",
        "minLength": 1,
    }
    openapi_doc["components"]["schemas"]["RoomSummary"]["required"].append("workspace_id")
    for entry in events_doc["events"]:
        if entry["name"] == "contribution.created":
            del entry["payload_schema"]["properties"]["stance"]
    _save_openapi(root, openapi_doc)
    _save_events(root, events_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is True, report["breaking_changes"]
    assert report["status"] == "new-major"
    assert report["candidate_version"] == "2.0.0"
    assert report["candidate_major"] == "2"
    assert report["baseline_state"] == "new-major-v2"
    assert report["requires_major_bump"] is False


def test_rejects_incomplete_v2_bump_with_v1_paths_or_v1_sse(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    openapi_doc["info"]["version"] = "2.0.0"
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    assert report["summary"]["breaking_by_category"].get("version", 0) >= 1


def test_rejects_major_downgrade_and_leading_zero_semver_spoof(tmp_path: Path) -> None:
    for bad_version in ("0.9.0", "01.0.0", "02.0.0"):
        root = _make_fixture_repo(tmp_path / bad_version.replace(".", "_"))
        openapi_doc = _load_openapi(root)
        openapi_doc["info"]["version"] = bad_version
        _save_openapi(root, openapi_doc)

        report = check_compat.check_compatibility(root)

        assert report["compatible"] is False
        assert report["summary"]["breaking_by_category"].get("version", 0) >= 1


# ---------------------------------------------------------------------------
# Baseline integrity and symlink fail-closed guards
# ---------------------------------------------------------------------------


def test_rejects_tampered_baseline_without_suggesting_major_bump(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    baseline_path = root / "contracts" / "v1-baseline.json"
    baseline_doc = json.loads(baseline_path.read_text(encoding="utf-8"))
    # Mutate compared payload fields (operations + schemas + openapi_version)
    # and recompute self-digest so it fails pinned BASELINE_DIGEST check.
    baseline_doc["openapi_version"] = "1.9.9"
    baseline_doc["operations"]["phantomOp"] = {
        "path": "/api/v1/phantom",
        "method": "get",
        "summary": "Tampered",
        "description": "Tampered",
        "security": [{"cookieAuth": []}],
        "parameters": [],
        "request_body": None,
        "responses": {},
    }
    baseline_doc["schemas"]["RoomSummary"]["properties"]["phantom_prop"] = {"type": "string"}
    baseline_doc["digest"] = validate.baseline_digest(baseline_doc)
    baseline_path.write_text(json.dumps(baseline_doc, indent=2) + "\n", encoding="utf-8")

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is False
    assert report["major_version_guidance"] is None
    assert report["baseline_state"] == "invalid"
    assert report["summary"]["breaking_by_category"] == {"baseline": 1}


def test_reports_corrupt_baseline_even_when_yaml_fails_to_load(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    (root / "contracts" / "openapi.yaml").write_text(":::bad yaml\n\t[\n", encoding="utf-8")
    (root / "contracts" / "v1-baseline.json").write_text("{not json\n", encoding="utf-8")

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    messages = "\n".join(item["message"] for item in report["breaking_changes"])
    assert "invalid YAML in openapi.yaml" in messages
    assert "contracts/v1-baseline.json: invalid or ambiguous JSON" in messages


def test_rejects_malformed_non_list_parameters_without_crashing(tmp_path: Path) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    openapi_doc["paths"]["/api/v1/rooms"]["parameters"] = 123
    openapi_doc["paths"]["/api/v1/rooms"]["get"]["parameters"] = True
    _save_openapi(root, openapi_doc)

    report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["summary"]["breaking_count"] >= 1


def test_rejects_policy_violations_on_new_v1_operations_components_and_ref_headers(
    tmp_path: Path,
) -> None:
    # 1. Newly added v1 operation with non-problem media on 401 and required header
    root_op = _make_fixture_repo(tmp_path / "new_op")
    openapi_doc = _load_openapi(root_op)
    openapi_doc["components"]["headers"]["FixedPlainContentType"] = {
        "description": "Fixed text/plain content type.",
        "schema": {"type": "string", "const": "text/plain"},
    }
    openapi_doc["components"]["headers"]["RequiredTraceHeader"] = {
        "required": True,
        "description": "Disallowed required component header.",
        "schema": {"type": "string"},
    }
    openapi_doc["components"]["parameters"]["RequiredFilter"] = {
        "name": "filter",
        "in": "query",
        "required": True,
        "schema": {"type": "string"},
    }
    openapi_doc["components"]["parameters"]["ExtraPathId"] = {
        "name": "extra_id",
        "in": "path",
        "required": True,
        "schema": {"type": "string"},
    }
    openapi_doc["components"]["responses"]["ExtraProblem"] = {
        "description": "Extra failure response with non-problem media.",
        "headers": {
            "Cache-Control": {"$ref": "#/components/headers/CacheControlNoStore"},
        },
        "content": {
            "application/problem+json": {
                "schema": {"$ref": "#/components/schemas/NotFoundProblem"}
            },
            "text/plain": {"schema": {"type": "string"}},
        },
    }
    openapi_doc["paths"]["/api/v1/rooms/{room_id}/notes"] = {
        "get": {
            "operationId": "roomNotesGet",
            "summary": "Fetch room notes.",
            "security": [{"cookieAuth": []}],
            "parameters": [{"$ref": "#/components/parameters/RoomId"}],
            "responses": {
                "200": {
                    "description": "Notes.",
                    "headers": {
                        "Cache-Control": {"$ref": "#/components/headers/CacheControlNoStore"},
                        "Content-Type": {"$ref": "#/components/headers/FixedPlainContentType"},
                    },
                    "content": {
                        "text/plain": {"schema": {"type": "string"}},
                        "application/json": {"schema": {"$ref": "#/components/schemas/Health"}},
                    },
                },
                "401": {
                    "description": "Unauthorized",
                    "headers": {
                        "Cache-Control": {"$ref": "#/components/headers/CacheControlNoStore"},
                    },
                    "content": {
                        "application/problem+json": {
                            "schema": {"$ref": "#/components/schemas/UnauthorizedProblem"}
                        },
                        "text/plain": {"schema": {"type": "string"}},
                    },
                },
                "403": {"$ref": "#/components/responses/Forbidden"},
                "500": {"$ref": "#/components/responses/InternalError"},
                "503": {"$ref": "#/components/responses/Unavailable"},
            },
        }
    }
    _save_openapi(root_op, openapi_doc)

    report = check_compat.check_compatibility(root_op)

    assert report["compatible"] is False
    messages = "\n".join(item["message"] for item in report["breaking_changes"])
    assert "added components.parameters.RequiredFilter must not set required: true" in messages
    assert "added components.parameters.ExtraPathId must not use in: path" in messages
    assert "added components.headers.RequiredTraceHeader must not set required: true" in messages
    assert "added component response ExtraProblem: breaking added non-problem media type" in messages
    assert "added operation roomNotesGet response 401: breaking added non-problem media type" in messages
    assert "added operation roomNotesGet response 200: breaking added media type 'application/json' incompatible with fixed Content-Type 'text/plain'" in messages


def test_rejects_nested_anyof_and_heartbeat_anyof_via_check_compatibility(
    tmp_path: Path,
) -> None:
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    events_doc = _load_events(root)

    # Seed baseline with an anyOf inside allOf on Health and inside heartbeat.data_schema
    openapi_doc["components"]["schemas"]["Health"]["properties"]["mode_tag"] = {
        "allOf": [{"anyOf": [{"type": "string"}, {"type": "integer"}]}]
    }
    events_doc["heartbeat"]["data_schema"]["properties"]["hint"] = {
        "anyOf": [{"type": "string"}, {"type": "integer"}]
    }
    synthetic_baseline = validate.build_baseline_snapshot(openapi_doc, events_doc)
    (root / "contracts" / "v1-baseline.json").write_text(
        json.dumps(synthetic_baseline, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )

    # Now expand both anyOf lists in the candidate
    openapi_doc["components"]["schemas"]["Health"]["properties"]["mode_tag"]["allOf"][0][
        "anyOf"
    ].append({"type": "boolean"})
    events_doc["heartbeat"]["data_schema"]["properties"]["hint"]["anyOf"].append(
        {"type": "boolean"}
    )
    _save_openapi(root, openapi_doc)
    _save_events(root, events_doc)

    with mock.patch.object(validate, "BASELINE_DIGEST", synthetic_baseline["digest"]):
        report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert report["requires_major_bump"] is True
    messages = "\n".join(item["message"] for item in report["breaking_changes"])
    assert "v1 baseline schema Health.mode_tag.allOf[0]: breaking anyOf branch count change 2 -> 3" in messages
    assert "v1 baseline SSE heartbeat data.hint: breaking anyOf branch count change 2 -> 3" in messages


def test_rejects_symlinked_baseline_grandparent_and_fifo_record_output(
    tmp_path: Path,
) -> None:
    root = _make_fixture_repo(tmp_path)
    baseline = root / "contracts" / "v1-baseline.json"
    target = tmp_path / "external-baseline.json"
    baseline.replace(target)
    baseline.symlink_to(target)

    report = check_compat.check_compatibility(root)
    assert report["compatible"] is False
    assert report["summary"]["breaking_by_category"].get("baseline", 0) >= 1

    clean_root = _make_fixture_repo(tmp_path / "clean")

    # 1. Symlinked leaf --record target must fail closed without clobbering target
    victim = tmp_path / "victim.json"
    victim.write_text("original\n", encoding="utf-8")
    symlink_record = tmp_path / "link-record.json"
    symlink_record.symlink_to(victim)

    code, _, stderr = _run_cli(["--root", str(clean_root), "--record", str(symlink_record)])

    assert code == 1
    assert "symbolic link" in stderr
    assert victim.read_text(encoding="utf-8") == "original\n"

    # 2. Symlinked grandparent directory traversal must fail closed
    real_dir = tmp_path / "real-out"
    real_dir.mkdir()
    symlink_dir = tmp_path / "sym-out"
    symlink_dir.symlink_to(real_dir, target_is_directory=True)
    nested_record = symlink_dir / "nested" / "compat.json"

    code_gp, _, stderr_gp = _run_cli(["--root", str(clean_root), "--record", str(nested_record)])

    assert code_gp == 1
    assert "symbolic link" in stderr_gp
    assert not (real_dir / "nested").exists()

    # 3. Non-regular FIFO target must fail closed without hanging
    fifo_path = tmp_path / "record.fifo"
    os.mkfifo(fifo_path)

    code_fifo, _, stderr_fifo = _run_cli(["--root", str(clean_root), "--record", str(fifo_path)])

    assert code_fifo == 1
    assert "regular file" in stderr_fifo


def test_rejects_unsafe_additive_changes_violating_v1_invariants(tmp_path: Path) -> None:
    # 1. Additive optional object property missing additionalProperties: false
    root_open = _make_fixture_repo(tmp_path / "open_obj")
    openapi_doc = _load_openapi(root_open)
    openapi_doc["components"]["schemas"]["RoomSummary"]["properties"]["extra_meta"] = {
        "type": "object",
        "properties": {"note": {"type": "string"}},
    }
    _save_openapi(root_open, openapi_doc)
    report_open = check_compat.check_compatibility(root_open)
    assert report_open["compatible"] is False
    assert report_open["summary"]["breaking_by_category"].get("schema", 0) >= 1

    # 2. Additive operation missing cookieAuth
    root_auth = _make_fixture_repo(tmp_path / "unauth_op")
    openapi_doc = _load_openapi(root_auth)
    openapi_doc["paths"]["/api/v1/public-extra"] = {
        "get": {
            "operationId": "publicExtraGet",
            "summary": "Unauthenticated extra endpoint.",
            "security": [],
            "responses": {
                "200": {
                    "description": "OK",
                    "headers": {
                        "Cache-Control": {"$ref": "#/components/headers/CacheControlNoStore"},
                    },
                    "content": {
                        "application/json": {"schema": {"$ref": "#/components/schemas/Health"}}
                    },
                },
                "401": {"$ref": "#/components/responses/Unauthorized"},
                "403": {"$ref": "#/components/responses/Forbidden"},
                "500": {"$ref": "#/components/responses/InternalError"},
                "503": {"$ref": "#/components/responses/Unavailable"},
            },
        }
    }
    _save_openapi(root_auth, openapi_doc)
    report_auth = check_compat.check_compatibility(root_auth)
    assert report_auth["compatible"] is False
    assert report_auth["summary"]["breaking_by_category"].get("authorization", 0) >= 1

    # 3. Additive SSE event without entity_bindings
    root_event = _make_fixture_repo(tmp_path / "unbound_event")
    events_doc = _load_events(root_event)
    events_doc["events"].append(
        {
            "name": "room.pinned",
            "durable": True,
            "description": "Room pinned.",
            "payload_schema": {
                "type": "object",
                "required": ["room_id"],
                "properties": {
                    "room_id": {
                        "type": "string",
                        "pattern": "^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
                    }
                },
                "additionalProperties": False,
            },
        }
    )
    _save_events(root_event, events_doc)
    report_event = check_compat.check_compatibility(root_event)
    assert report_event["compatible"] is False
    assert report_event["summary"]["breaking_by_category"].get("event", 0) >= 1


def test_rejects_malformed_trailing_newline_and_regressing_semver(tmp_path: Path) -> None:
    assert check_compat.parse_strict_semver("1.0.0") == (1, 0, 0)
    assert check_compat.parse_strict_semver("2.10.3") == (2, 10, 3)
    assert check_compat.parse_strict_semver("01.0.0") is None
    assert check_compat.parse_strict_semver("1.0") is None
    assert check_compat.parse_strict_semver("v1.0.0") is None
    assert check_compat.parse_strict_semver("1.0.0\n") is None

    # End-to-end same-major semver regression check against a synthetic 1.2.0 baseline
    root = _make_fixture_repo(tmp_path)
    openapi_doc = _load_openapi(root)
    events_doc = _load_events(root)
    openapi_doc["info"]["version"] = "1.2.0"
    baseline_120 = validate.build_baseline_snapshot(openapi_doc, events_doc)
    (root / "contracts" / "v1-baseline.json").write_text(
        json.dumps(baseline_120, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    openapi_doc["info"]["version"] = "1.1.0"
    _save_openapi(root, openapi_doc)

    with mock.patch.object(validate, "BASELINE_DIGEST", baseline_120["digest"]):
        report = check_compat.check_compatibility(root)

    assert report["compatible"] is False
    assert any(
        item["category"] == "version" and "semver regression" in item["message"]
        for item in report["breaking_changes"]
    )


def test_classify_error_edge_cases() -> None:
    assert (
        check_compat.classify_error(
            "v1 baseline schema Sample: breaking removed property 'credential_hint'"
        )
        == "schema"
    )
    assert (
        check_compat.classify_error(
            "v1 baseline operation op response 400 (application/problem+json) schema: breaking type change"
        )
        == "schema"
    )
    assert (
        check_compat.classify_error("events.yaml: endpoint must be /api/v2/rooms/{room_id}/events")
        == "version"
    )
    assert (
        check_compat.classify_error(
            "openapi.yaml: schema Health: schema exposes credential-like fields ['access_token']"
        )
        == "authorization"
    )


def test_runtime_contract_guardrails_fail_closed(tmp_path: Path) -> None:
    # 1. Missing additionalProperties: false on an additive runtime schema fails closed.
    root_open = _make_fixture_repo(tmp_path / "open")
    openapi_doc = _load_openapi(root_open)
    openapi_doc["components"]["schemas"]["BotSummary"].pop("additionalProperties")
    _save_openapi(root_open, openapi_doc)
    errors, _ = validate.validate_contracts(root_open)
    assert any(
        "BotSummary" in err and "additionalProperties: false" in err for err in errors
    ), errors

    # 2. Underscore SSE event name fails closed.
    root_event = _make_fixture_repo(tmp_path / "underscore-event")
    events_doc = _load_events(root_event)
    events_doc["events"].append(
        {
            "name": "bot_run.status",
            "durable": True,
            "description": "Invalid underscore event name.",
            "payload_schema": {
                "type": "object",
                "required": ["run_id"],
                "properties": {
                    "run_id": {
                        "type": "string",
                        "pattern": "^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
                    }
                },
                "additionalProperties": False,
            },
        }
    )
    _save_events(root_event, events_doc)
    errors, _ = validate.validate_contracts(root_event)
    assert any("invalid event name 'bot_run.status'" in err for err in errors), errors

    # 3. Credential-like field name on an additive runtime schema fails closed.
    root_cred = _make_fixture_repo(tmp_path / "credential-field")
    openapi_doc = _load_openapi(root_cred)
    openapi_doc["components"]["schemas"]["WorkerIsolationReceipt"]["properties"]["credential_ref"] = {
        "type": "string"
    }
    _save_openapi(root_cred, openapi_doc)
    errors, _ = validate.validate_contracts(root_cred)
    assert any(
        "WorkerIsolationReceipt" in err and "credential_ref" in err for err in errors
    ), errors

    # 4. Non-RE2 lookaround pattern on an additive runtime schema fails closed.
    root_re2 = _make_fixture_repo(tmp_path / "non-re2")
    openapi_doc = _load_openapi(root_re2)
    openapi_doc["components"]["schemas"]["RuntimeSlug"]["pattern"] = "^(?!bad)[a-z]+$"
    _save_openapi(root_re2, openapi_doc)
    errors, _ = validate.validate_contracts(root_re2)
    assert any("RuntimeSlug" in err and "non-RE2" in err for err in errors), errors

    # 5. Widening a frozen baseline enum fails closed.
    root_enum = _make_fixture_repo(tmp_path / "widen-enum")
    openapi_doc = _load_openapi(root_enum)
    openapi_doc["components"]["schemas"]["EvidenceItem"]["properties"]["source_kind"]["enum"].append(
        "runtime_tool"
    )
    _save_openapi(root_enum, openapi_doc)
    errors, _ = validate.validate_contracts(root_enum)
    assert any("EvidenceItem" in err and "source_kind" in err for err in errors), errors


def test_privacy_contract_guardrails_fail_closed(tmp_path: Path) -> None:
    # 1. Missing additionalProperties: false on an additive privacy schema fails closed.
    root_open = _make_fixture_repo(tmp_path / "privacy-open")
    openapi_doc = _load_openapi(root_open)
    openapi_doc["components"]["schemas"]["ServiceBinding"].pop("additionalProperties")
    _save_openapi(root_open, openapi_doc)
    errors, _ = validate.validate_contracts(root_open)
    assert any(
        "ServiceBinding" in err and "additionalProperties: false" in err for err in errors
    ), errors

    # 2. Credential-like field name on ServiceBinding (instead of vault_ref) fails closed.
    root_cred = _make_fixture_repo(tmp_path / "privacy-cred")
    openapi_doc = _load_openapi(root_cred)
    openapi_doc["components"]["schemas"]["ServiceBinding"]["properties"]["credential_ref"] = {
        "type": "string"
    }
    _save_openapi(root_cred, openapi_doc)
    errors, _ = validate.validate_contracts(root_cred)
    assert any(
        "ServiceBinding" in err and "credential_ref" in err for err in errors
    ), errors

    # 3. Underscore SSE event name for privacy events fails closed.
    root_event = _make_fixture_repo(tmp_path / "privacy-event")
    events_doc = _load_events(root_event)
    events_doc["events"].append(
        {
            "name": "service_revoked.event",
            "durable": True,
            "description": "Invalid underscore event name.",
            "payload_schema": {
                "type": "object",
                "required": ["binding_id"],
                "properties": {
                    "binding_id": {
                        "type": "string",
                        "pattern": "^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
                    }
                },
                "additionalProperties": False,
            },
        }
    )
    _save_events(root_event, events_doc)
    errors, _ = validate.validate_contracts(root_event)
    assert any("invalid event name 'service_revoked.event'" in err for err in errors), errors

    # 4. Non-RE2 lookahead pattern on VaultRef fails closed.
    root_re2 = _make_fixture_repo(tmp_path / "privacy-re2")
    openapi_doc = _load_openapi(root_re2)
    openapi_doc["components"]["schemas"]["VaultRef"]["pattern"] = "^(?!bad)vlt_[a-z0-9]+$"
    _save_openapi(root_re2, openapi_doc)
    errors, _ = validate.validate_contracts(root_re2)
    assert any("VaultRef" in err and "non-RE2" in err for err in errors), errors

    # 5. Widening frozen Contribution.kind enum fails closed.
    root_enum = _make_fixture_repo(tmp_path / "privacy-enum")
    openapi_doc = _load_openapi(root_enum)
    openapi_doc["components"]["schemas"]["Contribution"]["properties"]["kind"]["enum"].append(
        "disclosure"
    )
    _save_openapi(root_enum, openapi_doc)
    errors, _ = validate.validate_contracts(root_enum)
    assert any("Contribution" in err and "kind" in err for err in errors), errors

    # 6. Revoked ServiceBinding missing revoked_at fails closed against ServiceBindingList schema.
    root_revoked = _make_fixture_repo(tmp_path / "privacy-revoked-missing-ts")
    services_path = root_revoked / "contracts" / "examples" / "services.json"
    services_path.parent.mkdir(parents=True, exist_ok=True)
    services_doc = json.loads(
        (REPOSITORY_ROOT / "contracts" / "examples" / "services.json").read_text(encoding="utf-8")
    )
    revoked_item = dict(services_doc["items"][0])
    revoked_item["status"] = "revoked"
    revoked_item["vault_status"] = "revoked"
    revoked_item.pop("revoked_at", None)
    services_doc["items"][0] = revoked_item
    services_path.write_text(json.dumps(services_doc, indent=2) + "\n", encoding="utf-8")
    errors, _ = validate.validate_contracts(root_revoked)
    assert any("services.json" in err and "revoked_at" in err for err in errors), errors


def test_live_intelligence_contract_guardrails_fail_closed(tmp_path: Path) -> None:
    # 1. Missing additionalProperties: false on an additive live schema fails closed.
    root_open = _make_fixture_repo(tmp_path / "live-open")
    openapi_doc = _load_openapi(root_open)
    openapi_doc["components"]["schemas"]["ProviderHealthSummary"].pop("additionalProperties")
    _save_openapi(root_open, openapi_doc)
    errors, _ = validate.validate_contracts(root_open)
    assert any(
        "ProviderHealthSummary" in err and "additionalProperties: false" in err for err in errors
    ), errors

    # 2. Credential-like field name on ProviderHealthSummary (instead of vault_ref) fails closed.
    root_cred = _make_fixture_repo(tmp_path / "live-cred")
    openapi_doc = _load_openapi(root_cred)
    openapi_doc["components"]["schemas"]["ProviderHealthSummary"]["properties"]["secret_ref"] = {
        "type": "string"
    }
    _save_openapi(root_cred, openapi_doc)
    errors, _ = validate.validate_contracts(root_cred)
    assert any(
        "ProviderHealthSummary" in err and "secret_ref" in err for err in errors
    ), errors

    # 3. Underscore SSE event name for portfolio import fails closed.
    root_event = _make_fixture_repo(tmp_path / "live-event")
    events_doc = _load_events(root_event)
    events_doc["events"].append(
        {
            "name": "portfolio_import.created",
            "durable": True,
            "description": "Invalid underscore event name.",
            "payload_schema": {
                "type": "object",
                "required": ["import_id"],
                "properties": {
                    "import_id": {
                        "type": "string",
                        "pattern": "^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
                    }
                },
                "additionalProperties": False,
            },
        }
    )
    _save_events(root_event, events_doc)
    errors, _ = validate.validate_contracts(root_event)
    assert any("invalid event name 'portfolio_import.created'" in err for err in errors), errors

    # 4. Non-RE2 lookahead pattern on LiveProviderId fails closed.
    root_re2 = _make_fixture_repo(tmp_path / "live-re2")
    openapi_doc = _load_openapi(root_re2)
    openapi_doc["components"]["schemas"]["LiveProviderId"]["pattern"] = "^(?!bad)[a-z]+$"
    _save_openapi(root_re2, openapi_doc)
    errors, _ = validate.validate_contracts(root_re2)
    assert any("LiveProviderId" in err and "non-RE2" in err for err in errors), errors

    # 5. Widening frozen Health.mode enum fails closed.
    root_enum = _make_fixture_repo(tmp_path / "live-enum")
    openapi_doc = _load_openapi(root_enum)
    openapi_doc["components"]["schemas"]["Health"]["properties"]["mode"]["enum"].append("hybrid")
    _save_openapi(root_enum, openapi_doc)
    errors, _ = validate.validate_contracts(root_enum)
    assert any("Health" in err and "mode" in err for err in errors), errors

    # 6. Cap-eligibility mismatch on PortfolioImportedHolding fails closed against portfolio-import.json.
    root_cap = _make_fixture_repo(tmp_path / "live-cap-mismatch")
    import_path = root_cap / "contracts" / "examples" / "portfolio-import.json"
    import_path.parent.mkdir(parents=True, exist_ok=True)
    import_doc = json.loads(
        (REPOSITORY_ROOT / "contracts" / "examples" / "portfolio-import.json").read_text(
            encoding="utf-8"
        )
    )
    bad_etf = dict(import_doc["holdings"][1])
    bad_etf["cap_eligible"] = True
    import_doc["holdings"][1] = bad_etf
    import_path.write_text(json.dumps(import_doc, indent=2) + "\n", encoding="utf-8")
    errors, _ = validate.validate_contracts(root_cap)
    assert any("portfolio-import.json" in err and "cap_eligible" in err for err in errors), errors

    # 7. Unconfigured provider claiming configured=true fails closed against provider-status.json.
    root_prov = _make_fixture_repo(tmp_path / "live-unconfigured-provider")
    status_path = root_prov / "contracts" / "examples" / "provider-status.json"
    status_path.parent.mkdir(parents=True, exist_ok=True)
    status_doc = json.loads(
        (REPOSITORY_ROOT / "contracts" / "examples" / "provider-status.json").read_text(
            encoding="utf-8"
        )
    )
    bad_provider = dict(status_doc["providers"][0])
    bad_provider["status"] = "unconfigured"
    bad_provider["configured"] = True
    status_doc["providers"][0] = bad_provider
    status_path.write_text(json.dumps(status_doc, indent=2) + "\n", encoding="utf-8")
    errors, _ = validate.validate_contracts(root_prov)
    assert any("provider-status.json" in err and "configured" in err for err in errors), errors


if __name__ == "__main__":
    raise SystemExit(pytest.main(["-q", str(Path(__file__).resolve()), *sys.argv[1:]]))
