#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = [
#   "pyyaml>=6.0",
#   "jsonschema>=4.20",
#   "openapi-spec-validator>=0.7",
#   "referencing>=0.35",
#   "rfc3339-validator>=0.1.2",
# ]
# ///
"""Validate the TerminalQ room-native contract artifacts.

Validates, with exit code 0 for success and 1 for any discrepancy:

* ``contracts/openapi.yaml`` — OpenAPI 3.1 structure, versioned ``/api/v1``
  operations, required operations/schemas/security and RFC 9457 problem
  responses.
* ``contracts/events.yaml`` — machine-readable SSE definitions: canonical event
  names, envelope, ordering, cursor, heartbeat framing, reset behavior,
  bounded queues and retention, with JSON Schema validation of every declared
  payload schema (independent of ordinary JSON responses).
* Every golden payload under ``contracts/examples/*.json`` against the
  OpenAPI schema named by ``EXAMPLE_SCHEMA_MAP``. Unknown, malformed or
  non-conforming examples are reported by filename and never accepted.
* ``contracts/examples/events.stream.txt`` when present — SSE framing,
  identifiers, strictly increasing room sequences, envelope and payload
  schemas, heartbeat framing and reset behavior.

The module is importable: ``validate_contracts(root)`` returns
``(errors, summary)`` so gate scripts and tests can reuse it against
controlled fixture trees.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any

try:
    import jsonschema
    import yaml
    from jsonschema import Draft202012Validator, FormatChecker
    from openapi_spec_validator import validate as validate_openapi_document
    from referencing import Registry, Resource
    from referencing.jsonschema import DRAFT202012
except ImportError as exc:  # pragma: no cover - environment guard
    sys.stderr.write(
        "contract validation dependencies are missing: "
        f"{exc}\nRun through scripts/validate-contracts so uv resolves them.\n"
    )
    raise SystemExit(2) from exc

FORMAT_CHECKER = FormatChecker()

OPENAPI_BASE_URI = "urn:terminalq:openapi"
REQUIRED_OPERATIONS = {
    "healthGet": ("/api/v1/health", "get"),
    "sessionBootstrap": ("/api/v1/session/bootstrap", "post"),
    "sessionCurrent": ("/api/v1/session", "get"),
    "roomsList": ("/api/v1/rooms", "get"),
    "roomSnapshotGet": ("/api/v1/rooms/{room_id}/snapshot", "get"),
    "roomSubmissionCreate": ("/api/v1/rooms/{room_id}/submissions", "post"),
    "roomEventsStream": ("/api/v1/rooms/{room_id}/events", "get"),
    "preferencesGet": ("/api/v1/preferences", "get"),
    "preferencesUpdate": ("/api/v1/preferences", "put"),
}
REQUIRED_SCHEMAS = [
    "Problem",
    "ProblemFieldError",
    "Health",
    "BootstrapRequest",
    "Session",
    "RoomSummary",
    "RoomList",
    "RoomSnapshot",
    "SubmissionRequest",
    "SubmissionResult",
    "Preferences",
    "PreferencesUpdate",
]
REQUIRED_PROBLEM_FIELDS = {"type", "title", "status", "detail", "code", "instance"}
REQUIRED_PROBLEM_RESPONSES = [
    "ValidationProblem",
    "Unauthorized",
    "Forbidden",
    "NotFound",
    "InternalError",
]
PUBLIC_OPERATIONS = {"healthGet", "sessionBootstrap"}
SSE_PATH = "/api/v1/rooms/{room_id}/events"

EXAMPLE_SCHEMA_MAP = {
    "health": "Health",
    "session": "Session",
    "rooms": "RoomList",
    "room-snapshot": "RoomSnapshot",
    "submission": "SubmissionResult",
    "problem": "Problem",
}

REQUIRED_EVENT_TOP_LEVEL = [
    "version",
    "interface",
    "media_type",
    "endpoint",
    "auth",
    "cursor",
    "framing",
    "ordering",
    "heartbeat",
    "reset",
    "bounded_queues",
    "retention",
    "event_envelope_schema",
    "events",
]
REQUIRED_ENVELOPE_FIELDS = {
    "event_id",
    "room_id",
    "room_seq",
    "event_type",
    "entity_id",
    "entity_revision",
    "cause",
    "occurred_at",
    "payload",
}
EVENT_NAME_PATTERN = re.compile(r"^[a-z][a-z0-9]*(\.[a-z0-9]+)+$")
FRAME_FIELD_PATTERN = re.compile(r"^(id|event|data): ?(.*)$")
SSE_RESET_REASONS = {
    "replay_expired",
    "sequence_gap",
    "authorization_changed",
    "queue_overflow",
}


def _error(errors: list[str], message: str) -> None:
    errors.append(message)


def is_integer(value: Any) -> bool:
    """YAML booleans are instances of int in Python; reject them as integers."""
    return isinstance(value, int) and not isinstance(value, bool)


def is_positive_integer(value: Any) -> bool:
    return is_integer(value) and value > 0


def is_problem_schema(schema: Any) -> bool:
    """True when a response schema is RFC 9457 Problem (by reference or inline)."""
    if not isinstance(schema, dict):
        return False
    reference = schema.get("$ref")
    if isinstance(reference, str):
        return reference.rsplit("/", 1)[-1] == "Problem"
    required = schema.get("required")
    if not isinstance(required, list):
        return False
    return REQUIRED_PROBLEM_FIELDS.issubset({str(field) for field in required})


def optional_mapping(
    parent: dict[str, Any], key: str, label: str, errors: list[str]
) -> dict[str, Any]:
    """Return ``parent[key]`` when it is a mapping, recording an error otherwise."""
    value = parent.get(key)
    if value is None:
        return {}
    if not isinstance(value, dict):
        _error(errors, f"{label}: {key} must be a mapping (found {type(value).__name__})")
        return {}
    return value


def load_yaml_file(path: Path, errors: list[str]) -> Any | None:
    if not path.is_file():
        _error(errors, f"missing required file: {path}")
        return None
    try:
        return yaml.safe_load(path.read_text(encoding="utf-8"))
    except yaml.YAMLError as exc:
        _error(errors, f"invalid YAML in {path.name}: {safe_yaml_error(exc)}")
        return None


def safe_yaml_error(exc: Exception) -> str:
    # Keep YAML diagnostics short and free of file contents.
    return " ".join(str(exc).split())[:400]


def _schema_validator(schema_name: str, registry: Registry) -> Draft202012Validator:
    schema = {"$ref": f"{OPENAPI_BASE_URI}#/components/schemas/{schema_name}"}
    return Draft202012Validator(schema, registry=registry, format_checker=FORMAT_CHECKER)


def _json_schema_validator(schema: dict[str, Any]) -> Draft202012Validator:
    return Draft202012Validator(schema, format_checker=FORMAT_CHECKER)


def _build_registry(openapi_doc: dict[str, Any]) -> Registry:
    resource = Resource.from_contents(openapi_doc, default_specification=DRAFT202012)
    return Registry().with_resource(OPENAPI_BASE_URI, resource)


def _jsonschema_errors(validator: Any, instance: Any) -> list[str]:
    messages: list[str] = []
    for err in sorted(
        validator.iter_errors(instance),
        key=lambda e: tuple(str(part) for part in e.absolute_path),
    ):
        location = "/".join(str(part) for part in err.absolute_path) or "<root>"
        messages.append(f"{location}: {err.message}")
    return messages


def validate_openapi_structure(openapi_doc: dict[str, Any], errors: list[str]) -> None:
    openapi_version = str(openapi_doc.get("openapi", ""))
    if not openapi_version.startswith("3.1"):
        _error(
            errors,
            f"openapi.yaml: openapi version must be 3.1.x (found {openapi_version or '<missing>'})",
        )
    info = openapi_doc.get("info")
    path_prefix = "/api/v1/"
    if not isinstance(info, dict):
        _error(errors, "openapi.yaml: missing info object")
    else:
        version = str(info.get("version", ""))
        if not re.match(r"^[0-9]+\.[0-9]+\.[0-9]+$", version):
            _error(errors, f"openapi.yaml: info.version must be semantic (found {version!r})")
        else:
            major = version.split(".", 1)[0]
            path_prefix = f"/api/v{major}/"
        if not info.get("title"):
            _error(errors, "openapi.yaml: info.title is required")

    try:
        validate_openapi_document(openapi_doc)
    except Exception as exc:  # openapi-spec-validator raises several error types
        _error(errors, f"openapi.yaml: invalid OpenAPI 3.1 document: {safe_yaml_error(exc)}")

    paths = openapi_doc.get("paths")
    if not isinstance(paths, dict):
        _error(errors, "openapi.yaml: missing paths object")
        return

    operations: dict[str, tuple[str, str, dict[str, Any]]] = {}
    for path, methods in paths.items():
        if not isinstance(path, str) or not path.startswith(path_prefix):
            _error(
                errors,
                f"openapi.yaml: path {path!r} must be versioned under {path_prefix} "
                "(breaking changes require a new major interface version)",
            )
            continue
        if not isinstance(methods, dict):
            _error(errors, f"openapi.yaml: path {path} has no operation object")
            continue
        for method, operation in methods.items():
            if not isinstance(operation, dict):
                continue
            op_id = operation.get("operationId")
            if not op_id:
                _error(errors, f"openapi.yaml: {method.upper()} {path} lacks operationId")
                continue
            operations[str(op_id)] = (path, str(method), operation)

    for op_id, (expected_path, expected_method) in REQUIRED_OPERATIONS.items():
        found = operations.get(op_id)
        if found is None:
            _error(errors, f"openapi.yaml: required operation {op_id} is missing")
            continue
        path, method, _ = found
        if path != expected_path or method != expected_method:
            _error(
                errors,
                f"openapi.yaml: operation {op_id} must be {expected_method.upper()} {expected_path} "
                f"(found {method.upper()} {path})",
            )

    for op_id, (path, method, operation) in operations.items():
        security = operation.get("security")
        if op_id in PUBLIC_OPERATIONS:
            if security != []:
                _error(errors, f"openapi.yaml: public operation {op_id} must declare security: []")
        else:
            if not isinstance(security, list) or not any(
                isinstance(entry, dict) and "cookieAuth" in entry for entry in security
            ):
                _error(
                    errors,
                    f"openapi.yaml: protected operation {op_id} ({method.upper()} {path}) "
                    "must require cookieAuth",
                )

    components = optional_mapping(openapi_doc, "components", "openapi.yaml", errors)
    schemas = optional_mapping(components, "schemas", "openapi.yaml components", errors)
    for schema_name in REQUIRED_SCHEMAS:
        if schema_name not in schemas:
            _error(errors, f"openapi.yaml: missing component schema {schema_name}")

    problem = schemas.get("Problem")
    if isinstance(problem, dict):
        required = set(problem.get("required") or [])
        missing = sorted(REQUIRED_PROBLEM_FIELDS - required)
        if missing:
            _error(
                errors,
                f"openapi.yaml: Problem schema must require RFC 9457 fields (missing {', '.join(missing)})",
            )

    security_schemes = optional_mapping(
        components, "securitySchemes", "openapi.yaml components", errors
    )
    cookie = security_schemes.get("cookieAuth")
    if not isinstance(cookie, dict):
        _error(errors, "openapi.yaml: missing cookieAuth security scheme")
    else:
        if cookie.get("type") != "apiKey" or cookie.get("in") != "cookie":
            _error(errors, "openapi.yaml: cookieAuth must be an apiKey cookie scheme")
        if cookie.get("name") != "tq_session":
            _error(errors, "openapi.yaml: cookieAuth cookie name must be tq_session")

    def _check_problem_content(location: str, content: Any) -> None:
        if not isinstance(content, dict) or "application/problem+json" not in content:
            _error(
                errors,
                f"openapi.yaml: {location} must return application/problem+json",
            )
            return
        media = content.get("application/problem+json")
        schema = media.get("schema") if isinstance(media, dict) else None
        if not is_problem_schema(schema):
            _error(
                errors,
                f"openapi.yaml: {location} application/problem+json must use the Problem schema",
            )

    responses = optional_mapping(components, "responses", "openapi.yaml components", errors)
    for response_name in REQUIRED_PROBLEM_RESPONSES:
        response = responses.get(response_name)
        if not isinstance(response, dict):
            _error(errors, f"openapi.yaml: missing components.responses.{response_name}")
            continue
        _check_problem_content(
            f"response {response_name}", response.get("content")
        )

    def _check_failure_response(
        location: str, status: str, response: Any
    ) -> None:
        if not isinstance(status, str) or not status.startswith(("4", "5")):
            return
        if not isinstance(response, dict):
            _error(errors, f"openapi.yaml: {location} failure status {status} has no response object")
            return
        ref = response.get("$ref")
        if ref is not None:
            if not isinstance(ref, str) or not ref.startswith("#/components/responses/"):
                _error(
                    errors,
                    f"openapi.yaml: {location} failure status {status} references unsupported {ref!r}",
                )
                return
            component_name = ref.rsplit("/", 1)[-1]
            component = responses.get(component_name)
            if not isinstance(component, dict):
                _error(
                    errors,
                    f"openapi.yaml: {location} failure status {status} references missing response {ref}",
                )
                return
            _check_problem_content(
                f"{location} failure status {status} via {ref}", component.get("content")
            )
            return
        _check_problem_content(
            f"{location} failure status {status}", response.get("content")
        )

    # Every failure response across paths must be RFC 9457 problem details.
    for op_id, (path, method, operation) in operations.items():
        op_responses = optional_mapping(
            operation, "responses", f"openapi.yaml {op_id}", errors
        )
        for status, response in op_responses.items():
            _check_failure_response(
                f"{method.upper()} {path}", str(status), response
            )

    sse_operation = operations.get("roomEventsStream")
    if sse_operation is not None:
        _, _, operation = sse_operation
        op_responses = optional_mapping(operation, "responses", "openapi.yaml roomEventsStream", errors)
        responses_200 = op_responses.get("200")
        content = responses_200.get("content") if isinstance(responses_200, dict) else None
        if not isinstance(content, dict) or "text/event-stream" not in content:
            _error(
                errors,
                "openapi.yaml: roomEventsStream 200 response must declare text/event-stream content",
            )
        params = operation.get("parameters") or []
        if not isinstance(params, list):
            _error(errors, "openapi.yaml: roomEventsStream parameters must be a list")
            params = []
        header_names = {
            p.get("name") for p in params if isinstance(p, dict) and p.get("in") == "header"
        }
        if "Last-Event-ID" not in header_names:
            _error(
                errors,
                "openapi.yaml: roomEventsStream must declare the Last-Event-ID header parameter",
            )


def validate_events_structure(events_doc: dict[str, Any], errors: list[str]) -> None:
    for key in REQUIRED_EVENT_TOP_LEVEL:
        if key not in events_doc:
            _error(errors, f"events.yaml: missing required key {key}")

    if not is_integer(events_doc.get("version")) or events_doc.get("version") != 1:
        _error(errors, f"events.yaml: version must be 1 (found {events_doc.get('version')!r})")
    if events_doc.get("media_type") != "text/event-stream":
        _error(errors, "events.yaml: media_type must be text/event-stream")
    if events_doc.get("endpoint") != SSE_PATH:
        _error(errors, f"events.yaml: endpoint must be {SSE_PATH}")

    cursor = optional_mapping(events_doc, "cursor", "events.yaml", errors)
    if cursor.get("header") != "Last-Event-ID":
        _error(errors, "events.yaml: cursor.header must be Last-Event-ID")
    if cursor.get("frame_field") != "id":
        _error(errors, "events.yaml: cursor.frame_field must be id")

    framing = optional_mapping(events_doc, "framing", "events.yaml", errors)
    durable_frame = str(framing.get("durable_frame", ""))
    for token in ("id:", "event:", "data:"):
        if token not in durable_frame:
            _error(errors, f"events.yaml: framing.durable_frame must define {token}")
    if not framing.get("control_frame"):
        _error(errors, "events.yaml: framing.control_frame is required")

    ordering = optional_mapping(events_doc, "ordering", "events.yaml", errors)
    if ordering.get("scope") != "room":
        _error(errors, "events.yaml: ordering.scope must be room")
    if ordering.get("strict_increase") is not True:
        _error(errors, "events.yaml: ordering.strict_increase must be true")

    heartbeat = optional_mapping(events_doc, "heartbeat", "events.yaml", errors)
    if heartbeat.get("event") != "heartbeat":
        _error(errors, "events.yaml: heartbeat.event must be heartbeat")
    interval = heartbeat.get("interval_seconds")
    if not is_positive_integer(interval):
        _error(errors, "events.yaml: heartbeat.interval_seconds must be a positive integer")
    if heartbeat.get("durable") is not False:
        _error(errors, "events.yaml: heartbeat must be non-durable")
    heartbeat_schema = heartbeat.get("data_schema")
    if not isinstance(heartbeat_schema, dict):
        _error(errors, "events.yaml: heartbeat.data_schema is required")
    else:
        _check_json_schema("events.yaml: heartbeat.data_schema", heartbeat_schema, errors)
        data_required = set(_required_fields(heartbeat_schema, "events.yaml: heartbeat.data_schema", errors))
        for field in ("at", "room_id"):
            if field not in data_required:
                _error(errors, f"events.yaml: heartbeat.data_schema must require {field}")

    reset = optional_mapping(events_doc, "reset", "events.yaml", errors)
    if reset.get("event") != "reset":
        _error(errors, "events.yaml: reset.event must be reset")
    if reset.get("requires_snapshot_before_resume") is not True:
        _error(errors, "events.yaml: reset must require a fresh snapshot before resuming")
    raw_reasons = reset.get("reasons")
    if not isinstance(raw_reasons, list):
        _error(errors, "events.yaml: reset.reasons must be a list")
        reasons: set[str] = set()
    else:
        reasons = {str(reason) for reason in raw_reasons}
    unknown_reasons = sorted(reasons - SSE_RESET_REASONS)
    if unknown_reasons:
        _error(errors, f"events.yaml: reset.reasons contains unknown reasons {unknown_reasons}")
    for required_reason in ("replay_expired", "sequence_gap"):
        if required_reason not in reasons:
            _error(errors, f"events.yaml: reset.reasons must include {required_reason}")
    reset_schema = reset.get("data_schema")
    if not isinstance(reset_schema, dict):
        _error(errors, "events.yaml: reset.data_schema is required")
    else:
        _check_json_schema("events.yaml: reset.data_schema", reset_schema, errors)
        required = set(_required_fields(reset_schema, "events.yaml: reset.data_schema", errors))
        for field in ("required", "reason", "snapshot_url"):
            if field not in required:
                _error(errors, f"events.yaml: reset.data_schema must require {field}")

    queues = optional_mapping(events_doc, "bounded_queues", "events.yaml", errors)
    bound = queues.get("subscriber_queue_bound")
    if not is_positive_integer(bound):
        _error(errors, "events.yaml: bounded_queues.subscriber_queue_bound must be positive")
    if queues.get("writer_blocking") != "forbidden":
        _error(errors, "events.yaml: bounded_queues.writer_blocking must be forbidden")

    retention = optional_mapping(events_doc, "retention", "events.yaml", errors)
    for field in ("min_hours", "min_events"):
        value = retention.get(field)
        if not is_positive_integer(value):
            _error(errors, f"events.yaml: retention.{field} must be a positive integer")

    envelope = events_doc.get("event_envelope_schema")
    if not isinstance(envelope, dict):
        _error(errors, "events.yaml: event_envelope_schema must be a mapping")
    else:
        _check_json_schema("events.yaml: event_envelope_schema", envelope, errors)
        required = set(_required_fields(envelope, "events.yaml: event_envelope_schema", errors))
        missing = sorted(REQUIRED_ENVELOPE_FIELDS - required)
        if missing:
            _error(
                errors,
                f"events.yaml: event_envelope_schema must require {', '.join(missing)}",
            )

    events = events_doc.get("events")
    if not isinstance(events, list) or not events:
        _error(errors, "events.yaml: events must be a non-empty list")
        return
    seen_names: set[str] = set()
    for entry in events:
        if not isinstance(entry, dict):
            _error(errors, "events.yaml: every events entry must be an object")
            continue
        name = str(entry.get("name", ""))
        if not EVENT_NAME_PATTERN.match(name):
            _error(errors, f"events.yaml: invalid event name {name!r}")
        if name in seen_names:
            _error(errors, f"events.yaml: duplicate event name {name!r}")
        seen_names.add(name)
        if entry.get("durable") is not True:
            _error(errors, f"events.yaml: durable event {name!r} must declare durable: true")
        payload_schema = entry.get("payload_schema")
        if not isinstance(payload_schema, dict):
            _error(errors, f"events.yaml: event {name!r} is missing payload_schema")
            continue
        _check_json_schema(f"events.yaml: {name}.payload_schema", payload_schema, errors)
        payload_required = set(
            _required_fields(payload_schema, f"events.yaml: {name}.payload_schema", errors)
        )
        if not payload_required:
            _error(errors, f"events.yaml: event {name!r} payload_schema must require fields")


def _required_fields(schema: dict[str, Any], label: str, errors: list[str]) -> list[str]:
    required = schema.get("required")
    if required is None:
        return []
    if not isinstance(required, list) or not all(isinstance(field, str) for field in required):
        _error(errors, f"{label}: required must be a list of field names")
        return []
    return list(required)


def _check_json_schema(label: str, schema: dict[str, Any], errors: list[str]) -> None:
    try:
        Draft202012Validator.check_schema(schema)
    except jsonschema.SchemaError as exc:
        _error(errors, f"{label}: invalid JSON Schema: {' '.join(exc.message.split())[:300]}")


def validate_examples(
    contract_root: Path, openapi_doc: dict[str, Any], errors: list[str], summary: dict[str, Any]
) -> None:
    examples_dir = contract_root / "examples"
    summary["examples"] = 0
    if not examples_dir.is_dir():
        return
    registry = _build_registry(openapi_doc)
    schemas = ((openapi_doc.get("components") or {}).get("schemas") or {})
    if not isinstance(schemas, dict):
        schemas = {}
    for example_path in sorted(examples_dir.glob("*.json")):
        stem = example_path.stem
        schema_name = EXAMPLE_SCHEMA_MAP.get(stem)
        if schema_name is None:
            _error(
                errors,
                f"examples/{example_path.name}: no schema mapping is declared for this example "
                f"(allowed stems: {', '.join(sorted(EXAMPLE_SCHEMA_MAP))})",
            )
            continue
        if schema_name not in schemas:
            _error(
                errors,
                f"examples/{example_path.name}: mapped schema {schema_name} is missing from openapi.yaml",
            )
            continue
        try:
            payload = json.loads(example_path.read_text(encoding="utf-8"))
        except json.JSONDecodeError as exc:
            _error(errors, f"examples/{example_path.name}: invalid JSON: {exc}")
            continue
        try:
            validator = _schema_validator(schema_name, registry)
            problems = _jsonschema_errors(validator, payload)
        except Exception as exc:  # unresolved refs or malformed schema objects
            _error(
                errors,
                f"examples/{example_path.name}: could not validate against {schema_name}: "
                f"{' '.join(str(exc).split())[:300]}",
            )
            continue
        if problems:
            for problem in problems:
                _error(
                    errors,
                    f"examples/{example_path.name} does not conform to {schema_name}: {problem}",
                )
        else:
            summary["examples"] += 1


def parse_sse_frames(text: str, errors: list[str]) -> list[list[str]]:
    normalized = text.replace("\r\n", "\n").replace("\r", "\n")
    blocks = re.split(r"\n\n+", normalized.strip("\n"))
    frames: list[list[str]] = []
    for block in blocks:
        lines = [line for line in block.split("\n") if line != ""]
        if not lines:
            continue
        if all(line.startswith(":") for line in lines):
            continue
        frames.append(lines)
    return frames


def validate_transcript(
    contract_root: Path, events_doc: dict[str, Any], errors: list[str], summary: dict[str, Any]
) -> None:
    transcript_path = contract_root / "examples" / "events.stream.txt"
    summary["transcript"] = "absent"
    if not transcript_path.is_file():
        return
    summary["transcript"] = "present"
    text = transcript_path.read_text(encoding="utf-8")
    normalized_text = text.replace("\r\n", "\n").replace("\r", "\n")
    if not normalized_text.endswith("\n\n"):
        _error(
            errors,
            "events.stream.txt: transcript must terminate its final frame with a blank line",
        )
    frames = parse_sse_frames(normalized_text, errors)
    if not frames:
        _error(errors, "events.stream.txt: transcript contains no SSE frames")
        return

    heartbeat_obj = events_doc.get("heartbeat")
    heartbeat_obj = heartbeat_obj if isinstance(heartbeat_obj, dict) else {}
    reset_obj = events_doc.get("reset")
    reset_obj = reset_obj if isinstance(reset_obj, dict) else {}
    envelope_schema = events_doc.get("event_envelope_schema")
    heartbeat_schema = heartbeat_obj.get("data_schema") or {}
    reset_schema = reset_obj.get("data_schema") or {}
    envelope_validator = _json_schema_validator(envelope_schema if isinstance(envelope_schema, dict) else {})
    heartbeat_validator = _json_schema_validator(heartbeat_schema if isinstance(heartbeat_schema, dict) else {})
    reset_validator = _json_schema_validator(reset_schema if isinstance(reset_schema, dict) else {})
    event_payload_validators = {
        entry.get("name"): _json_schema_validator(
            entry.get("payload_schema") if isinstance(entry.get("payload_schema"), dict) else {}
        )
        for entry in (events_doc.get("events") or [])
        if isinstance(entry, dict)
    }
    durable_names = set(event_payload_validators)

    previous_seq: int | None = None
    transcript_room: str | None = None
    durable_count = 0
    heartbeat_count = 0
    reset_count = 0

    for index, lines in enumerate(frames, start=1):
        label = f"events.stream.txt frame {index}"
        fields: dict[str, str] = {}
        for line in lines:
            if line.startswith(":"):
                continue
            match = FRAME_FIELD_PATTERN.match(line)
            if not match:
                _error(errors, f"{label}: malformed SSE field line {line[:60]!r}")
                continue
            key, value = match.group(1), match.group(2)
            if key in fields:
                _error(errors, f"{label}: duplicate {key} field")
            fields[key] = value
        if "event" not in fields:
            _error(errors, f"{label}: missing event field")
            continue
        if "data" not in fields:
            _error(errors, f"{label}: missing data field")
            continue
        event_name = fields["event"]
        try:
            payload = json.loads(fields["data"])
        except json.JSONDecodeError as exc:
            _error(errors, f"{label}: data is not valid single-line JSON: {exc}")
            continue
        if not isinstance(payload, dict):
            _error(errors, f"{label}: data must be a JSON object")
            continue

        if event_name == "heartbeat":
            if "id" in fields:
                _error(errors, f"{label}: heartbeat frame must not carry an id")
            heartbeat_count += 1
            problems = _jsonschema_errors(heartbeat_validator, payload)
            for problem in problems:
                _error(errors, f"{label}: heartbeat data invalid: {problem}")
            room_id = payload.get("room_id")
            if transcript_room is None and isinstance(room_id, str):
                transcript_room = room_id
            elif isinstance(room_id, str) and room_id != transcript_room:
                _error(errors, f"{label}: heartbeat room_id {room_id!r} differs from transcript room")
            continue

        if event_name == "reset":
            if "id" in fields:
                _error(errors, f"{label}: reset frame must not carry an id")
            reset_count += 1
            problems = _jsonschema_errors(reset_validator, payload)
            for problem in problems:
                _error(errors, f"{label}: reset data invalid: {problem}")
            if payload.get("required") is not True:
                _error(errors, f"{label}: reset must require a fresh snapshot")
            continue

        if event_name not in durable_names:
            _error(errors, f"{label}: unknown event name {event_name!r}")
            continue
        durable_count += 1
        if "id" not in fields:
            _error(errors, f"{label}: durable event {event_name!r} must carry an id")
        else:
            if not re.match(r"^[0-9]+$", fields["id"]):
                _error(errors, f"{label}: id must be a decimal room sequence")
            else:
                frame_seq = int(fields["id"])
                if previous_seq is not None and frame_seq <= previous_seq:
                    _error(
                        errors,
                        f"{label}: room sequence {frame_seq} is not strictly greater than {previous_seq}",
                    )
                previous_seq = frame_seq
        problems = _jsonschema_errors(envelope_validator, payload)
        for problem in problems:
            _error(errors, f"{label}: envelope invalid: {problem}")
        if payload.get("event_type") != event_name:
            _error(
                errors,
                f"{label}: event field {event_name!r} does not match envelope event_type "
                f"{payload.get('event_type')!r}",
            )
        if "id" in fields and re.match(r"^[0-9]+$", fields["id"]):
            if payload.get("room_seq") != int(fields["id"]):
                _error(errors, f"{label}: frame id does not match envelope room_seq")
        room_id = payload.get("room_id")
        if isinstance(room_id, str):
            if transcript_room is None:
                transcript_room = room_id
            elif room_id != transcript_room:
                _error(errors, f"{label}: event room_id {room_id!r} differs from transcript room")
        payload_validator = event_payload_validators.get(event_name)
        if payload_validator is not None:
            inner = payload.get("payload")
            for problem in _jsonschema_errors(payload_validator, inner):
                _error(errors, f"{label}: {event_name} payload invalid: {problem}")
        else:
            _error(errors, f"{label}: event {event_name!r} has no payload schema")

    if durable_count == 0:
        _error(errors, "events.stream.txt: transcript must include at least one durable event frame")
    if heartbeat_count == 0:
        _error(errors, "events.stream.txt: transcript must demonstrate heartbeat framing")
    if reset_count == 0:
        _error(errors, "events.stream.txt: transcript must demonstrate reset behavior")


def validate_contracts(root: Path) -> tuple[list[str], dict[str, Any]]:
    """Validate every contract artifact under ``root/contracts``."""
    errors: list[str] = []
    summary: dict[str, Any] = {"root": str(root)}
    contract_root = root / "contracts"

    openapi_doc = load_yaml_file(contract_root / "openapi.yaml", errors)
    if isinstance(openapi_doc, dict):
        summary["openapi_version"] = (openapi_doc.get("info") or {}).get("version")
        validate_openapi_structure(openapi_doc, errors)
        validate_examples(contract_root, openapi_doc, errors, summary)
    elif openapi_doc is not None:
        _error(errors, "openapi.yaml: document root must be a mapping")

    events_doc = load_yaml_file(contract_root / "events.yaml", errors)
    if isinstance(events_doc, dict):
        validate_events_structure(events_doc, errors)
        summary["events"] = [
            entry.get("name") for entry in (events_doc.get("events") or []) if isinstance(entry, dict)
        ]
        validate_transcript(contract_root, events_doc, errors, summary)
    elif events_doc is not None:
        _error(errors, "events.yaml: document root must be a mapping")

    return errors, summary


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Validate TerminalQ contract artifacts.")
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Repository root containing contracts/ (defaults to this script's parent).",
    )
    args = parser.parse_args(argv)
    errors, summary = validate_contracts(args.root.resolve())
    if errors:
        for error in errors:
            sys.stderr.write(f"contract error: {error}\n")
        sys.stderr.write(f"contracts invalid: {len(errors)} discrepancy(ies)\n")
        return 1
    print(
        "contracts valid: "
        f"openapi={summary.get('openapi_version')} "
        f"events={len(summary.get('events') or [])} "
        f"examples={summary.get('examples', 0)} "
        f"transcript={summary.get('transcript', 'absent')}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
