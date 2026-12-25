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
"""Enforce additive-only v1 contract compatibility and major-version rules.

Wraps and extends ``contracts/validate.py``'s frozen baseline compatibility
engine without duplicating its normalization or shape-checking logic:

* Verifies ``contracts/v1-baseline.json`` containment, strict JSON parsing,
  payload digest, and pinned ``validate.BASELINE_DIGEST``.
* Validates ``contracts/openapi.yaml`` and ``contracts/events.yaml`` structural
  and security invariants via ``validate.validate_openapi_structure`` and
  ``validate.validate_events_structure``.
* Enforces additive-only compatibility against the frozen v1 baseline across
  all four breaking classes (schema, event, authorization, behavioral), plus
  supplemental compatibility checks (strict semver without leading zeros,
  semver non-regression, ``anyOf`` branch count stability, forbidden new
  ``in: cookie`` parameters, top-level ``security`` non-weakening, forbidden
  new required response headers, and RFC 9457 failure media-type exclusivity).
* Rejects breaking v1 changes with exit code 1 and an explicit requirement for
  a new major interface version (``/api/v2`` and ``terminalq-sse-v2``).
* Accepts valid major-version bumps (strictly greater major version with
  aligned ``/api/vN`` paths, cookie scope, and ``terminalq-sse-vN``).
* Detects and records every backward-compatible additive change within v1
  (new operations, optional properties, schemas, optional parameters, optional
  response headers, component definitions, negotiated media types, durable SSE
  events, and minor/patch version bumps).

The module is importable: ``check_compatibility(root)`` returns a structured
report dictionary for programmatic callers, gate scripts, and tests.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

CONTRACTS_DIR = Path(__file__).resolve().parent
if str(CONTRACTS_DIR) not in sys.path:
    sys.path.insert(0, str(CONTRACTS_DIR))

import validate  # noqa: E402

STRICT_SEMVER_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")

BREAKING_CATEGORIES = (
    "schema",
    "event",
    "authorization",
    "behavioral",
    "version",
    "baseline",
)


def parse_strict_semver(version: str) -> tuple[int, int, int] | None:
    match = STRICT_SEMVER_RE.match(version)
    if match is None:
        return None
    return int(match.group(1)), int(match.group(2)), int(match.group(3))


def classify_error(message: str) -> str:
    """Classify a validation or compatibility error into a canonical category."""
    lowered = message.lower()

    # 1. Baseline integrity and file-level containment / parse failures
    baseline_markers = (
        "baseline digest",
        "digest does not match",
        "missing required contract artifact",
        "symbolic link",
        "escapes repository root",
        "must be a contained regular file",
        "must be a directory",
        "cannot read ",
        "invalid yaml",
        "invalid or ambiguous json",
        "document is empty",
        "document root must be a mapping",
        f"interface must be {validate.EXPECTED_BASELINE_INTERFACE}",
    )
    if any(marker in lowered for marker in baseline_markers):
        return "baseline"

    # 2. Version and major-version transition rules
    version_markers = (
        "major version",
        "info.version",
        "openapi version must be",
        "must be versioned under /api/v",
        "sse interface identifier",
        "events.yaml: version must be",
        "events.yaml: interface must be",
        "semver regression",
    )
    if any(marker in lowered for marker in version_markers):
        return "version"

    # 3. Authorization and security boundaries
    auth_markers = (
        "security",
        "cookieauth",
        "tq_session",
        "set-cookie",
        "credential",
        "bootstraprequest",
        "authorization_change_rule",
        "authorization_changed",
        "events.yaml: auth.",
        "breaking sse change to auth",
        "cookie parameter",
        "in: cookie",
        "session schema",
        "principal schema",
        "principal must require",
    )
    if any(marker in lowered for marker in auth_markers):
        return "authorization"

    # 4. SSE event contract changes
    event_markers = (
        "events.yaml:",
        "v1 baseline sse",
        "v1 baseline event payload",
        "breaking sse change",
        "breaking entity binding change",
        "payload schema for event",
        "roomeventsstream description must name interface",
        "roomeventsstream 200 response must declare text/event-stream",
        "roomeventsstream 200 content-type header",
        "roomeventsstream must declare the last-event-id",
    )
    if any(marker in lowered for marker in event_markers) or ": event '" in lowered:
        return "event"

    # 5. Behavioral contract changes (operations, status codes, headers,
    #    RFC 9457 problem codes, parameters, request/response framing, servers)
    if "schema" in lowered and any(
        token in lowered
        for token in (
            "v1 baseline schema ",
            "component schema ",
            " schema:",
            " schema ",
            "invalid json schema",
            "object schema must set additionalproperties",
        )
    ):
        # Problem variant schema rules (status/code/detail/title/type/errors)
        # are behavioral error-contract guarantees even though they live under
        # components.schemas.
        problem_behavioral_markers = (
            "problem",
            "allow exactly codes",
            "bind payload status",
            "safe constant",
            "rfc 9457",
            "forbid errors",
            "errors requirement",
            "field error",
        )
        if any(marker in lowered for marker in problem_behavioral_markers) and (
            not lowered.startswith("v1 baseline schema ")
        ):
            return "behavioral"
        return "schema"

    behavioral_markers = (
        "problem",
        "rfc 9457",
        "allow exactly codes",
        "bind payload status",
        "conflict semantics",
        "operation-specific 401",
        "cache-control",
        "cachecontrolnostore",
        "header",
        "response status",
        "redirect status",
        "unbounded 'default' response",
        "must declare failure response",
        "success status",
        "servers",
        "operation was removed",
        "required operation",
        "duplicate operationid",
        "lacks operationid",
        "changed path or method",
        "normative operation",
        "was removed",
        "removed method",
        "parameter",
        "request body",
        "content type",
        "media type",
        "component response",
        "path item $ref",
        "has no operation object",
    )
    if any(marker in lowered for marker in behavioral_markers):
        return "behavioral"

    # 6. Fallback schema changes
    schema_markers = (
        "breaking required-field",
        "breaking removed property",
        "breaking added constraint",
        "breaking $ref change",
        "breaking change from inline schema",
        "breaking items",
        "breaking allof",
        "breaking oneof",
        "breaking anyof",
        "breaking discriminator",
        "breaking unrecognized schema",
        "additionalproperties",
        "schema",
    )
    if any(marker in lowered for marker in schema_markers):
        return "schema"

    return "behavioral"


def _check_anyof_branch_counts(
    base: Any, current: Any, label: str, errors: list[str], depth: int = 0
) -> None:
    """Enforce strict anyOf branch-count stability matching oneOf/enum."""
    if depth > 40 or not isinstance(base, dict) or not isinstance(current, dict):
        return
    base_anyof = base.get("anyOf")
    current_anyof = current.get("anyOf")
    if isinstance(base_anyof, list) and isinstance(current_anyof, list):
        if len(current_anyof) != len(base_anyof):
            errors.append(
                f"{label}: breaking anyOf branch count change "
                f"{len(base_anyof)} -> {len(current_anyof)}"
            )
    base_props = base.get("properties")
    current_props = current.get("properties")
    if isinstance(base_props, dict) and isinstance(current_props, dict):
        for prop_name in sorted(base_props):
            if prop_name in current_props:
                _check_anyof_branch_counts(
                    base_props[prop_name],
                    current_props[prop_name],
                    f"{label}.{prop_name}",
                    errors,
                    depth + 1,
                )
    if isinstance(base.get("items"), dict) and isinstance(current.get("items"), dict):
        _check_anyof_branch_counts(
            base["items"], current["items"], f"{label}.items", errors, depth + 1
        )


def _check_supplemental_v1_rules(
    openapi_doc: dict[str, Any],
    baseline: dict[str, Any],
    current_snapshot: dict[str, Any],
    errors: list[str],
) -> None:
    """Supplemental fail-closed compatibility checks complementing validate.py."""
    # 1. Top-level security must not weaken default-deny or add non-cookie schemes.
    top_security = openapi_doc.get("security")
    if top_security is not None and top_security != [{"cookieAuth": []}]:
        errors.append(
            "openapi.yaml: breaking top-level security declaration "
            f"(found {top_security!r}; only per-operation cookieAuth or "
            "[{'cookieAuth': []}] is permitted)"
        )

    # 2. Forbid `in: cookie` parameters (cookieAuth exclusively owns cookie transport).
    paths = openapi_doc.get("paths") if isinstance(openapi_doc.get("paths"), dict) else {}
    for path, methods in sorted(paths.items()):
        if not isinstance(methods, dict):
            continue
        for param in methods.get("parameters") or []:
            if isinstance(param, dict) and param.get("in") == "cookie":
                errors.append(
                    f"openapi.yaml: path {path} declares forbidden in: cookie parameter "
                    f"{param.get('name')!r}; cookieAuth owns cookie transport"
                )
        for method, op in sorted(methods.items()):
            if str(method).lower() not in validate.OPENAPI_HTTP_METHODS or not isinstance(op, dict):
                continue
            op_id = op.get("operationId") or f"{method.upper()} {path}"
            for param in op.get("parameters") or []:
                if isinstance(param, dict) and param.get("in") == "cookie":
                    errors.append(
                        f"openapi.yaml: operation {op_id} declares forbidden in: cookie parameter "
                        f"{param.get('name')!r}; cookieAuth owns cookie transport"
                    )
    components = (
        openapi_doc.get("components") if isinstance(openapi_doc.get("components"), dict) else {}
    )
    for param_name, param in sorted(
        (components.get("parameters") if isinstance(components.get("parameters"), dict) else {}).items()
    ):
        if isinstance(param, dict) and param.get("in") == "cookie":
            errors.append(
                f"openapi.yaml: components.parameters.{param_name} declares forbidden "
                "in: cookie parameter; cookieAuth owns cookie transport"
            )

    # 3. Forbid adding a new required=true response header on baseline responses,
    #    forbid adding non-problem media types on baseline 4xx/5xx responses,
    #    and forbid extra media types when Content-Type is fixed by const.
    base_ops = baseline.get("operations") if isinstance(baseline.get("operations"), dict) else {}
    curr_ops = current_snapshot.get("operations") or {}
    curr_header_components = current_snapshot.get("header_components") or {}

    def _header_is_required(header_shape: Any) -> bool:
        if not isinstance(header_shape, dict):
            return False
        if "ref" in header_shape:
            target = curr_header_components.get(header_shape["ref"])
            return bool(target.get("required", False)) if isinstance(target, dict) else False
        return bool(header_shape.get("required", False))

    def _fixed_content_type(headers_map: Any) -> str | None:
        if not isinstance(headers_map, dict):
            return None
        for header_name, header_shape in headers_map.items():
            if isinstance(header_name, str) and header_name.lower() == "content-type":
                schema = header_shape.get("schema") if isinstance(header_shape, dict) else None
                if isinstance(schema, dict) and isinstance(schema.get("const"), str):
                    return schema["const"]
        return None

    def _check_added_response_constraints(
        base_resp: Any, curr_resp: Any, label: str, is_failure: bool
    ) -> None:
        if (
            not isinstance(base_resp, dict)
            or not isinstance(curr_resp, dict)
            or "ref" in base_resp
            or "ref" in curr_resp
        ):
            return
        base_headers = base_resp.get("headers") if isinstance(base_resp.get("headers"), dict) else {}
        curr_headers = curr_resp.get("headers") if isinstance(curr_resp.get("headers"), dict) else {}
        for header_name in sorted(set(curr_headers) - set(base_headers)):
            if _header_is_required(curr_headers[header_name]):
                errors.append(
                    f"{label}: breaking added required response header {header_name!r}"
                )
        base_content = base_resp.get("content") if isinstance(base_resp.get("content"), dict) else {}
        curr_content = curr_resp.get("content") if isinstance(curr_resp.get("content"), dict) else {}
        fixed_ct = _fixed_content_type(base_headers)
        for media_type in sorted(set(curr_content) - set(base_content)):
            if is_failure and media_type != "application/problem+json":
                errors.append(
                    f"{label}: breaking added non-problem media type {media_type!r} "
                    "on RFC 9457 failure response"
                )
            elif fixed_ct is not None and media_type != fixed_ct:
                errors.append(
                    f"{label}: breaking added media type {media_type!r} incompatible "
                    f"with fixed Content-Type {fixed_ct!r}"
                )

    for op_name in sorted(base_ops):
        base_op = base_ops[op_name]
        curr_op = curr_ops.get(op_name)
        if not isinstance(base_op, dict) or not isinstance(curr_op, dict):
            continue
        base_resps = base_op.get("responses") if isinstance(base_op.get("responses"), dict) else {}
        curr_resps = curr_op.get("responses") if isinstance(curr_op.get("responses"), dict) else {}
        for status in sorted(base_resps):
            if status in curr_resps:
                _check_added_response_constraints(
                    base_resps[status],
                    curr_resps[status],
                    f"v1 baseline operation {op_name} response {status}",
                    is_failure=str(status).startswith(("4", "5")),
                )

    base_comp_resps = (
        baseline.get("response_components")
        if isinstance(baseline.get("response_components"), dict)
        else {}
    )
    curr_comp_resps = current_snapshot.get("response_components") or {}
    for resp_name in sorted(base_comp_resps):
        if resp_name in curr_comp_resps:
            base_content = (
                base_comp_resps[resp_name].get("content")
                if isinstance(base_comp_resps[resp_name], dict)
                else {}
            )
            is_problem_component = (
                isinstance(base_content, dict) and "application/problem+json" in base_content
            )
            _check_added_response_constraints(
                base_comp_resps[resp_name],
                curr_comp_resps[resp_name],
                f"v1 baseline component response {resp_name}",
                is_failure=is_problem_component,
            )

    # 4. Strict anyOf branch-count stability across schemas and events.
    base_schemas = baseline.get("schemas") if isinstance(baseline.get("schemas"), dict) else {}
    curr_schemas = current_snapshot.get("schemas") or {}
    for schema_name in sorted(base_schemas):
        if schema_name in curr_schemas:
            _check_anyof_branch_counts(
                base_schemas[schema_name],
                curr_schemas[schema_name],
                f"v1 baseline schema {schema_name}",
                errors,
            )

    base_events = baseline.get("events") if isinstance(baseline.get("events"), dict) else {}
    curr_events = current_snapshot.get("events") or {}
    _check_anyof_branch_counts(
        base_events.get("envelope"),
        curr_events.get("envelope"),
        "v1 baseline SSE envelope",
        errors,
    )
    base_payloads = (
        base_events.get("payloads") if isinstance(base_events.get("payloads"), dict) else {}
    )
    curr_payloads = curr_events.get("payloads") or {}
    for event_name in sorted(base_payloads):
        if event_name in curr_payloads:
            _check_anyof_branch_counts(
                base_payloads[event_name],
                curr_payloads[event_name],
                f"v1 baseline event payload {event_name}",
                errors,
            )


def _describe_schema_type(prop_schema: Any) -> str:
    if not isinstance(prop_schema, dict):
        return "unknown"
    if "ref" in prop_schema:
        return f"$ref:{prop_schema['ref']}"
    schema_type = prop_schema.get("type")
    if isinstance(schema_type, list):
        return "|".join(str(part) for part in schema_type)
    if isinstance(schema_type, str):
        return schema_type
    return "schema"


def _collect_schema_optional_additions(
    base: Any,
    current: Any,
    target_prefix: str,
    category: str,
    kind: str,
    additions: list[dict[str, str]],
    depth: int = 0,
) -> None:
    if depth > 40 or not isinstance(base, dict) or not isinstance(current, dict):
        return
    base_props = base.get("properties") if isinstance(base.get("properties"), dict) else {}
    curr_props = current.get("properties") if isinstance(current.get("properties"), dict) else {}
    curr_required = set(current.get("required") or [])
    for prop_name in sorted(curr_props):
        prop_target = f"{target_prefix}.{prop_name}"
        if prop_name not in base_props:
            if prop_name not in curr_required:
                additions.append(
                    {
                        "category": category,
                        "kind": kind,
                        "target": prop_target,
                        "detail": (
                            f"added optional property {prop_name!r} "
                            f"({_describe_schema_type(curr_props[prop_name])})"
                        ),
                    }
                )
        else:
            _collect_schema_optional_additions(
                base_props[prop_name],
                curr_props[prop_name],
                prop_target,
                category,
                kind,
                additions,
                depth + 1,
            )
    if isinstance(base.get("items"), dict) and isinstance(current.get("items"), dict):
        _collect_schema_optional_additions(
            base["items"],
            current["items"],
            f"{target_prefix}[]",
            category,
            kind,
            additions,
            depth + 1,
        )


def collect_additive_changes(
    baseline: dict[str, Any], current_snapshot: dict[str, Any]
) -> list[dict[str, str]]:
    """Detect and record all backward-compatible additive changes within v1."""
    additions: list[dict[str, str]] = []

    # 1. Minor / patch version bump within the same major version
    base_version = str(baseline.get("openapi_version", ""))
    curr_version = str(current_snapshot.get("openapi_version", ""))
    base_semver = parse_strict_semver(base_version)
    curr_semver = parse_strict_semver(curr_version)
    if (
        base_semver is not None
        and curr_semver is not None
        and curr_semver[0] == base_semver[0]
        and curr_semver > base_semver
    ):
        additions.append(
            {
                "category": "version",
                "kind": "minor_or_patch_bump",
                "target": "openapi.info.version",
                "detail": f"{base_version} -> {curr_version}",
            }
        )

    # 2. Added operations and additive changes on baseline operations
    base_ops = baseline.get("operations") if isinstance(baseline.get("operations"), dict) else {}
    curr_ops = current_snapshot.get("operations") or {}
    curr_param_components = current_snapshot.get("parameter_components") or {}

    def _param_key(parameter: dict[str, Any]) -> tuple[str, ...]:
        if "ref" in parameter:
            return ("ref", str(parameter["ref"]))
        return ("name", str(parameter.get("name")), str(parameter.get("in")))

    def _param_is_optional(parameter: dict[str, Any]) -> bool:
        if "ref" in parameter:
            comp = curr_param_components.get(parameter["ref"])
            return not bool(comp.get("required", False)) if isinstance(comp, dict) else True
        return not bool(parameter.get("required", False))

    curr_header_components = current_snapshot.get("header_components") or {}

    def _header_is_optional(header_shape: Any) -> bool:
        if not isinstance(header_shape, dict):
            return False
        if "ref" in header_shape:
            target = curr_header_components.get(header_shape["ref"])
            return not bool(target.get("required", False)) if isinstance(target, dict) else True
        return not bool(header_shape.get("required", False))

    for op_name in sorted(set(curr_ops) - set(base_ops)):
        op = curr_ops[op_name]
        if isinstance(op, dict):
            method = str(op.get("method", "")).upper()
            path = str(op.get("path", ""))
            additions.append(
                {
                    "category": "operation",
                    "kind": "added_operation",
                    "target": op_name,
                    "detail": f"added operation {method} {path}",
                }
            )

    for op_name in sorted(base_ops):
        base_op = base_ops[op_name]
        curr_op = curr_ops.get(op_name)
        if not isinstance(base_op, dict) or not isinstance(curr_op, dict):
            continue

        # Added optional parameters
        base_param_keys = {
            _param_key(p) for p in (base_op.get("parameters") or []) if isinstance(p, dict)
        }
        curr_params = [p for p in (curr_op.get("parameters") or []) if isinstance(p, dict)]
        curr_params_by_key = {_param_key(p): p for p in curr_params}
        for key in sorted(set(curr_params_by_key) - base_param_keys):
            param = curr_params_by_key[key]
            if not _param_is_optional(param):
                continue
            if "ref" in param:
                detail = f"added optional referenced parameter {param['ref']!r}"
            else:
                detail = (
                    f"added optional {param.get('in')} parameter {param.get('name')!r}"
                )
            additions.append(
                {
                    "category": "parameter",
                    "kind": "added_optional_parameter",
                    "target": f"operation:{op_name}",
                    "detail": detail,
                }
            )

        # Added requestBody media types and inline optional properties
        base_body = base_op.get("request_body")
        curr_body = curr_op.get("request_body")
        if (
            isinstance(base_body, dict)
            and isinstance(curr_body, dict)
            and "ref" not in base_body
            and "ref" not in curr_body
        ):
            base_content = (
                base_body.get("content") if isinstance(base_body.get("content"), dict) else {}
            )
            curr_content = (
                curr_body.get("content") if isinstance(curr_body.get("content"), dict) else {}
            )
            for media_type in sorted(set(curr_content) - set(base_content)):
                additions.append(
                    {
                        "category": "content",
                        "kind": "added_media_type",
                        "target": f"operation:{op_name}.requestBody",
                        "detail": f"added request media type {media_type!r}",
                    }
                )
            for media_type in sorted(base_content):
                if media_type in curr_content:
                    _collect_schema_optional_additions(
                        base_content[media_type],
                        curr_content[media_type],
                        f"operation:{op_name}.requestBody[{media_type}]",
                        "schema",
                        "added_optional_property",
                        additions,
                    )

        # Added optional response headers, media types, and inline response optional properties
        base_resps = base_op.get("responses") if isinstance(base_op.get("responses"), dict) else {}
        curr_resps = curr_op.get("responses") if isinstance(curr_op.get("responses"), dict) else {}
        for status in sorted(base_resps):
            if status not in curr_resps:
                continue
            base_resp = base_resps[status]
            curr_resp = curr_resps[status]
            if (
                not isinstance(base_resp, dict)
                or not isinstance(curr_resp, dict)
                or "ref" in base_resp
                or "ref" in curr_resp
            ):
                continue
            base_headers = (
                base_resp.get("headers") if isinstance(base_resp.get("headers"), dict) else {}
            )
            curr_headers = (
                curr_resp.get("headers") if isinstance(curr_resp.get("headers"), dict) else {}
            )
            for header_name in sorted(set(curr_headers) - set(base_headers)):
                if _header_is_optional(curr_headers[header_name]):
                    additions.append(
                        {
                            "category": "header",
                            "kind": "added_optional_response_header",
                            "target": f"operation:{op_name}.responses.{status}",
                            "detail": f"added optional response header {header_name!r}",
                        }
                    )
            base_content = (
                base_resp.get("content") if isinstance(base_resp.get("content"), dict) else {}
            )
            curr_content = (
                curr_resp.get("content") if isinstance(curr_resp.get("content"), dict) else {}
            )
            for media_type in sorted(set(curr_content) - set(base_content)):
                if not str(status).startswith(("4", "5")):
                    additions.append(
                        {
                            "category": "content",
                            "kind": "added_media_type",
                            "target": f"operation:{op_name}.responses.{status}",
                            "detail": f"added response media type {media_type!r}",
                        }
                    )
            for media_type in sorted(base_content):
                if media_type in curr_content:
                    _collect_schema_optional_additions(
                        base_content[media_type],
                        curr_content[media_type],
                        f"operation:{op_name}.responses.{status}[{media_type}]",
                        "schema",
                        "added_optional_property",
                        additions,
                    )

    # 3. Added OpenAPI components (schemas, responses, requestBodies, headers, parameters)
    base_schemas = baseline.get("schemas") if isinstance(baseline.get("schemas"), dict) else {}
    curr_schemas = current_snapshot.get("schemas") or {}
    for schema_name in sorted(set(curr_schemas) - set(base_schemas)):
        additions.append(
            {
                "category": "schema",
                "kind": "added_schema",
                "target": f"schema:{schema_name}",
                "detail": f"added component schema {schema_name!r}",
            }
        )
    for schema_name in sorted(base_schemas):
        if schema_name in curr_schemas:
            _collect_schema_optional_additions(
                base_schemas[schema_name],
                curr_schemas[schema_name],
                f"schema:{schema_name}",
                "schema",
                "added_optional_property",
                additions,
            )

    component_specs = (
        ("response_components", "header", "added_component_response", "components.responses"),
        ("request_body_components", "content", "added_component_request_body", "components.requestBodies"),
        ("header_components", "header", "added_component_header", "components.headers"),
        ("parameter_components", "parameter", "added_component_parameter", "components.parameters"),
    )
    for key, category, kind, prefix in component_specs:
        base_comp = baseline.get(key) if isinstance(baseline.get(key), dict) else {}
        curr_comp = current_snapshot.get(key) or {}
        for comp_name in sorted(set(curr_comp) - set(base_comp)):
            additions.append(
                {
                    "category": category,
                    "kind": kind,
                    "target": f"{prefix}.{comp_name}",
                    "detail": f"added {prefix} entry {comp_name!r}",
                }
            )

    # Added optional response headers on baseline component responses
    base_comp_resps = (
        baseline.get("response_components")
        if isinstance(baseline.get("response_components"), dict)
        else {}
    )
    curr_comp_resps = current_snapshot.get("response_components") or {}
    for resp_name in sorted(base_comp_resps):
        if resp_name not in curr_comp_resps:
            continue
        base_resp = base_comp_resps[resp_name]
        curr_resp = curr_comp_resps[resp_name]
        if not isinstance(base_resp, dict) or not isinstance(curr_resp, dict):
            continue
        base_headers = (
            base_resp.get("headers") if isinstance(base_resp.get("headers"), dict) else {}
        )
        curr_headers = (
            curr_resp.get("headers") if isinstance(curr_resp.get("headers"), dict) else {}
        )
        for header_name in sorted(set(curr_headers) - set(base_headers)):
            if _header_is_optional(curr_headers[header_name]):
                additions.append(
                    {
                        "category": "header",
                        "kind": "added_optional_response_header",
                        "target": f"components.responses.{resp_name}",
                        "detail": f"added optional response header {header_name!r}",
                    }
                )

    # 4. Added durable SSE events and optional properties on SSE schemas
    base_events = baseline.get("events") if isinstance(baseline.get("events"), dict) else {}
    curr_events = current_snapshot.get("events") or {}
    base_event_names = set(base_events.get("event_names") or [])
    curr_event_names = set(curr_events.get("event_names") or [])
    curr_bindings = curr_events.get("entity_bindings") or {}
    for event_name in sorted(curr_event_names - base_event_names):
        binding = curr_bindings.get(event_name) if isinstance(curr_bindings, dict) else None
        entity_field = (
            binding.get("entity_id_field") if isinstance(binding, dict) else None
        )
        suffix = f" (entity_id_field={entity_field})" if isinstance(entity_field, str) else ""
        additions.append(
            {
                "category": "event",
                "kind": "added_event",
                "target": f"sse:event:{event_name}",
                "detail": f"added durable SSE event {event_name!r}{suffix}",
            }
        )

    _collect_schema_optional_additions(
        base_events.get("envelope"),
        curr_events.get("envelope"),
        "sse:envelope",
        "event",
        "added_event_optional_property",
        additions,
    )
    base_payloads = (
        base_events.get("payloads") if isinstance(base_events.get("payloads"), dict) else {}
    )
    curr_payloads = curr_events.get("payloads") or {}
    for event_name in sorted(base_payloads):
        if event_name in curr_payloads:
            _collect_schema_optional_additions(
                base_payloads[event_name],
                curr_payloads[event_name],
                f"sse:event:{event_name}",
                "event",
                "added_event_optional_property",
                additions,
            )
    for key, prefix in (("heartbeat_data", "sse:heartbeat"), ("reset_data", "sse:reset")):
        _collect_schema_optional_additions(
            base_events.get(key),
            curr_events.get(key),
            prefix,
            "event",
            "added_event_optional_property",
            additions,
        )

    additions.sort(key=lambda item: (item["category"], item["kind"], item["target"], item["detail"]))
    return additions


def check_compatibility(root: Path) -> dict[str, Any]:
    """Evaluate contract compatibility against the frozen v1 baseline under ``root``."""
    root_path = Path(os.path.abspath(root))
    contract_root = root_path / "contracts"

    raw_errors: list[tuple[str, str]] = []  # (source, message)
    baseline_version: str | None = None
    baseline_major: str | None = None
    candidate_version: str | None = None
    candidate_major: str | None = None
    baseline_state = "missing"
    additive_changes: list[dict[str, str]] = []

    def _add_errors(source: str, messages: list[str]) -> None:
        for msg in messages:
            raw_errors.append((source, msg))

    dir_errors: list[str] = []
    if validate._contained_artifact(root_path, contract_root, "contracts", dir_errors, directory=True) is None:
        _add_errors("baseline", dir_errors)
        return _finalize_report(
            root_path=root_path,
            baseline_version=baseline_version,
            baseline_major=baseline_major,
            candidate_version=candidate_version,
            candidate_major=candidate_major,
            baseline_state=baseline_state,
            raw_errors=raw_errors,
            additive_changes=additive_changes,
        )

    load_errors: list[str] = []
    openapi_doc = validate.load_yaml_file(root_path, contract_root / "openapi.yaml", load_errors)
    events_doc = validate.load_yaml_file(root_path, contract_root / "events.yaml", load_errors)
    if openapi_doc is not None and not isinstance(openapi_doc, dict):
        load_errors.append("openapi.yaml: document root must be a mapping")
        openapi_doc = None
    if events_doc is not None and not isinstance(events_doc, dict):
        load_errors.append("events.yaml: document root must be a mapping")
        events_doc = None
    _add_errors("baseline", load_errors)

    # Load frozen baseline for version inspection and additive-change recording.
    # Only trust baseline contents for version/diff/additive comparisons when
    # the interface, self-digest, and pinned validate.BASELINE_DIGEST all match.
    baseline_doc: dict[str, Any] | None = None
    baseline_trusted = False
    baseline_load_errors: list[str] = []
    baseline_source = validate._contained_artifact(
        root_path,
        contract_root / validate.BASELINE_FILE,
        f"contracts/{validate.BASELINE_FILE}",
        baseline_load_errors,
    )
    if baseline_source is not None:
        try:
            parsed_baseline = validate.strict_json_loads(
                baseline_source.read_text(encoding="utf-8")
            )
            if isinstance(parsed_baseline, dict):
                computed = validate.baseline_digest(parsed_baseline)
                if (
                    parsed_baseline.get("interface") == validate.EXPECTED_BASELINE_INTERFACE
                    and parsed_baseline.get("digest") == computed
                    and computed == validate.BASELINE_DIGEST
                ):
                    baseline_doc = parsed_baseline
                    baseline_trusted = True
                    baseline_version = str(parsed_baseline.get("openapi_version", "")) or None
                    baseline_major = str(parsed_baseline.get("major", "1"))
        except (OSError, UnicodeError, ValueError):
            # validate.validate_baseline_compatibility reports exact sanitized errors.
            baseline_doc = None

    # Inspect candidate semantic version strictly (no leading zeros).
    effective_major = "1"
    if isinstance(openapi_doc, dict):
        info = openapi_doc.get("info")
        if isinstance(info, dict):
            raw_version = str(info.get("version", ""))
            candidate_version = raw_version or None
            parsed_candidate = parse_strict_semver(raw_version)
            if parsed_candidate is None:
                _add_errors(
                    "compat_policy",
                    [
                        f"openapi.yaml: info.version must be strict semantic version X.Y.Z "
                        f"without leading zeros (found {raw_version!r})"
                    ],
                )
                if re.match(r"^[0-9]+\.[0-9]+\.[0-9]+$", raw_version):
                    effective_major = raw_version.split(".", 1)[0]
                    candidate_major = effective_major
            else:
                effective_major = str(parsed_candidate[0])
                candidate_major = effective_major
                if baseline_version is not None:
                    parsed_base = parse_strict_semver(baseline_version)
                    if (
                        parsed_base is not None
                        and parsed_candidate[0] == parsed_base[0]
                        and parsed_candidate < parsed_base
                    ):
                        _add_errors(
                            "compat_policy",
                            [
                                f"openapi.yaml: info.version semver regression "
                                f"({raw_version!r} < baseline {baseline_version!r})"
                            ],
                        )

        structure_errors: list[str] = []
        validate.validate_openapi_structure(openapi_doc, structure_errors)
        _add_errors("structure", structure_errors)

    if isinstance(events_doc, dict):
        event_structure_errors: list[str] = []
        validate.validate_events_structure(events_doc, event_structure_errors, effective_major)
        _add_errors("structure", event_structure_errors)

    if isinstance(openapi_doc, dict) and isinstance(events_doc, dict):
        baseline_errors: list[str] = []
        baseline_summary: dict[str, Any] = {}
        validate.validate_baseline_compatibility(
            contract_root, openapi_doc, events_doc, baseline_errors, baseline_summary
        )
        baseline_state = str(baseline_summary.get("baseline", "missing"))
        _add_errors("baseline", baseline_errors)

        # Within the baseline major version, apply supplemental compatibility
        # rules and record all backward-compatible additive changes only against
        # a verified, digest-pinned baseline.
        if (
            baseline_trusted
            and isinstance(baseline_doc, dict)
            and candidate_major is not None
            and baseline_major is not None
            and candidate_major == baseline_major
        ):
            current_snapshot = validate.build_baseline_snapshot(openapi_doc, events_doc)
            supplemental_errors: list[str] = []
            _check_supplemental_v1_rules(
                openapi_doc, baseline_doc, current_snapshot, supplemental_errors
            )
            _add_errors("compat_policy", supplemental_errors)
            additive_changes = collect_additive_changes(baseline_doc, current_snapshot)
    elif baseline_load_errors:
        _add_errors("baseline", baseline_load_errors)

    return _finalize_report(
        root_path=root_path,
        baseline_version=baseline_version,
        baseline_major=baseline_major,
        candidate_version=candidate_version,
        candidate_major=candidate_major,
        baseline_state=baseline_state,
        raw_errors=raw_errors,
        additive_changes=additive_changes,
    )


def _finalize_report(
    *,
    root_path: Path,
    baseline_version: str | None,
    baseline_major: str | None,
    candidate_version: str | None,
    candidate_major: str | None,
    baseline_state: str,
    raw_errors: list[tuple[str, str]],
    additive_changes: list[dict[str, str]],
) -> dict[str, Any]:
    breaking_changes: list[dict[str, str]] = []
    seen: set[tuple[str, str]] = set()
    for source, message in raw_errors:
        category = classify_error(message)
        dedup_key = (category, message)
        if dedup_key in seen:
            continue
        seen.add(dedup_key)
        breaking_changes.append(
            {
                "category": category,
                "message": message,
                "source": source,
            }
        )

    breaking_by_category: dict[str, int] = {}
    for entry in breaking_changes:
        cat = entry["category"]
        breaking_by_category[cat] = breaking_by_category.get(cat, 0) + 1

    additive_by_category: dict[str, int] = {}
    for entry in additive_changes:
        cat = entry["category"]
        additive_by_category[cat] = additive_by_category.get(cat, 0) + 1

    compatible = len(breaking_changes) == 0
    if not compatible:
        status = "incompatible"
    elif baseline_state.startswith("new-major-v"):
        status = "new-major"
    elif additive_changes:
        status = "compatible-additive"
    else:
        status = "compatible-unchanged"

    # Any non-baseline breaking discrepancy (schema, event, authorization,
    # behavioral, or incomplete major-version bump) requires a new major version.
    requires_major_bump = any(
        entry["category"] != "baseline" for entry in breaking_changes
    )
    next_major = (
        int(baseline_major) + 1
        if isinstance(baseline_major, str) and baseline_major.isdigit()
        else 2
    )
    major_version_guidance = (
        f"Breaking changes are forbidden within v{baseline_major or '1'}; "
        f"publish a new major interface version (info.version >= {next_major}.0.0, "
        f"/api/v{next_major}/* paths, Path=/api/v{next_major} cookie scope, "
        f"and terminalq-sse-v{next_major})."
        if requires_major_bump
        else None
    )

    return {
        "compatible": compatible,
        "status": status,
        "root": str(root_path),
        "baseline_version": baseline_version,
        "baseline_major": baseline_major,
        "baseline_digest": validate.BASELINE_DIGEST,
        "baseline_state": baseline_state,
        "candidate_version": candidate_version,
        "candidate_major": candidate_major,
        "requires_major_bump": requires_major_bump,
        "major_version_guidance": major_version_guidance,
        "breaking_changes": breaking_changes,
        "additive_changes": additive_changes,
        "summary": {
            "breaking_count": len(breaking_changes),
            "breaking_by_category": dict(sorted(breaking_by_category.items())),
            "additive_count": len(additive_changes),
            "additive_by_category": dict(sorted(additive_by_category.items())),
        },
    }


def _write_record(record_path: Path, report: dict[str, Any]) -> str | None:
    """Write a JSON compatibility record, refusing symlinked targets."""
    target = Path(os.path.abspath(record_path))
    if target.is_symlink():
        return "record path must not be a symbolic link"
    if target.parent.is_symlink():
        return "record parent directory must not be a symbolic link"
    if target.exists() and target.is_dir():
        return "record path must be a regular file, not a directory"
    try:
        target.parent.mkdir(parents=True, exist_ok=True)
        if target.parent.is_symlink() or target.is_symlink():
            return "record path must not traverse a symbolic link"
        flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0)
        fd = os.open(str(target), flags, 0o644)
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(json.dumps(report, indent=2, sort_keys=True) + "\n")
    except OSError as exc:
        return f"cannot write compatibility record: {exc.__class__.__name__}"
    return None


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Enforce additive-only v1 contract compatibility and major-version "
            "bump rules for TerminalQ contracts."
        )
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Repository root containing contracts/ (defaults to this script's parent).",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit the full structured compatibility report as JSON on stdout.",
    )
    parser.add_argument(
        "--record",
        type=Path,
        default=None,
        help="Optional path to write the structured JSON compatibility record.",
    )
    args = parser.parse_args(argv)
    report = check_compatibility(args.root)

    if args.record is not None:
        write_error = _write_record(args.record, report)
        if write_error is not None:
            sys.stderr.write(f"compat error: {write_error}\n")
            return 1

    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
        return 0 if report["compatible"] else 1

    if not report["compatible"]:
        for entry in report["breaking_changes"]:
            sys.stderr.write(
                f"compat breaking [{entry['category']}]: {entry['message']}\n"
            )
        summary = report["summary"]
        if report["requires_major_bump"]:
            sys.stderr.write(
                f"contract compatibility failed: {summary['breaking_count']} breaking "
                f"discrepancy(ies); {report['major_version_guidance']}\n"
            )
        else:
            sys.stderr.write(
                f"contract compatibility failed: {summary['breaking_count']} "
                "baseline/artifact discrepancy(ies)\n"
            )
        return 1

    summary = report["summary"]
    print(
        "contract compatibility ok: "
        f"status={report['status']} "
        f"baseline=v{report['baseline_major']}({report['baseline_version']}) "
        f"candidate=v{report['candidate_major']}({report['candidate_version']}) "
        f"breaking=0 "
        f"additive={summary['additive_count']}"
    )
    for addition in report["additive_changes"]:
        print(
            f"additive [{addition['category']}/{addition['kind']}] "
            f"{addition['target']}: {addition['detail']}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
