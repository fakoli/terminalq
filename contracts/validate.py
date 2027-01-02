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
  operations, strict cookie authentication, RFC 9457 problem variants whose
  HTTP status and machine code are bound by schema, and SSE delivery linkage.
* ``contracts/events.yaml`` — machine-readable SSE definitions: interface
  identity, canonical durable event names, envelope, ordering, cursor, initial
  handshake, polling fallback, heartbeat framing, reset behavior, bounded
  queues, retention floors and JSON Schema validation of every declared
  payload schema (independent of ordinary JSON responses).
* ``contracts/v1-baseline.json`` — frozen v1 interface baseline. Additive
  changes (new optional fields, new operations, new event types) pass;
  breaking schema, event, authorization or behavioral changes are rejected
  unless the contract declares a new major interface version.
* Every golden payload under ``contracts/examples/*.json`` against the
  OpenAPI schema named by ``EXAMPLE_SCHEMA_MAP``. Unknown, malformed,
  non-conforming, unsupported or nested example files are reported by
  filename and never silently skipped.
* ``contracts/examples/events.stream.txt`` when present — SSE framing,
  identifiers, strictly increasing room sequences, envelope and payload
  schemas, heartbeat framing and reset behavior.

The module is importable: ``validate_contracts(root)`` returns
``(errors, summary)`` so gate scripts and tests can reuse it against
controlled fixture trees.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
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
EXPECTED_BASELINE_INTERFACE = "terminalq-openapi-v1"
BASELINE_FILE = "v1-baseline.json"
# SHA-256 digest of the reviewed frozen baseline payload (updated only through
# reviewed compatibility-policy changes, never silently from a candidate tree).
BASELINE_DIGEST = "0cd99b2136b26c5735e242fafc0ccde9570067b3cde0dcaff9220b002ccb6fb5"

REQUIRED_OPERATIONS = {
    "healthGet": ("/health", "get"),
    "sessionBootstrap": ("/session/bootstrap", "post"),
    "sessionCurrent": ("/session", "get"),
    "sessionLogin": ("/session/login", "post"),
    "sessionOptions": ("/session/options", "get"),
    "sessionPasskeyStart": ("/session/passkey/start", "post"),
    "sessionPasskeyFinish": ("/session/passkey/finish", "post"),
    "sessionRecoveryRequest": ("/session/recovery/request", "post"),
    "sessionRecoveryComplete": ("/session/recovery/complete", "post"),
    "sessionSecurity": ("/session/security", "get"),
    "passkeyRegister": ("/session/passkeys/register", "post"),
    "passkeyConfirm": ("/session/passkeys/confirm", "post"),
    "passkeyRemove": ("/session/passkeys/remove", "post"),
    "elevationStart": ("/session/elevation/start", "post"),
    "emailStart": ("/session/email/start", "post"),
    "elevationConfirm": ("/session/elevation/confirm", "post"),
    "emailConfirm": ("/session/email/confirm", "post"),
    "emailRemove": ("/session/email/remove", "post"),
    "testBedPreview": ("/accounts/test-bed", "get"),
    "testBedReset": ("/accounts/test-bed", "post"),
    "accessRequest": ("/access-requests", "post"),
    "accessRequestList": ("/accounts/requests", "get"),
    "accessRequestApprove": ("/accounts/requests/approve", "post"),
    "accessRequestDecline": ("/accounts/requests/decline", "post"),
    "accountMail": ("/accounts/mail", "get"),
    "accountInvite": ("/accounts/invite", "post"),
    "accountResend": ("/accounts/resend", "post"),
    "invitationEmail": ("/invitations/email", "post"),
    "sessionLogout": ("/session/logout", "post"),
    "sessionChangePassword": ("/session/password", "post"),
    "accountsList": ("/accounts", "get"),
    "accountCreate": ("/accounts", "post"),
    "accountUpdate": ("/accounts/{principal_id}", "patch"),
    "invitationInbox": ("/invitations", "get"),
    "catalogGet": ("/catalog", "get"),
    "catalogSkillCreate": ("/catalog/skills", "post"),
    "catalogSkillUpdate": ("/catalog/skills/{id}", "patch"),
    "catalogSkillDelete": ("/catalog/skills/{id}", "delete"),
    "catalogPluginCreate": ("/catalog/plugins", "post"),
    "catalogPluginUpdate": ("/catalog/plugins/{id}", "patch"),
    "catalogPluginDelete": ("/catalog/plugins/{id}", "delete"),
    "catalogMcpCreate": ("/catalog/mcps", "post"),
    "catalogMcpUpdate": ("/catalog/mcps/{id}", "patch"),
    "catalogMcpDelete": ("/catalog/mcps/{id}", "delete"),
    "catalogMcpDiscover": ("/catalog/mcps/{id}/discover", "post"),
    "botLoadoutsList": ("/bot-loadouts", "get"),
    "botLoadoutGet": ("/bots/{bot_id}/loadout", "get"),
    "botLoadoutUpdate": ("/bots/{bot_id}/loadout", "put"),
    "botHeartbeatPulse": ("/bots/{bot_id}/heartbeat/pulse", "post"),
    "marketHistory": ("/market/history", "post"),
    "roomListEvents": ("/room-list/events", "get"),
    "roomsList": ("/rooms", "get"),
    "roomSnapshotGet": ("/rooms/{room_id}/snapshot", "get"),
    "roomSubmissionCreate": ("/rooms/{room_id}/submissions", "post"),
    "roomEventsStream": ("/rooms/{room_id}/events", "get"),
    "preferencesGet": ("/preferences", "get"),
    "preferencesUpdate": ("/preferences", "put"),
}


def api_prefix(major: str) -> str:
    return f"/api/v{major}/"


def expected_operation_path(major: str, suffix: str) -> str:
    return api_prefix(major) + suffix.lstrip("/")


def sse_interface(major: str) -> str:
    return f"terminalq-sse-v{major}"


def sse_path(major: str) -> str:
    return api_prefix(major) + "rooms/{room_id}/events"


def snapshot_path(major: str) -> str:
    return api_prefix(major) + "rooms/{room_id}/snapshot"
REQUIRED_SCHEMAS = [
    "Problem",
    "ProblemFieldError",
    "ValidationProblem",
    "UnauthorizedProblem",
    "BootstrapUnauthorizedProblem",
    "ForbiddenProblem",
    "NotFoundProblem",
    "SubmissionConflictProblem",
    "StaleRevisionConflictProblem",
    "InternalProblem",
    "UnavailableProblem",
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
# schema name -> (HTTP status, allowed machine codes, errors required?, min errors)
PROBLEM_SCHEMA_SPECS: dict[str, tuple[int, set[str], bool, int | None]] = {
    "ValidationProblem": (400, {"validation_error"}, True, 1),
    "UnauthorizedProblem": (401, {"unauthorized"}, False, None),
    "BootstrapUnauthorizedProblem": (401, {"unauthorized", "invalid_bootstrap_secret"}, False, None),
    "ForbiddenProblem": (403, {"forbidden_host", "forbidden_origin", "forbidden"}, False, None),
    "NotFoundProblem": (404, {"room_not_found", "not_found"}, False, None),
    "SubmissionConflictProblem": (409, {"conflicting_idempotency_key", "stale_revision"}, False, None),
    "StaleRevisionConflictProblem": (409, {"stale_revision"}, False, None),
    "MandateConflictProblem": (409, {"conflicting_idempotency_key", "stale_revision"}, False, None),
    "RoomConflictProblem": (
        409,
        {
            "conflicting_idempotency_key",
            "stale_revision",
            "stale_roster_revision",
            "stale_policy_revision",
            "invitation_unavailable",
            "cycle_rejected",
            "budget_exceeded",
            "room_read_only",
            "room_expired",
        },
        False,
        None,
    ),
    "RuntimeConflictProblem": (
        409,
        {
            "conflicting_idempotency_key",
            "stale_revision",
            "stale_policy_revision",
            "stale_execution_generation",
            "version_already_exists",
            "bot_disabled",
            "tool_disabled",
            "approval_not_pending",
            "approval_expired",
            "approval_cancelled",
            "approval_revoked",
            "allowance_exhausted",
            "binding_mismatch",
            "uncertain_external_effect",
            "budget_exceeded",
            "isolation_unavailable",
        },
        False,
        None,
    ),
    "PrivacyConflictProblem": (
        409,
        {
            "stale_revision",
            "approval_invalidated",
            "conflicting_idempotency_key",
            "policy_changed",
        },
        False,
        None,
    ),
    "PortfolioImportConflictProblem": (
        409,
        {
            "conflicting_idempotency_key",
            "stale_revision",
            "mode_conflict",
            "binding_revoked",
        },
        False,
        None,
    ),
    "PortfolioConflictProblem": (
        409,
        {
            "stale_revision",
            "conflicting_idempotency_key",
        },
        False,
        None,
    ),
    "InternalProblem": (500, {"internal_error"}, False, None),
    "UnavailableProblem": (503, {"store_unavailable"}, False, None),
}
PROBLEM_SAFE_DETAILS: dict[str, str] = {
    "ValidationProblem": "Request validation failed; field identifiers and safe messages are listed in errors.",
    "UnauthorizedProblem": "A valid application session is required.",
    "BootstrapUnauthorizedProblem": "Bootstrap exchange failed; no credential was issued.",
    "ForbiddenProblem": "Request host, origin or authorization is not permitted.",
    "NotFoundProblem": "The requested resource is not available.",
    "SubmissionConflictProblem": "The submission could not be accepted because of a conflict.",
    "StaleRevisionConflictProblem": "The preferences revision is stale.",
    "MandateConflictProblem": "The mandate update could not be accepted because of a conflict.",
    "RoomConflictProblem": "The room operation could not be completed because of a conflict.",
    "RuntimeConflictProblem": "The runtime operation could not be completed because of a conflict.",
    "PrivacyConflictProblem": "The privacy operation could not be completed because of a conflict.",
    "PortfolioImportConflictProblem": "The portfolio import could not be completed because of a conflict.",
    "PortfolioConflictProblem": "The portfolio update could not be completed because of a conflict.",
    "InternalProblem": "An internal error occurred.",
    "UnavailableProblem": "The store is temporarily unavailable.",
}
PROBLEM_SAFE_TYPE_URIS: dict[str, str] = {
    "ValidationProblem": "https://terminalq.local/problems/validation-error",
    "UnauthorizedProblem": "https://terminalq.local/problems/unauthorized",
    "BootstrapUnauthorizedProblem": "https://terminalq.local/problems/bootstrap-unauthorized",
    "ForbiddenProblem": "https://terminalq.local/problems/forbidden",
    "NotFoundProblem": "https://terminalq.local/problems/not-found",
    "SubmissionConflictProblem": "https://terminalq.local/problems/submission-conflict",
    "StaleRevisionConflictProblem": "https://terminalq.local/problems/stale-revision-conflict",
    "MandateConflictProblem": "https://terminalq.local/problems/mandate-conflict",
    "RoomConflictProblem": "https://terminalq.local/problems/room-conflict",
    "RuntimeConflictProblem": "https://terminalq.local/problems/runtime-conflict",
    "PrivacyConflictProblem": "https://terminalq.local/problems/privacy-conflict",
    "PortfolioImportConflictProblem": "https://terminalq.local/problems/portfolio-import-conflict",
    "PortfolioConflictProblem": "https://terminalq.local/problems/portfolio-conflict",
    "InternalProblem": "https://terminalq.local/problems/internal-error",
    "UnavailableProblem": "https://terminalq.local/problems/unavailable",
}
PROBLEM_SAFE_TITLES: dict[str, str] = {
    "ValidationProblem": "Validation failed",
    "UnauthorizedProblem": "Unauthorized",
    "BootstrapUnauthorizedProblem": "Unauthorized",
    "ForbiddenProblem": "Forbidden",
    "NotFoundProblem": "Not found",
    "SubmissionConflictProblem": "Conflict",
    "StaleRevisionConflictProblem": "Conflict",
    "MandateConflictProblem": "Conflict",
    "RoomConflictProblem": "Conflict",
    "RuntimeConflictProblem": "Conflict",
    "PrivacyConflictProblem": "Conflict",
    "PortfolioImportConflictProblem": "Conflict",
    "PortfolioConflictProblem": "Conflict",
    "InternalProblem": "Internal error",
    "UnavailableProblem": "Service unavailable",
}
PROBLEM_SCHEMA_BY_STATUS: dict[str, set[str]] = {}
OPERATION_CONFLICT_VARIANTS: dict[str, set[str]] = {
    "accountUpdate": {"StaleRevisionConflictProblem"},
    "testBedReset": {"StaleRevisionConflictProblem"},
    "roomSubmissionCreate": {"SubmissionConflictProblem"},
    "preferencesUpdate": {"StaleRevisionConflictProblem"},
    "roomMandateUpdate": {"MandateConflictProblem"},
    "roomsCreate": {"RoomConflictProblem"},
    "roomUpdate": {"RoomConflictProblem"},
    "roomArchive": {"RoomConflictProblem"},
    "roomRenew": {"RoomConflictProblem"},
    "roomPromote": {"RoomConflictProblem"},
    "roomMemberUpdate": {"RoomConflictProblem"},
    "roomMemberRemove": {"RoomConflictProblem"},
    "roomInvitationCreate": {"RoomConflictProblem"},
    "roomInvitationRevoke": {"RoomConflictProblem"},
    "invitationAccept": {"RoomConflictProblem"},
    "roomMessagePreview": {"RoomConflictProblem"},
    "roomMessageCreate": {"RoomConflictProblem"},
    "roomTurnCancel": {"RoomConflictProblem"},
    "roomRunCancel": {"RoomConflictProblem"},
    "roomHandoffCreate": {"RoomConflictProblem"},
    "roomBriefingRebrief": {"RoomConflictProblem"},
    "roomPinCreate": {"RoomConflictProblem"},
    "roomPinDelete": {"RoomConflictProblem"},
    "roomReadStateUpdate": {"RoomConflictProblem"},
    "roomDraftUpsert": {"RoomConflictProblem"},
    "roomDraftDelete": {"RoomConflictProblem"},
    "roomPresenceUpdate": {"RoomConflictProblem"},
    "botsCreate": {"RuntimeConflictProblem"},
    "botUpdate": {"RuntimeConflictProblem"},
    "toolsCreate": {"RuntimeConflictProblem"},
    "toolVersionUpdate": {"RuntimeConflictProblem"},
    "meApprovalDecide": {"RuntimeConflictProblem"},
    "serviceConnect": {"PrivacyConflictProblem"},
    "serviceUpdate": {"PrivacyConflictProblem"},
    "serviceRevoke": {"PrivacyConflictProblem"},
    "disclosureDecide": {"PrivacyConflictProblem"},
    "memoryCreate": {"PrivacyConflictProblem"},
    "memoryUpdate": {"PrivacyConflictProblem"},
    "memoryCorrect": {"PrivacyConflictProblem"},
    "memoryForget": {"PrivacyConflictProblem"},
    "memorySuggestionDecide": {"PrivacyConflictProblem"},
    "privacyExportCreate": {"PrivacyConflictProblem"},
    "roomPrivacyPolicyUpdate": {"PrivacyConflictProblem"},
    "portfolioImportCreate": {"PortfolioImportConflictProblem"},
    "portfolioPositionsUpdate": {"PortfolioConflictProblem"},
    "roomChartSnapshotCreate": {"RoomConflictProblem"},
    "roomDocumentUpload": {"RoomConflictProblem"},
    "roomWorkflowRun": {"RoomConflictProblem"},
    "roomBriefCompile": {"RoomConflictProblem"},
    "roomThesisCreate": {"RoomConflictProblem"},
    "roomThesisUpdate": {"RoomConflictProblem"},
    "roomThesisDelete": {"RoomConflictProblem"},
    "roomCatalystHeartbeatUpdate": {"RoomConflictProblem"},
}
for _problem_name, _problem_spec in PROBLEM_SCHEMA_SPECS.items():
    PROBLEM_SCHEMA_BY_STATUS.setdefault(str(_problem_spec[0]), set()).add(_problem_name)
REQUIRED_PROBLEM_RESPONSES: dict[str, tuple[int, str]] = {
    "ValidationProblem": (400, "ValidationProblem"),
    "Unauthorized": (401, "UnauthorizedProblem"),
    "Forbidden": (403, "ForbiddenProblem"),
    "NotFound": (404, "NotFoundProblem"),
    "InternalError": (500, "InternalProblem"),
    "Unavailable": (503, "UnavailableProblem"),
}
PUBLIC_OPERATIONS = {
    "healthGet", "sessionBootstrap", "sessionLogin", "accessRequest",
    "sessionOptions", "sessionPasskeyStart", "sessionPasskeyFinish", "sessionRecoveryRequest", "sessionRecoveryComplete",
}
# Only the named operation may consume these inputs. Response scans have no exceptions.
PASSWORD_INPUTS = {
    "sessionLogin": ("LoginRequest", {"password": 1, "new_password": 15}),
    "sessionRecoveryComplete": ("RecoveryComplete", {"new_password": 15}),
    "passkeyRegister": ("PasskeyRegister", {"password": 1}),
    "passkeyRemove": ("PasskeyRemove", {"password": 1}),
    "emailStart": ("EmailStart", {"password": 1}),
    "emailRemove": ("EmailRemove", {"password": 1}),
    "sessionChangePassword": ("ChangePasswordRequest", {"password": 1, "new_password": 15}),
    "accountCreate": ("AccountCreateRequest", {"password": 15}),
    "accountUpdate": ("AccountUpdateRequest", {"password": 15}),
    "testBedReset": ("TestBedReset", {"password": 1}),
}
# Verification codes and browser proofs may never appear in any response or example.
PROOF_INPUTS = {
    "sessionRecoveryComplete": ("RecoveryComplete", {"verification_code": 10}),
    "emailConfirm": ("EmailConfirm", {"verification_code": 10}),
    "elevationConfirm": ("EmailConfirm", {"verification_code": 10}),
    "sessionPasskeyFinish": ("PasskeyAssertion", {
        "id": 1400, "authenticator_data": 8192, "client_data": 8192, "signature": 2048, "user_handle": 86,
    }),
    "passkeyConfirm": ("PasskeyAttestation", {"id": 1400, "client_data": 8192, "attestation_object": 48000}),
}
PRIVATE_REQUESTS = {op: schema for op, (schema, _) in (PASSWORD_INPUTS | PROOF_INPUTS).items()}
FORBIDDEN_CREDENTIAL_NORMALIZED = {
    "verificationcode", "signature", "authenticatordata", "clientdata", "attestationobject",
    "accesstoken",
    "refreshtoken",
    "bearertoken",
    "token",
    "sessioncookie",
    "cookievalue",
    "password",
    "credential",
    "credentials",
    "secret",
    "apikey",
    "authorization",
    "authtoken",
    "cookie",
    "apitoken",
    "accesskey",
    "secretkey",
    "privatekey",
    "tqsession",
    "authorizationtoken",
    "idtoken",
    "jwt",
    "bearer",
    "authorizationheader",
}
EXEMPT_SECRET_REQUEST_SCHEMAS = {"BootstrapRequest"}
OPENAPI_HTTP_METHODS = {"get", "put", "post", "delete", "patch", "head", "options", "trace"}
LOOPBACK_SERVER_URL = re.compile(r"^http://(127\.0\.0\.1|localhost)(:[0-9]{1,5})?/?$")
KNOWN_SCHEMA_KEYWORDS = {
    "$ref",    "type",
    "format",
    "pattern",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "minLength",
    "maxLength",
    "minProperties",
    "maxProperties",
    "multipleOf",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "uniqueItems",
    "additionalProperties",
    "unevaluatedProperties",
    "unevaluatedItems",
    "readOnly",
    "writeOnly",
    "deprecated",
    "const",
    "enum",
    "required",
    "properties",
    "patternProperties",
    "dependentRequired",
    "dependentSchemas",
    "items",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "allOf",
    "oneOf",
    "anyOf",
    "prefixItems",
    "discriminator",
    "description",
    "title",
    "example",
    "examples",
    "default",
    "$comment",
}

EXAMPLE_SCHEMA_MAP = {
    "health": "Health",
    "session": "Session",
    "sign-in-options": "SignInOptions",
    "account-security": "AccountSecurity",
    "test-bed-preview": "TestBedPreview",
    "test-bed-reset": "TestBedReset",
    "access-request": "AccessRequest",
    "access-requests": "AccessRequestList",
    "account-mail": "AccountMail",
    "mail-delivery": "MailDelivery",
    "account-action": "AccountAction",
    "accounts": "AccountList",
    "bot-pause": "RoomMemberUpdateRequest",
    "invitation-inbox": "InvitationInbox",
    "change-required": "LoginResult",
    "signed-out": "SignedOut",
    "bot-catalog": "ExtensionsCatalogSnapshot",
    "bot-loadout": "BotLoadoutDetail",
    "bot-access-update": "PutBotLoadoutRequest",
    "catalog-deletion": "CatalogDeletion",
    "mcp-discovery": "McpDiscoveryResult",
    "heartbeat-pulse": "HeartbeatPulseResult",
    "market-history": "MarketHistory",
    "market-ticker": "MarketTickerResponse",
    "market-compare": "MarketCompareResponse",
    "yield-curve": "YieldCurveResponse",
    "portfolio-positions": "PortfolioPositionsResponse",
    "chart-snapshot": "ChartSnapshotCard",
    "document-attached": "DocumentRecord",
    "compiled-brief": "CompiledBrief",
    "thesis-entry": "ThesisEntry",
    "catalysts": "RoomCatalystsResponse",
    "room-list-invalidation": "RoomListInvalidation",
    "rooms": "RoomList",
    "room-snapshot": "RoomSnapshot",
    "submission": "SubmissionResult",
    "preferences": "Preferences",
    "problem": "ValidationProblem",
    "mandate-update": "MandateUpdateResult",
    "night-wire-snapshot": "RoomSnapshot",
    "room-detail": "RoomDetail",
    "room-turn": "RoomTurn",
    "runtime-bots": "BotList",
    "runtime-approvals": "ApprovalList",
    "services": "ServiceBindingList",
    "memories": "MemoryList",
    "portfolio-import": "PortfolioImportRecord",
    "provider-status": "LiveProvidersStatus",
    "message-preview": "RoomMessagePreviewResult",
    "message-create": "RoomMessageCreateResult",
    "approval-decision": "ApprovalDecisionResult",
    "mode-status": "ModeStatus",
}

REQUIRED_EVENT_TOP_LEVEL = [
    "version",
    "interface",
    "media_type",
    "endpoint",
    "auth",
    "cursor",
    "initial_handshake",
    "entity_bindings",
    "polling_fallback",
    "framing",
    "ordering",
    "heartbeat",
    "reset",
    "bounded_queues",
    "retention",
    "event_envelope_schema",
    "events",
]
CANONICAL_EVENT_PAYLOADS = {
    "submission.filing": {"submission_id", "step_id", "label", "status"},
    "contribution.created": {
        "contribution_id",
        "order",
        "author",
        "contribution_kind",
        "title",
        "summary",
        "status",
    },
    "artifact.published": {"artifact_id", "artifact_kind", "revision", "status"},
}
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
CAUSE_KINDS = {"submission", "mutation", "system"}


def _construct_unique_mapping(loader: Any, node: Any, deep: bool = False) -> dict[Any, Any]:
    mapping: dict[Any, Any] = {}
    for key_node, value_node in node.value:
        key = loader.construct_object(key_node, deep=deep)
        try:
            duplicate = key in mapping
        except TypeError as exc:
            raise yaml.YAMLError(f"YAML mapping key is not a scalar: {key!r}") from exc
        if duplicate:
            raise yaml.YAMLError(f"duplicate YAML mapping key {key!r}")
        mapping[key] = loader.construct_object(value_node, deep=deep)
    return mapping


class _UniqueKeySafeLoader(yaml.SafeLoader):
    pass


_UniqueKeySafeLoader.add_constructor(
    yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, _construct_unique_mapping
)


def _cookie_path_is_exact(description: str, major: str) -> bool:
    expected = f"/api/v{major}"
    if not re.search(
        r"(?i:Path)=" + re.escape(expected) + r"(?=[\s,;.)]|$)", description
    ):
        return False
    mention_paths = {
        value
        for value in re.findall(r"(?i:Path)\s*=\s*([^\s,;.)`]+)", description)
    }
    return mention_paths == {expected}


def _cookie_description_is_safe(description: str, major: str) -> bool:
    lowered = description.lower()
    rfc6265_forbidden_attribute = re.search(
        r"(?i)(?<![a-z0-9])(max-age|domain|expires)\s*=", description
    )
    rfc6265_secure_flag = re.search(r"(?i)(?<![a-z0-9])secure(?![a-z0-9])", description)
    forbidden_phrases = (
        "not httponly",
        "not samesite",
        "without httponly",
        "without samesite",
        "no httponly",
        "no samesite",
        "optional",
        "may be omitted",
        "not required",
        "permitted",
        "cross-site",
        "same-site=lax",
        "same-site=none",
        "samesite=lax",
        "samesite=none",
        "javascript",
        "may instead use",
        "may expose",
        "path=/api/v1/session",
        "path=/api/v1/rooms",
        "path=/api/v1/preferences",
        "path=/api/v1/events",
        "path=/;",
    )
    return (
        "HttpOnly, SameSite=Strict" in description
        and _cookie_path_is_exact(description, major)
        and rfc6265_forbidden_attribute is None
        and rfc6265_secure_flag is None
        and not any(phrase in lowered for phrase in forbidden_phrases)
    )


def strict_json_loads(text: str) -> Any:
    def pairs_hook(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
        result: dict[str, Any] = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(f"duplicate JSON object key {key!r}")
            result[key] = value
        return result

    def reject_constant(token: str) -> Any:
        raise ValueError(f"non-finite JSON number {token!r}")

    return json.loads(
        text,
        object_pairs_hook=pairs_hook,
        parse_constant=reject_constant,
    )


def _require_closed_objects(
    node: Any, label: str, errors: list[str], allow_open_allof: bool = False
) -> None:
    if isinstance(node, dict):
        is_object_schema = node.get("type") == "object" or isinstance(node.get("properties"), dict)
        if is_object_schema and node.get("additionalProperties") is not False:
            _error(errors, f"{label}: object schema must set additionalProperties: false")
        for key, child in node.items():
            if key == "allOf" and allow_open_allof:
                continue
            if key in {"if", "then", "else", "not"}:
                continue
            _require_closed_objects(child, label, errors, allow_open_allof)
    elif isinstance(node, list):
        for child in node:
            _require_closed_objects(child, label, errors, allow_open_allof)


def _error(errors: list[str], message: str) -> None:
    errors.append(message)


def is_integer(value: Any) -> bool:
    """YAML booleans are instances of int in Python; reject them as integers."""
    return isinstance(value, int) and not isinstance(value, bool)


def is_positive_integer(value: Any) -> bool:
    return is_integer(value) and value > 0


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


def _contained_artifact(
    root: Path,
    candidate: Path,
    label: str,
    errors: list[str],
    *,
    directory: bool = False,
    allow_missing: bool = False,
) -> Path | None:
    """Return a lexical in-repository artifact without following symlinks."""
    root_path = Path(os.path.abspath(root))
    candidate_path = Path(os.path.abspath(candidate))
    try:
        relative = candidate_path.relative_to(root_path)
    except ValueError:
        _error(errors, f"{label}: path escapes repository root")
        return None
    current = root_path
    if current.is_symlink():
        _error(errors, f"{label}: repository root must not be a symbolic link")
        return None
    for part in relative.parts:
        current /= part
        if current.is_symlink():
            _error(errors, f"{label}: symbolic link path components are forbidden")
            return None
    if not candidate_path.exists():
        if allow_missing:
            return candidate_path
        _error(errors, f"{label}: missing required contract artifact")
        return None
    if directory:
        if not candidate_path.is_dir():
            _error(errors, f"{label}: must be a directory")
            return None
    elif not candidate_path.is_file():
        _error(errors, f"{label}: must be a contained regular file")
        return None
    return candidate_path


def load_yaml_file(root: Path, path: Path, errors: list[str]) -> Any | None:
    source = _contained_artifact(root, path, f"contracts/{path.name}", errors)
    if source is None:
        return None
    try:
        document = yaml.load(source.read_text(encoding="utf-8"), Loader=_UniqueKeySafeLoader)
    except (OSError, UnicodeError) as exc:
        _error(errors, f"cannot read {path.name}: {exc.__class__.__name__}")
        return None
    except yaml.YAMLError as exc:
        _error(errors, f"invalid YAML in {path.name}: {safe_yaml_error(exc)}")
        return None
    if document is None:
        _error(errors, f"{path.name}: document is empty or null")
        return None
    return document


def safe_yaml_error(exc: Exception) -> str:
    # Keep diagnostics short and free of file contents.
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


def schema_ref_name(schema: Any) -> str | None:
    if isinstance(schema, dict):
        reference = schema.get("$ref")
        if isinstance(reference, str) and reference.startswith("#/components/schemas/"):
            return reference.rsplit("/", 1)[-1]
    return None


def _is_credential_name(name: Any) -> bool:
    if not isinstance(name, str):
        return False
    normalized = "".join(ch for ch in name.lower() if ch.isalnum())
    candidates = {normalized}
    if normalized.startswith("x") and len(normalized) > 1:
        candidates.add(normalized[1:])
    if candidates & FORBIDDEN_CREDENTIAL_NORMALIZED:
        return True
    markers = (
        "accesstoken",
        "refreshtoken",
        "bearertoken",
        "sessioncookie",
        "cookievalue",
        "password",
        "apikey",
        "apitoken",
        "accesskey",
        "privatekey",
        "secretkey",
        "clientsecret",
        "sessiontoken",
        "tqsession",
        "authorizationtoken",
        "idtoken",
        "jwt",
        "bearer",
        "authorizationheader",
        "authtoken",
        "credential",
        "secret",
    )
    return any(marker in normalized for marker in markers)


def _scan_credential_fields(
    value: Any,
    label: str,
    errors: list[str],
    schemas: dict[str, Any] | None = None,
    exempt_refs: set[str] | None = None,
) -> None:
    visited: set[int] = set()
    exempt = exempt_refs or set()

    def walk(node: Any, path: str) -> None:
        if isinstance(node, dict):
            if id(node) in visited:
                return
            visited.add(id(node))
            reference = node.get("$ref")
            if isinstance(reference, str) and schemas is not None:
                ref_name = reference.rsplit("/", 1)[-1]
                target = schemas.get(ref_name)
                if isinstance(target, dict) and ref_name not in exempt:
                    walk(target, f"{path}->{ref_name}")
            props = node.get("properties")
            if isinstance(props, dict):
                found = sorted(name for name in props if _is_credential_name(name))
                if found:
                    _error(
                        errors,
                        f"{path}: schema exposes credential-like fields {found}",
                    )
            headers = node.get("headers")
            if isinstance(headers, dict):
                for header_name in headers:
                    if (
                        isinstance(header_name, str)
                        and header_name.lower() != "set-cookie"
                        and _is_credential_name(header_name)
                    ):
                        _error(
                            errors,
                            f"{path}: headers expose credential-like header {header_name!r}",
                        )
            for key, child in node.items():
                walk(child, f"{path}.{key}")
        elif isinstance(node, list):
            for index, child in enumerate(node):
                walk(child, f"{path}[{index}]")

    walk(value, label)


def _required_fields(schema: dict[str, Any], label: str, errors: list[str]) -> list[str]:
    required = schema.get("required")
    if required is None:
        return []
    if not isinstance(required, list) or not all(isinstance(field, str) for field in required):
        _error(errors, f"{label}: required must be a list of field names")
        return []
    return list(required)


def _find_non_re2_feature(pattern: str) -> str | None:
    """Detect regex lookarounds or numeric backreferences unsupported by RE2/Rust regex."""
    in_char_class = False
    i = 0
    length = len(pattern)
    while i < length:
        ch = pattern[i]
        if ch == "\\":
            if i + 1 < length:
                nxt = pattern[i + 1]
                if not in_char_class and nxt in "123456789":
                    return f"backreference \\{nxt}"
                i += 2
                continue
            i += 1
            continue
        if in_char_class:
            if ch == "]":
                in_char_class = False
            i += 1
            continue
        if ch == "[":
            in_char_class = True
            if i + 1 < length and pattern[i + 1] == "^":
                i += 1
            if i + 1 < length and pattern[i + 1] == "]":
                i += 2
                continue
            i += 1
            continue
        if ch == "(" and i + 1 < length and pattern[i + 1] == "?":
            tail = pattern[i + 2 : i + 4]
            if tail.startswith(("=", "!")):
                return f"lookahead (?{tail[0]}"
            if tail in ("<=", "<!"):
                return f"lookbehind (?{tail}"
        i += 1
    return None


FROZEN_LOOKAROUND_PATTERN_PATHS = frozenset(
    {
        "openapi.yaml: schema Problem.properties.title",
        "openapi.yaml: schema Problem.properties.detail",
        "openapi.yaml: schema ProblemFieldError.properties.message",
    }
)


def _check_re2_patterns(
    node: Any,
    label: str,
    errors: list[str],
    exempt_paths: frozenset[str] = FROZEN_LOOKAROUND_PATTERN_PATHS,
) -> None:
    if isinstance(node, dict):
        pattern = node.get("pattern")
        if isinstance(pattern, str) and label not in exempt_paths:
            unsupported = _find_non_re2_feature(pattern)
            if unsupported is not None:
                _error(
                    errors,
                    f"{label}: regex pattern uses non-RE2 feature ({unsupported})",
                )
        for key, child in node.items():
            _check_re2_patterns(child, f"{label}.{key}", errors, exempt_paths)
    elif isinstance(node, list):
        for index, child in enumerate(node):
            _check_re2_patterns(child, f"{label}[{index}]", errors, exempt_paths)


def _check_json_schema(label: str, schema: dict[str, Any], errors: list[str]) -> None:
    try:
        Draft202012Validator.check_schema(schema)
    except jsonschema.SchemaError as exc:
        _error(errors, f"{label}: invalid JSON Schema: {' '.join(exc.message.split())[:300]}")
    _check_re2_patterns(schema, label, errors)


# ---------------------------------------------------------------------------
# OpenAPI structure validation
# ---------------------------------------------------------------------------


def _variant_summary(schema: dict[str, Any]) -> dict[str, Any]:
    branches = schema.get("allOf")
    if not isinstance(branches, list):
        branches = [schema]
    statuses: list[Any] = []
    codes: list[Any] = []
    details: list[Any] = []
    titles: list[Any] = []
    types: list[Any] = []
    forbids_errors = False
    errors_required = False
    errors_min: int | None = None
    has_problem_ref = False
    for branch in branches:
        if not isinstance(branch, dict):
            continue
        reference = branch.get("$ref")
        if isinstance(reference, str) and reference.rsplit("/", 1)[-1] == "Problem":
            has_problem_ref = True
        props = branch.get("properties") if isinstance(branch.get("properties"), dict) else {}
        status = props.get("status")
        if isinstance(status, dict):
            if "const" in status:
                statuses.append(status["const"])
            if isinstance(status.get("enum"), list):
                statuses.extend(status["enum"])
        code = props.get("code")
        if isinstance(code, dict):
            if "const" in code:
                codes.append(code["const"])
            if isinstance(code.get("enum"), list):
                codes.extend(code["enum"])
        detail_prop = props.get("detail")
        if isinstance(detail_prop, dict) and "const" in detail_prop:
            details.append(detail_prop["const"])
        title_prop = props.get("title")
        if isinstance(title_prop, dict) and "const" in title_prop:
            titles.append(title_prop["const"])
        type_prop = props.get("type")
        if isinstance(type_prop, dict) and "const" in type_prop:
            types.append(type_prop["const"])
        not_schema = branch.get("not")
        if isinstance(not_schema, dict) and not_schema.get("required") == ["errors"]:
            forbids_errors = True
        required = branch.get("required")
        if isinstance(required, list) and "errors" in required:
            errors_required = True
            errors_prop = props.get("errors")
            if isinstance(errors_prop, dict) and is_integer(errors_prop.get("minItems")):
                errors_min = errors_prop["minItems"]
    return {
        "statuses": statuses,
        "codes": codes,
        "details": details,
        "titles": titles,
        "types": types,
        "forbids_errors": forbids_errors,
        "errors_required": errors_required,
        "errors_min": errors_min,
        "has_problem_ref": has_problem_ref,
    }


def validate_problem_schemas(schemas: dict[str, Any], errors: list[str]) -> None:
    problem = schemas.get("Problem")
    if not isinstance(problem, dict):
        _error(errors, "openapi.yaml: Problem schema must be a mapping")
    else:
        required = set(_required_fields(problem, "openapi.yaml: Problem", errors))
        missing = sorted(REQUIRED_PROBLEM_FIELDS - required)
        if missing:
            _error(
                errors,
                f"openapi.yaml: Problem schema must require RFC 9457 fields (missing {', '.join(missing)})",
            )
        props = problem.get("properties") if isinstance(problem.get("properties"), dict) else {}
        allowed_problem_fields = set(REQUIRED_PROBLEM_FIELDS) | {"errors"}
        unexpected_problem_fields = sorted(set(props) - allowed_problem_fields)
        if unexpected_problem_fields:
            _error(
                errors,
                f"openapi.yaml: Problem schema allows unexpected field(s) {unexpected_problem_fields} "
                "(must not echo input or carry extra payload)",
            )

        def _expect_type(name: str, expected: str) -> dict[str, Any]:
            prop = props.get(name)
            if not isinstance(prop, dict):
                _error(errors, f"openapi.yaml: Problem.{name} must be a schema");
                return {}
            if prop.get("type") != expected:
                _error(errors, f"openapi.yaml: Problem.{name} must have type {expected}")
            return prop

        status_prop = _expect_type("status", "integer")
        if status_prop:
            if status_prop.get("minimum") != 400 or status_prop.get("maximum") != 599:
                _error(errors, "openapi.yaml: Problem.status must bound HTTP failures to 400..599")
        code_prop = _expect_type("code", "string")
        if code_prop and not isinstance(code_prop.get("pattern"), str):
            _error(errors, "openapi.yaml: Problem.code must declare a machine-code pattern")
        _expect_type("title", "string")
        _expect_type("detail", "string")
        _expect_type("instance", "string")
        type_prop = _expect_type("type", "string")
        if type_prop and type_prop.get("format") != "uri":
            _error(errors, "openapi.yaml: Problem.type must be a uri")
        errors_prop = props.get("errors")
        if errors_prop is not None:
            if not isinstance(errors_prop, dict) or errors_prop.get("type") != "array":
                _error(errors, "openapi.yaml: Problem.errors must be an array schema")
            elif schema_ref_name(errors_prop.get("items")) != "ProblemFieldError":
                _error(errors, "openapi.yaml: Problem.errors items must reference ProblemFieldError")
            elif not is_integer(errors_prop.get("minItems")) or errors_prop["minItems"] < 1:
                _error(errors, "openapi.yaml: Problem.errors must require at least one field error")
        detail_prop = props.get("detail")
        if isinstance(problem, dict):
            detail_description = (
                str(detail_prop.get("description", "")).lower()
                if isinstance(detail_prop, dict)
                else ""
            )
            if "never echo" not in detail_description or "sensitive" not in detail_description:
                _error(
                    errors,
                    "openapi.yaml: Problem.detail description must state it never echoes sensitive input",
                )
        title_prop = props.get("title") if isinstance(props.get("title"), dict) else {}
        if not isinstance(title_prop.get("pattern"), str) or not is_integer(title_prop.get("maxLength")):
            _error(
                errors,
                "openapi.yaml: Problem.title must carry a safe-text pattern and bounded maxLength",
            )
        instance_prop = props.get("instance") if isinstance(props.get("instance"), dict) else {}
        if not isinstance(instance_prop.get("pattern"), str):
            _error(errors, "openapi.yaml: Problem.instance must carry a path-only pattern (no query/credential)")
        if problem.get("additionalProperties") is not False:
            _error(errors, "openapi.yaml: Problem schema must set additionalProperties: false")

    field_error = schemas.get("ProblemFieldError")
    if not isinstance(field_error, dict):
        _error(errors, "openapi.yaml: ProblemFieldError schema must be a mapping")
    else:
        required = set(_required_fields(field_error, "openapi.yaml: ProblemFieldError", errors))
        for field in ("field", "code", "message"):
            if field not in required:
                _error(errors, f"openapi.yaml: ProblemFieldError must require {field}")
        props = field_error.get("properties")
        props = props if isinstance(props, dict) else {}
        unexpected_field_error_props = sorted(set(props) - {"field", "code", "message"})
        if unexpected_field_error_props:
            _error(
                errors,
                "openapi.yaml: ProblemFieldError must not declare field(s) "
                f"{unexpected_field_error_props} that could echo input values",
            )
        for field in ("field", "code", "message"):
            prop = props.get(field)
            if not isinstance(prop, dict) or prop.get("type") != "string":
                _error(errors, f"openapi.yaml: ProblemFieldError.{field} must be a string")
        message_props = props.get("message") if isinstance(props.get("message"), dict) else {}
        if not isinstance(message_props.get("pattern"), str):
            _error(
                errors,
                "openapi.yaml: ProblemFieldError.message must carry a safe-text pattern",
            )
        if not is_integer(message_props.get("maxLength")) or message_props["maxLength"] > 240:
            _error(
                errors,
                "openapi.yaml: ProblemFieldError.message must bound length (maxLength <= 240)",
            )
        field_prop = props.get("field")
        if not isinstance(field_prop, dict) or not is_integer(field_prop.get("minLength")) or field_prop["minLength"] < 1:
            _error(errors, "openapi.yaml: ProblemFieldError.field must be non-empty (minLength >= 1)")
        if not isinstance(field_prop.get("pattern"), str):
            _error(errors, "openapi.yaml: ProblemFieldError.field must carry a field-name pattern")
        field_desc = str(field_prop.get("description", "")).lower() if isinstance(field_prop, dict) else ""
        if "never" not in field_desc or "submitted value" not in field_desc:
            _error(
                errors,
                "openapi.yaml: ProblemFieldError.field description must state it is never the submitted value",
            )
        message_desc = str(message_props.get("description", "")).lower()
        if "never echo" not in message_desc or "sensitive" not in message_desc:
            _error(
                errors,
                "openapi.yaml: ProblemFieldError.message description must state it never echoes sensitive input",
            )
        if field_error.get("additionalProperties") is not False:
            _error(errors, "openapi.yaml: ProblemFieldError schema must set additionalProperties: false")

    for schema_name, (status, codes, errors_required, errors_min) in PROBLEM_SCHEMA_SPECS.items():
        schema = schemas.get(schema_name)
        if not isinstance(schema, dict):
            _error(errors, f"openapi.yaml: missing derived problem schema {schema_name}")
            continue
        summary = _variant_summary(schema)
        if not summary["has_problem_ref"]:
            _error(errors, f"openapi.yaml: {schema_name} must compose the base Problem schema")
        statuses = summary["statuses"]
        if not statuses or any(not is_integer(value) or value != status for value in statuses):
            _error(
                errors,
                f"openapi.yaml: {schema_name} must bind payload status to {status} "
                f"(found {statuses!r})",
            )
        observed_codes = {str(value) for value in summary["codes"]}
        if observed_codes != codes:
            _error(
                errors,
                f"openapi.yaml: {schema_name} must allow exactly codes {sorted(codes)} "
                f"(found {sorted(observed_codes)})",
            )
        safe_detail = PROBLEM_SAFE_DETAILS.get(schema_name)
        if safe_detail is not None and summary["details"] != [safe_detail]:
            _error(
                errors,
                f"openapi.yaml: {schema_name} must fix detail to the safe constant {safe_detail!r} "
                f"(found {summary['details']!r})",
            )
        safe_title = PROBLEM_SAFE_TITLES.get(schema_name)
        if safe_title is not None and summary["titles"] != [safe_title]:
            _error(
                errors,
                f"openapi.yaml: {schema_name} must fix title to the safe constant {safe_title!r} "
                f"(found {summary['titles']!r})",
            )
        safe_type = PROBLEM_SAFE_TYPE_URIS.get(schema_name)
        if safe_type is not None and summary["types"] != [safe_type]:
            _error(
                errors,
                f"openapi.yaml: {schema_name} must fix RFC 9457 type to {safe_type!r} "
                f"(found {summary['types']!r})",
            )
        if not errors_required and not summary["forbids_errors"]:
            _error(
                errors,
                f"openapi.yaml: {schema_name} must forbid errors on non-validation problems",
            )
        if summary["errors_required"] != errors_required:
            _error(
                errors,
                f"openapi.yaml: {schema_name} errors requirement must be {errors_required}",
            )
        if errors_required:
            if summary["errors_min"] is None or summary["errors_min"] < (errors_min or 1):
                _error(
                    errors,
                    f"openapi.yaml: {schema_name} must require at least {errors_min} field error(s)",
                )


def validate_openapi_structure(openapi_doc: dict[str, Any], errors: list[str]) -> None:
    openapi_version = str(openapi_doc.get("openapi", ""))
    if not openapi_version.startswith("3.1"):
        _error(
            errors,
            f"openapi.yaml: openapi version must be 3.1.x (found {openapi_version or '<missing>'})",
        )
    info = openapi_doc.get("info")
    path_prefix = "/api/v1/"
    major = "1"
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
    servers = openapi_doc.get("servers")
    if not isinstance(servers, list) or not servers:
        _error(errors, "openapi.yaml: servers must declare the local loopback endpoint")
    else:
        for server in servers:
            url = server.get("url") if isinstance(server, dict) else None
            if not isinstance(url, str) or not LOOPBACK_SERVER_URL.match(url):
                _error(
                    errors,
                    "openapi.yaml: every server URL must be a plaintext HTTP loopback endpoint "
                    f"(127.0.0.1 or localhost); found {url!r}",
                )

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
        if "$ref" in methods:
            _error(
                errors,
                f"openapi.yaml: path {path} uses a Path Item $ref; operations must be declared inline for validation",
            )
            continue
        if "servers" in methods:
            _error(
                errors,
                f"openapi.yaml: path {path} must not override servers; only the loopback root server is permitted",
            )
        path_params = methods.get("parameters")
        if isinstance(path_params, list):
            preview_schemas_path = (
                openapi_doc.get("components", {}).get("schemas", {})
                if isinstance(openapi_doc.get("components"), dict)
                else {}
            )
            for path_param in path_params:
                if isinstance(path_param, dict):
                    if isinstance(path_param.get("name"), str) and _is_credential_name(path_param.get("name")):
                        _error(
                            errors,
                            f"openapi.yaml: path {path} parameter {path_param.get('name')!r} looks like a credential parameter",
                        )
                    _scan_credential_fields(
                        path_param,
                        f"openapi.yaml: path {path} parameter {path_param.get('name')!r}",
                        errors,
                        preview_schemas_path,
                    )
        for method, operation in methods.items():
            if not isinstance(operation, dict):
                continue
            op_id = operation.get("operationId")
            if not op_id:
                _error(errors, f"openapi.yaml: {method.upper()} {path} lacks operationId")
                continue
            normalized_op_id = str(op_id)
            if normalized_op_id in operations:
                _error(
                    errors,
                    f"openapi.yaml: duplicate operationId {normalized_op_id} at {method.upper()} {path}",
                )
                continue
            if "servers" in operation:
                _error(
                    errors,
                    f"openapi.yaml: {method.upper()} {path} must not override servers; only the loopback root server is permitted",
                )
            operations[normalized_op_id] = (path, str(method), operation)

    for op_id, (expected_suffix, expected_method) in REQUIRED_OPERATIONS.items():
        found = operations.get(op_id)
        if found is None:
            _error(errors, f"openapi.yaml: required operation {op_id} is missing")
            continue
        path, method, _ = found
        expected_path = expected_operation_path(major, expected_suffix)
        if path != expected_path or method != expected_method:
            _error(
                errors,
                f"openapi.yaml: operation {op_id} must be {expected_method.upper()} {expected_path} "
                f"(found {method.upper()} {path})",
            )

    preview_components = openapi_doc.get("components") if isinstance(openapi_doc.get("components"), dict) else {}
    preview_schemas = preview_components.get("schemas") if isinstance(preview_components.get("schemas"), dict) else {}
    for op_id, (path, method, operation) in operations.items():
        # Scan inline and referenced request/response schemas for credential-like fields.
        request_body = operation.get("requestBody")
        exempt_inputs = EXEMPT_SECRET_REQUEST_SCHEMAS if op_id == "sessionBootstrap" else set()
        if op_id in PRIVATE_REQUESTS:
            schema_name = PRIVATE_REQUESTS[op_id]
            exempt_inputs = {schema_name}
            expected_body = {"required": True, "content": {"application/json": {
                "schema": {"$ref": f"#/components/schemas/{schema_name}"}
            }}}
            if request_body != expected_body:
                _error(errors, f"openapi.yaml: {op_id} requires only {schema_name} with no examples")
        if isinstance(request_body, dict):
            effective_request_body: Any = request_body
            if isinstance(request_body.get("$ref"), str):
                raw_request_bodies = (
                    preview_components.get("requestBodies")
                    if isinstance(preview_components.get("requestBodies"), dict)
                    else {}
                )
                effective_request_body = raw_request_bodies.get(
                    request_body["$ref"].rsplit("/", 1)[-1]
                )
            if isinstance(effective_request_body, dict):
                _scan_credential_fields(
                    effective_request_body,
                    f"openapi.yaml: {method.upper()} {path} request body",
                    errors,
                    preview_schemas,
                    exempt_inputs,
                )
        op_responses = operation.get("responses")
        if isinstance(op_responses, dict):
            for status, response in op_responses.items():
                if isinstance(response, dict) and "$ref" not in response:
                    _scan_credential_fields(
                        response,
                        f"openapi.yaml: {method.upper()} {path} inline response {status}",
                        errors,
                        preview_schemas,
                    )
            raw_params = operation.get("parameters")
            if isinstance(raw_params, list):
                for parameter in raw_params:
                    if isinstance(parameter, dict):
                        if isinstance(parameter.get("name"), str) and _is_credential_name(parameter.get("name")):
                            _error(
                                errors,
                                f"openapi.yaml: {method.upper()} {path} parameter "
                                f"{parameter.get('name')!r} looks like a credential parameter",
                            )
                        _scan_credential_fields(
                            parameter,
                            f"openapi.yaml: {method.upper()} {path} parameter",
                            errors,
                            preview_schemas,
                        )
        security = operation.get("security")
        if op_id in PUBLIC_OPERATIONS:
            if security != []:
                _error(errors, f"openapi.yaml: public operation {op_id} must declare security: []")
        else:
            if security != [{"cookieAuth": []}]:
                _error(
                    errors,
                    f"openapi.yaml: protected operation {op_id} ({method.upper()} {path}) "
                    "must require exactly [{cookieAuth: []}] with no anonymous or bearer alternatives",
                )

    _check_re2_patterns(paths, "openapi.yaml: paths", errors)
    components = optional_mapping(openapi_doc, "components", "openapi.yaml", errors)
    schemas = optional_mapping(components, "schemas", "openapi.yaml components", errors)
    for schema_name in REQUIRED_SCHEMAS:
        if schema_name not in schemas:
            _error(errors, f"openapi.yaml: missing component schema {schema_name}")
    validate_problem_schemas(schemas, errors)
    for section_name in ("responses", "headers", "parameters"):
        section = components.get(section_name) if isinstance(components.get(section_name), dict) else {}
        for entry_name, entry in section.items():
            if isinstance(entry, dict):
                _scan_credential_fields(
                    entry,
                    f"openapi.yaml: components.{section_name}.{entry_name}",
                    errors,
                    schemas,
                )
                _check_re2_patterns(
                    entry,
                    f"openapi.yaml: components.{section_name}.{entry_name}",
                    errors,
                )
                if section_name == "parameters" and _is_credential_name(entry.get("name")):
                    _error(
                        errors,
                        f"openapi.yaml: components.parameters.{entry_name} has credential-like name "
                        f"{entry.get('name')!r}",
                    )

    security_schemes = optional_mapping(
        components, "securitySchemes", "openapi.yaml components", errors
    )
    unexpected_schemes = sorted(set(security_schemes) - {"cookieAuth"})
    if unexpected_schemes:
        _error(
            errors,
            "openapi.yaml: only cookieAuth may be declared as a security scheme "
            f"(found unexpected {unexpected_schemes})",
        )
    cookie = security_schemes.get("cookieAuth")
    if not isinstance(cookie, dict):
        _error(errors, "openapi.yaml: missing cookieAuth security scheme")
    else:
        if cookie.get("type") != "apiKey" or cookie.get("in") != "cookie":
            _error(errors, "openapi.yaml: cookieAuth must be an apiKey cookie scheme")
        if cookie.get("name") != "tq_session":
            _error(errors, "openapi.yaml: cookieAuth cookie name must be tq_session")
        description = str(cookie.get("description", ""))
        if not _cookie_description_is_safe(description, major):
            _error(
                errors,
                "openapi.yaml: cookieAuth description must state HttpOnly, SameSite=Strict "
                "with exact Path=/api/v{major} scope and no contradiction",
            )

    # Output schemas must not carry credential-like fields anywhere in their
    # reachable graph. Passwords must be bounded, write-only inputs with no examples.
    password_schemas = dict(PASSWORD_INPUTS.values())
    proof_schemas = dict(PROOF_INPUTS.values())
    for schema_name, schema in schemas.items():
        if not isinstance(schema, dict):
            continue
        if schema_name in password_schemas or schema_name in proof_schemas:
            if schema.keys() & {"example", "examples", "default", "enum", "const"}:
                _error(errors, f"openapi.yaml: {schema_name} must not contain sample credentials")
            properties = optional_mapping(schema, "properties", f"schema {schema_name}", errors)
            inputs = {
                field: {"type": "string", "writeOnly": True, "minLength": minimum, "maxLength": 128}
                for field, minimum in password_schemas.get(schema_name, {}).items()
            }
            for field, maximum in proof_schemas.get(schema_name, {}).items():
                code = field == "verification_code"
                inputs[field] = {
                    "type": "string", "writeOnly": True, "minLength": 10 if code else 1, "maxLength": maximum,
                    "pattern": "^[a-fA-F0-9]{10}$" if code else "^[a-zA-Z0-9_-]+$",
                }
            for field, expected in inputs.items():
                actual = properties.get(field)
                if actual != expected or actual.get("writeOnly") is not True or not all(
                    is_integer(actual.get(bound)) for bound in ("minLength", "maxLength")
                ):
                    _error(errors, f"openapi.yaml: {schema_name}.{field} must be a bounded write-only input")
            schema = {**schema, "properties": {
                key: value for key, value in properties.items() if key not in inputs
            }}
        if schema_name in EXEMPT_SECRET_REQUEST_SCHEMAS:
            _require_closed_objects(schema, f"openapi.yaml: schema {schema_name}", errors)
            bootstrap_props = schema.get("properties") if isinstance(schema.get("properties"), dict) else {}
            if set(bootstrap_props) != {"secret"}:
                _error(
                    errors,
                    "openapi.yaml: BootstrapRequest may declare only its one-time secret input field",
                )
            if set(_required_fields(schema, f"openapi.yaml: schema {schema_name}", errors)) != {"secret"}:
                _error(errors, "openapi.yaml: BootstrapRequest must require only secret")
            secret_prop = bootstrap_props.get("secret")
            if (
                not isinstance(secret_prop, dict)
                or secret_prop.get("type") != "string"
                or not is_integer(secret_prop.get("maxLength"))
            ):
                _error(errors, "openapi.yaml: BootstrapRequest.secret must be a bounded string")
            continue
        _scan_credential_fields(
            schema, f"openapi.yaml: schema {schema_name}", errors, schemas
        )
        _require_closed_objects(
            schema,
            f"openapi.yaml: schema {schema_name}",
            errors,
            allow_open_allof=schema_name in PROBLEM_SCHEMA_SPECS,
        )
        _check_re2_patterns(schema, f"openapi.yaml: schema {schema_name}", errors)
    for request_body_name, request_body_component in (
        components.get("requestBodies")
        if isinstance(components.get("requestBodies"), dict)
        else {}
    ).items():
        if isinstance(request_body_component, dict):
            content_schemas = [
                media.get("schema")
                for media in (
                    request_body_component.get("content", {}).values()
                    if isinstance(request_body_component.get("content"), dict)
                    else []
                )
                if isinstance(media, dict)
            ]
            bootstrap_only = bool(content_schemas) and all(
                isinstance(schema, dict)
                and isinstance(schema.get("$ref"), str)
                and schema["$ref"].rsplit("/", 1)[-1] == "BootstrapRequest"
                for schema in content_schemas
            )
            _scan_credential_fields(
                request_body_component,
                f"openapi.yaml: requestBodies component {request_body_name!r}",
                errors,
                preview_schemas,
                EXEMPT_SECRET_REQUEST_SCHEMAS if bootstrap_only else set(),
            )
    for response_component_name, response_component in (
        components.get("responses") if isinstance(components.get("responses"), dict) else {}
    ).items():
        if isinstance(response_component, dict):
            _scan_credential_fields(
                response_component,
                f"openapi.yaml: responses component {response_component_name!r}",
                errors,
                preview_schemas,
            )
    for header_component_name, header_component in (
        components.get("headers") if isinstance(components.get("headers"), dict) else {}
    ).items():
        if (
            isinstance(header_component_name, str)
            and _is_credential_name(header_component_name)
        ):
            _error(
                errors,
                f"openapi.yaml: header component {header_component_name!r} looks like a credential header",
            )
    principal_schema = schemas.get("Principal")
    if isinstance(principal_schema, dict):
        if principal_schema.get("additionalProperties") is not False:
            _error(errors, "openapi.yaml: Principal schema must set additionalProperties: false")
        principal_props = principal_schema.get("properties")
        principal_props = principal_props if isinstance(principal_props, dict) else {}
        expected_principal_fields = {
            "principal_id",
            "kind",
            "display_name",
            "handle",
            "role",
            "owner_principal_id",
        }
        unexpected_principal_fields = sorted(set(principal_props) - expected_principal_fields)
        if unexpected_principal_fields:
            _error(
                errors,
                "openapi.yaml: Principal schema allows unexpected fields "
                f"{unexpected_principal_fields}",
            )
        for required_principal_field in (
            "principal_id",
            "kind",
            "display_name",
            "role",
            "owner_principal_id",
        ):
            if required_principal_field not in set(
                _required_fields(principal_schema, "openapi.yaml: Principal", errors)
            ):
                _error(
                    errors,
                    f"openapi.yaml: Principal must require {required_principal_field}",
                )
    session_schema = schemas.get("Session")
    if isinstance(session_schema, dict):
        if session_schema.get("additionalProperties") is not False:
            _error(errors, "openapi.yaml: Session schema must set additionalProperties: false")
        session_props = session_schema.get("properties")
        session_props = session_props if isinstance(session_props, dict) else {}
        unexpected_session_fields = sorted(
            set(session_props)
            - {"session_id", "principal", "mode", "issued_at", "expires_at"}
        )
        if unexpected_session_fields:
            _error(
                errors,
                "openapi.yaml: Session schema must not expose fields "
                f"{unexpected_session_fields} beyond its non-secret identity payload",
            )

    responses = optional_mapping(components, "responses", "openapi.yaml components", errors)
    for response_name, (status, expected_schema) in REQUIRED_PROBLEM_RESPONSES.items():
        response = responses.get(response_name)
        if not isinstance(response, dict):
            _error(errors, f"openapi.yaml: missing components.responses.{response_name}")
            continue
        content = response.get("content")
        media = content.get("application/problem+json") if isinstance(content, dict) else None
        schema = media.get("schema") if isinstance(media, dict) else None
        expected_variants = PROBLEM_SCHEMA_BY_STATUS.get(str(status), set())
        ref_name = schema_ref_name(schema)
        if expected_schema not in expected_variants or ref_name != expected_schema:
            _error(
                errors,
                f"openapi.yaml: response {response_name} (HTTP {status}) must use schema {expected_schema} "
                f"(found {ref_name if ref_name is not None else 'inline/unknown schema'})",
            )

    def _check_cache_control(headers: Any, location: str) -> None:
        if not isinstance(headers, dict):
            _error(errors, f"openapi.yaml: {location} must declare response headers")
            return
        cache_headers = [
            (name, value)
            for name, value in headers.items()
            if isinstance(name, str) and name.lower() == "cache-control"
        ]
        if len(cache_headers) != 1:
            _error(
                errors,
                f"openapi.yaml: {location} must declare exactly one Cache-Control header "
                f"(found {len(cache_headers)})",
            )
            return
        header = cache_headers[0][1]
        reference = header.get("$ref") if isinstance(header, dict) else None
        ok = isinstance(reference, str) and reference.rsplit("/", 1)[-1] == "CacheControlNoStore"
        if not ok:
            _error(
                errors,
                f"openapi.yaml: {location} must declare Cache-Control referencing CacheControlNoStore",
            )
            return
        header_components = components.get("headers") if isinstance(components.get("headers"), dict) else {}
        component = header_components.get("CacheControlNoStore")
        if not isinstance(component, dict):
            _error(errors, "openapi.yaml: CacheControlNoStore header component is missing")
            return
        schema = component.get("schema") if isinstance(component.get("schema"), dict) else {}
        description = str(component.get("description", "")).lower()
        forbidden_cache_terms = (
            "public",
            "max-age",
            "cacheable",
            "may be cached",
            "allow caching",
            "permit caching",
            "can be cached",
        )
        if schema.get("const") != "no-store" or "no-store" not in description or any(
            term in description for term in forbidden_cache_terms
        ):
            _error(
                errors,
                "openapi.yaml: CacheControlNoStore must fix schema const to 'no-store' and forbid caching",
            )

    def _check_failure_response(
        op_id: str, location: str, status: str, response: Any
    ) -> None:
        if not isinstance(status, str) or not status.startswith(("4", "5")):
            return
        if not isinstance(response, dict):
            _error(errors, f"openapi.yaml: {location} failure status {status} has no response object")
            return
        ref = response.get("$ref")
        effective: Any = response
        label = f"{location} failure status {status}"
        if ref is not None:
            if not isinstance(ref, str) or not ref.startswith("#/components/responses/"):
                _error(
                    errors,
                    f"openapi.yaml: {label} references unsupported response {ref!r}",
                )
                return
            component_name = ref.rsplit("/", 1)[-1]
            effective = responses.get(component_name)
            if not isinstance(effective, dict):
                _error(
                    errors,
                    f"openapi.yaml: {label} references missing response {ref}",
                )
                return
            label = f"{label} via {ref}"
        content = effective.get("content")
        _check_cache_control(effective.get("headers"), label)
        media = content.get("application/problem+json") if isinstance(content, dict) else None
        schema = media.get("schema") if isinstance(media, dict) else None
        expected_schemas = PROBLEM_SCHEMA_BY_STATUS.get(status, set())
        if not expected_schemas:
            _error(
                errors,
                f"openapi.yaml: {label} has no declared RFC 9457 problem variant for HTTP {status}",
            )
            return
        ref_name = schema_ref_name(schema)
        if ref_name not in expected_schemas:
            _error(
                errors,
                f"openapi.yaml: {label} must use one of {sorted(expected_schemas)} for HTTP {status} "
                f"(found {ref_name if ref_name is not None else 'inline/unknown schema'})",
            )
        if status == "401":
            allowed_for_operation = (
                {"BootstrapUnauthorizedProblem"}
                if op_id == "sessionBootstrap"
                else {"UnauthorizedProblem"}
            )
            if ref_name not in allowed_for_operation:
                _error(
                    errors,
                    f"openapi.yaml: {label} must use operation-specific 401 variant "
                    f"{sorted(allowed_for_operation)} (found {ref_name!r})",
                )
        if status == "409":
            allowed_for_operation = OPERATION_CONFLICT_VARIANTS.get(op_id)
            if allowed_for_operation is None:
                _error(
                    errors,
                    f"openapi.yaml: {label} declares HTTP 409 on {op_id}, which has no conflict semantics",
                )
            elif ref_name not in allowed_for_operation:
                _error(
                    errors,
                    f"openapi.yaml: {label} must use {sorted(allowed_for_operation)} for HTTP 409 "
                    f"(found {ref_name!r})",
                )

    for op_id, (path, method, operation) in operations.items():
        op_responses = optional_mapping(
            operation, "responses", f"openapi.yaml {op_id}", errors
        )
        if "default" in op_responses:
            _error(
                errors,
                f"openapi.yaml: {method.upper()} {path} must not use an unbounded 'default' response",
            )
        for required_status in ("500", "503"):
            if required_status not in op_responses:
                _error(
                    errors,
                    f"openapi.yaml: {method.upper()} {path} must declare failure response {required_status}",
                )
        if op_id not in PUBLIC_OPERATIONS:
            for required_status in ("401", "403"):
                if required_status not in op_responses:
                    _error(
                        errors,
                        f"openapi.yaml: protected operation {method.upper()} {path} must declare failure response {required_status}",
                    )
        for status, response in op_responses.items():
            if str(status).startswith("3"):
                _error(
                    errors,
                    f"openapi.yaml: {method.upper()} {path} must not declare redirect status {status}; redirects are incompatible with no-store-only private responses",
                )
            _check_failure_response(op_id, f"{method.upper()} {path}", str(status), response)
        for status, success in op_responses.items():
            if str(status).startswith("2"):
                if isinstance(success, dict) and "$ref" not in success:
                    _check_cache_control(
                        success.get("headers"), f"{method.upper()} {path} {status} response"
                    )
                else:
                    _error(
                        errors,
                        f"openapi.yaml: {method.upper()} {path} success status {status} must be an inline cache-controlled response",
                    )
        component_responses = (
            components.get("responses") if isinstance(components.get("responses"), dict) else {}
        )
        for status, response in op_responses.items():
            effective_response: Any = response
            if isinstance(response, dict) and isinstance(response.get("$ref"), str):
                effective_response = component_responses.get(response["$ref"].rsplit("/", 1)[-1])
            headers = (
                effective_response.get("headers")
                if isinstance(effective_response, dict) and isinstance(effective_response.get("headers"), dict)
                else {}
            )
            set_cookie_headers = [
                name for name in headers if isinstance(name, str) and name.lower() == "set-cookie"
            ]
            if op_id in {"sessionBootstrap", "sessionLogin", "sessionPasskeyFinish", "sessionChangePassword", "sessionLogout"} and str(status) == "200":
                if len(set_cookie_headers) != 1 or set_cookie_headers != ["Set-Cookie"]:
                    _error(
                        errors,
                        f"openapi.yaml: {op_id} 200 must declare exactly one canonical Set-Cookie header",
                    )
                header_schema = (
                    headers.get("Set-Cookie", {}).get("schema")
                    if isinstance(headers.get("Set-Cookie"), dict)
                    else None
                )
                if not isinstance(header_schema, dict) or header_schema.get("type") != "string":
                    _error(
                        errors,
                        f"openapi.yaml: {op_id} Set-Cookie header schema must be a string",
                    )
            elif set_cookie_headers:
                _error(
                    errors,
                    f"openapi.yaml: {method.upper()} {path} {status} must not declare Set-Cookie "
                    "(only session sign-in and sign-out responses may set cookies)",
                )

    header_components_check = components.get("headers") if isinstance(components.get("headers"), dict) else {}
    for header_name in header_components_check:
        if isinstance(header_name, str) and header_name.lower() == "set-cookie":
            _error(
                errors,
                "openapi.yaml: shared header components must not declare Set-Cookie",
            )
    response_components_check = (
        components.get("responses") if isinstance(components.get("responses"), dict) else {}
    )
    for response_name, response_component in response_components_check.items():
        response_headers = (
            response_component.get("headers")
            if isinstance(response_component, dict) and isinstance(response_component.get("headers"), dict)
            else {}
        )
        for header_name in response_headers:
            if isinstance(header_name, str) and header_name.lower() == "set-cookie":
                _error(
                    errors,
                    f"openapi.yaml: component response {response_name!r} must not declare Set-Cookie",
                )

    for op_id in ("sessionBootstrap", "sessionLogin", "sessionPasskeyFinish", "sessionLogout", "sessionChangePassword"):
        if op_id not in operations:
            continue
        _, _, operation = operations[op_id]
        op_responses = optional_mapping(
            operation, "responses", "openapi.yaml sessionBootstrap", errors
        )
        success = op_responses.get("200")
        headers = success.get("headers") if isinstance(success, dict) else None
        cookie_header = headers.get("Set-Cookie") if isinstance(headers, dict) else None
        description = str(cookie_header.get("description", "")) if isinstance(cookie_header, dict) else ""
        if not _cookie_description_is_safe(description, major):
            _error(
                errors,
                f"openapi.yaml: {op_id} 200 Set-Cookie header must describe "
                "HttpOnly, SameSite=Strict with exact Path=/api/v{major} scope and no contradiction",
            )

    sse_operation = operations.get("roomEventsStream")
    if sse_operation is not None:
        _, _, operation = sse_operation
        if sse_interface(major) not in str(operation.get("description", "")):
            _error(
                errors,
                f"openapi.yaml: roomEventsStream description must name interface {sse_interface(major)}",
            )
        op_responses = optional_mapping(
            operation, "responses", "openapi.yaml roomEventsStream", errors
        )
        success = op_responses.get("200")
        content = success.get("content") if isinstance(success, dict) else None
        if not isinstance(content, dict) or "text/event-stream" not in content:
            _error(
                errors,
                "openapi.yaml: roomEventsStream 200 response must declare text/event-stream content",
            )
        headers = success.get("headers") if isinstance(success, dict) else None
        content_type = headers.get("Content-Type") if isinstance(headers, dict) else None
        ct_schema = content_type.get("schema") if isinstance(content_type, dict) else None
        if not isinstance(ct_schema, dict) or ct_schema.get("const") != "text/event-stream":
            _error(
                errors,
                "openapi.yaml: roomEventsStream 200 Content-Type header must be const text/event-stream",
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


# ---------------------------------------------------------------------------
# SSE event definitions validation
# ---------------------------------------------------------------------------


def validate_events_structure(
    events_doc: dict[str, Any], errors: list[str], major: str = "1"
) -> None:
    for key in REQUIRED_EVENT_TOP_LEVEL:
        if key not in events_doc:
            _error(errors, f"events.yaml: missing required key {key}")

    expected_version = int(major) if major.isdigit() else 1
    expected_interface = sse_interface(major)
    expected_endpoint = sse_path(major)
    expected_snapshot = snapshot_path(major)
    if not is_integer(events_doc.get("version")) or events_doc.get("version") != expected_version:
        _error(
            errors,
            f"events.yaml: version must be {expected_version} (found {events_doc.get('version')!r})",
        )
    if events_doc.get("interface") != expected_interface:
        _error(
            errors,
            f"events.yaml: interface must be {expected_interface} "
            f"(found {events_doc.get('interface')!r})",
        )
    if events_doc.get("media_type") != "text/event-stream":
        _error(errors, "events.yaml: media_type must be text/event-stream")
    if events_doc.get("endpoint") != expected_endpoint:
        _error(errors, f"events.yaml: endpoint must be {expected_endpoint}")
    if events_doc.get("identifier_pattern") != "^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$":
        _error(
            errors,
            "events.yaml: identifier_pattern must be ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
        )

    auth = optional_mapping(events_doc, "auth", "events.yaml", errors)
    if auth.get("scheme") != "cookieAuth":
        _error(errors, "events.yaml: auth.scheme must be cookieAuth")
    if auth.get("cookie") != "tq_session":
        _error(errors, "events.yaml: auth.cookie must be tq_session")
    if auth.get("scope") != "room":
        _error(errors, "events.yaml: auth.scope must be room")
    if auth.get("authorized_only") is not True:
        _error(errors, "events.yaml: auth.authorized_only must be true")

    cursor = optional_mapping(events_doc, "cursor", "events.yaml", errors)
    if cursor.get("header") != "Last-Event-ID":
        _error(errors, "events.yaml: cursor.header must be Last-Event-ID")
    if cursor.get("frame_field") != "id":
        _error(errors, "events.yaml: cursor.frame_field must be id")
    if cursor.get("pattern") != "^[0-9]+$":
        _error(errors, "events.yaml: cursor.pattern must be ^[0-9]+$")
    if not isinstance(cursor.get("value"), str) or not cursor.get("value"):
        _error(errors, "events.yaml: cursor.value must describe the decimal room sequence")
    resume_rule = str(cursor.get("resume_rule", "")).lower()
    if "greater than" not in resume_rule or "ascending" not in resume_rule:
        _error(errors, "events.yaml: cursor.resume_rule must replay room_seq greater than cursor, ascending")
    missing_rule = str(cursor.get("missing_cursor_rule", "")).lower()
    for token in ("reset", "snapshot", "replay_expired"):
        if token not in missing_rule:
            _error(errors, f"events.yaml: cursor.missing_cursor_rule must define {token} behavior")
    watermark_rule = str(cursor.get("snapshot_watermark_rule", ""))
    if "watermark.event_seq" not in watermark_rule:
        _error(errors, "events.yaml: cursor.snapshot_watermark_rule must reference watermark.event_seq")
    ahead_rule = str(cursor.get("cursor_ahead_rule", "")).lower()
    for token in ("reset", "sequence_gap", "snapshot"):
        if token not in ahead_rule:
            _error(errors, f"events.yaml: cursor.cursor_ahead_rule must define {token} behavior")
    gap_rule = str(cursor.get("sequence_gap_rule", "")).lower()
    for token in ("contiguous", "reset", "sequence_gap"):
        if token not in gap_rule:
            _error(errors, f"events.yaml: cursor.sequence_gap_rule must define {token} behavior")

    handshake = optional_mapping(events_doc, "initial_handshake", "events.yaml", errors)
    if handshake.get("order") != ["authenticate", "fetch_snapshot", "subscribe"]:
        _error(
            errors,
            "events.yaml: initial_handshake.order must be [authenticate, fetch_snapshot, subscribe]",
        )
    if handshake.get("snapshot_operation") != "roomSnapshotGet":
        _error(errors, "events.yaml: initial_handshake.snapshot_operation must be roomSnapshotGet")
    if "watermark.event_seq" not in str(handshake.get("subscription_cursor", "")):
        _error(errors, "events.yaml: initial_handshake.subscription_cursor must be snapshot watermark.event_seq")
    if "at or below" not in str(handshake.get("stale_event_rule", "")).lower():
        _error(errors, "events.yaml: initial_handshake.stale_event_rule must ignore events at or below watermark")
    application_rule = str(handshake.get("application_rule", ""))
    application_lower = " ".join(application_rule.lower().split())
    if (
        "roomSnapshotGet" not in application_rule
        or "snapshot" not in application_lower
        or "watermark" not in application_lower
        or "not reconstruct" not in application_lower
    ):
        _error(
            errors,
            "events.yaml: initial_handshake.application_rule must require snapshot refresh via "
            "roomSnapshotGet with watermark and forbid reconstructing resources from events",
        )
    if (
        "monotonic" not in application_lower
        or "below the already-applied watermark" not in application_lower
        or "never regress" not in application_lower
        or "serialized" not in application_lower
    ):
        _error(
            errors,
            "events.yaml: initial_handshake.application_rule must require monotonic snapshot "
            "application (ignore older watermarks, serialize concurrent fetches)",
        )
    duplicate_keys = handshake.get("duplicate_suppression_keys")
    if not isinstance(duplicate_keys, list) or not {"contribution_id", "artifact_id", "evidence_id"}.issubset(
        {str(key) for key in duplicate_keys}
    ):
        _error(
            errors,
            "events.yaml: initial_handshake.duplicate_suppression_keys must include "
            "contribution_id, artifact_id and evidence_id",
        )

    polling = optional_mapping(events_doc, "polling_fallback", "events.yaml", errors)
    triggers = polling.get("trigger")
    if not isinstance(triggers, list) or not {"stream_unavailable", "reconnect_budget_exhausted"}.issubset(
        {str(trigger) for trigger in triggers}
    ):
        _error(
            errors,
            "events.yaml: polling_fallback.trigger must include stream_unavailable and "
            "reconnect_budget_exhausted",
        )
    if polling.get("endpoint") != expected_snapshot:
        _error(errors, f"events.yaml: polling_fallback.endpoint must be {expected_snapshot}")
    if not is_positive_integer(polling.get("interval_seconds")):
        _error(errors, "events.yaml: polling_fallback.interval_seconds must be a positive integer")
    convergence = str(polling.get("convergence_rule", "")).lower()
    if "deduplicate" not in convergence or "never append duplicate" not in convergence:
        _error(
            errors,
            "events.yaml: polling_fallback.convergence_rule must deduplicate and forbid duplicate append",
        )
    resume = str(polling.get("resume_rule", ""))
    if "Last-Event-ID" not in resume or "watermark.event_seq" not in resume:
        _error(
            errors,
            "events.yaml: polling_fallback.resume_rule must reconnect with Last-Event-ID = watermark.event_seq",
        )

    framing = optional_mapping(events_doc, "framing", "events.yaml", errors)
    durable_frame = str(framing.get("durable_frame", ""))
    for token in ("id:", "event:", "data:"):
        if token not in durable_frame:
            _error(errors, f"events.yaml: framing.durable_frame must define {token}")
    control_frame = str(framing.get("control_frame", ""))
    for token in ("heartbeat", "reset"):
        if token not in control_frame:
            _error(errors, f"events.yaml: framing.control_frame must define {token}")
    if framing.get("comment_prefix") != ":":
        _error(errors, "events.yaml: framing.comment_prefix must be ':'")
    if framing.get("blank_line_terminated") is not True:
        _error(errors, "events.yaml: framing.blank_line_terminated must be true")
    if framing.get("field_order") != ["id", "event", "data"]:
        _error(errors, "events.yaml: framing.field_order must be [id, event, data]")
    if "JSON" not in str(framing.get("data_encoding", "")):
        _error(errors, "events.yaml: framing.data_encoding must describe single-line JSON objects")

    ordering = optional_mapping(events_doc, "ordering", "events.yaml", errors)
    if ordering.get("scope") != "room":
        _error(errors, "events.yaml: ordering.scope must be room")
    if ordering.get("strict_increase") is not True:
        _error(errors, "events.yaml: ordering.strict_increase must be true")
    if ordering.get("replay_preserves_order") is not True:
        _error(errors, "events.yaml: ordering.replay_preserves_order must be true")
    if ordering.get("frame_id_matches_envelope") is not True:
        _error(errors, "events.yaml: ordering.frame_id_matches_envelope must be true")
    timestamp_format = str(ordering.get("timestamp_format", ""))
    if "RFC 3339" not in timestamp_format or "Z" not in timestamp_format:
        _error(errors, "events.yaml: ordering.timestamp_format must be RFC 3339 UTC ending with Z")

    heartbeat = optional_mapping(events_doc, "heartbeat", "events.yaml", errors)
    if heartbeat.get("event") != "heartbeat":
        _error(errors, "events.yaml: heartbeat.event must be heartbeat")
    if heartbeat.get("durable") is not False:
        _error(errors, "events.yaml: heartbeat must be non-durable")
    if heartbeat.get("advances_cursor") is not False:
        _error(errors, "events.yaml: heartbeat.advances_cursor must be false")
    if heartbeat.get("id_field") != "absent":
        _error(errors, "events.yaml: heartbeat.id_field must be absent")
    if not is_positive_integer(heartbeat.get("interval_seconds")):
        _error(errors, "events.yaml: heartbeat.interval_seconds must be a positive integer")
    heartbeat_schema = heartbeat.get("data_schema")
    if not isinstance(heartbeat_schema, dict):
        _error(errors, "events.yaml: heartbeat.data_schema is required")
    else:
        _check_json_schema("events.yaml: heartbeat.data_schema", heartbeat_schema, errors)
        _require_closed_objects(
            heartbeat_schema, "events.yaml: heartbeat.data_schema", errors
        )
        data_required = set(
            _required_fields(heartbeat_schema, "events.yaml: heartbeat.data_schema", errors)
        )
        for field in ("at", "room_id"):
            if field not in data_required:
                _error(errors, f"events.yaml: heartbeat.data_schema must require {field}")
        at_prop = heartbeat_schema.get("properties")
        at_prop = at_prop.get("at") if isinstance(at_prop, dict) else None
        if not isinstance(at_prop, dict) or at_prop.get("format") != "date-time":
            _error(errors, "events.yaml: heartbeat.data_schema.at must be format date-time")

    reset = optional_mapping(events_doc, "reset", "events.yaml", errors)
    if reset.get("event") != "reset":
        _error(errors, "events.yaml: reset.event must be reset")
    if reset.get("durable") is not False:
        _error(errors, "events.yaml: reset must be non-durable")
    if reset.get("advances_cursor") is not False:
        _error(errors, "events.yaml: reset.advances_cursor must be false")
    if reset.get("id_field") != "absent":
        _error(errors, "events.yaml: reset.id_field must be absent")
    if reset.get("requires_snapshot_before_resume") is not True:
        _error(errors, "events.yaml: reset must require a fresh snapshot before resuming")
    authorization_lower = " ".join(str(reset.get("authorization_change_rule", "")).lower().split())
    if (
        "authorization_changed" not in authorization_lower
        or not all(code in authorization_lower for code in ("401", "403", "404"))
        or "discard" not in authorization_lower
        or ("room discovery" not in authorization_lower and "roomslist" not in authorization_lower)
        or "stop reconnecting" not in authorization_lower
        or "must not retry" not in authorization_lower
    ):
        _error(
            errors,
            "events.yaml: reset.authorization_change_rule must define discard, 401/403/404 snapshot refusal, "
            "room discovery refresh and stop-reconnecting behavior",
        )
    if reset.get("snapshot_url_template") != expected_snapshot:
        _error(
            errors,
            f"events.yaml: reset.snapshot_url_template must be {expected_snapshot}",
        )
    if not isinstance(reset.get("delivery"), str) or "closes" not in reset["delivery"].lower():
        _error(errors, "events.yaml: reset.delivery must explain stream close/reset delivery")
    behavior = str(reset.get("behavior", "")).lower()
    if "discard" not in behavior or "watermark.event_seq" not in behavior:
        _error(errors, "events.yaml: reset.behavior must discard state and resume after watermark.event_seq")
    raw_reasons = reset.get("reasons")
    if not isinstance(raw_reasons, list):
        _error(errors, "events.yaml: reset.reasons must be a list")
        reasons: set[str] = set()
    else:
        reasons = {str(reason) for reason in raw_reasons}
    unknown_reasons = sorted(reasons - SSE_RESET_REASONS)
    if unknown_reasons:
        _error(errors, f"events.yaml: reset.reasons contains unknown reasons {unknown_reasons}")
    missing_reasons = sorted(SSE_RESET_REASONS - reasons)
    if missing_reasons:
        _error(errors, f"events.yaml: reset.reasons must include {missing_reasons}")
    reset_schema = reset.get("data_schema")
    if not isinstance(reset_schema, dict):
        _error(errors, "events.yaml: reset.data_schema is required")
    else:
        _check_json_schema("events.yaml: reset.data_schema", reset_schema, errors)
        _require_closed_objects(reset_schema, "events.yaml: reset.data_schema", errors)
        required = set(_required_fields(reset_schema, "events.yaml: reset.data_schema", errors))
        for field in ("required", "reason", "snapshot_url"):
            if field not in required:
                _error(errors, f"events.yaml: reset.data_schema must require {field}")
        props = reset_schema.get("properties") if isinstance(reset_schema.get("properties"), dict) else {}
        req_prop = props.get("required")
        if not isinstance(req_prop, dict) or req_prop.get("const") is not True:
            _error(errors, "events.yaml: reset.data_schema.required must be const true")
        reason_prop = props.get("reason")
        reason_enum = reason_prop.get("enum") if isinstance(reason_prop, dict) else None
        if not isinstance(reason_enum, list) or {str(r) for r in reason_enum} != SSE_RESET_REASONS:
            _error(errors, "events.yaml: reset.data_schema.reason enum must match reset reasons exactly")
        snapshot_prop = props.get("snapshot_url")
        expected_snapshot_pattern = (
            f"^/api/v{major}/rooms/[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*/snapshot$"
        )
        if (
            not isinstance(snapshot_prop, dict)
            or snapshot_prop.get("type") != "string"
            or snapshot_prop.get("pattern") != expected_snapshot_pattern
        ):
            _error(
                errors,
                "events.yaml: reset.data_schema.snapshot_url must use the exact anchored "
                f"pattern {expected_snapshot_pattern}",
            )

    queues = optional_mapping(events_doc, "bounded_queues", "events.yaml", errors)
    if not is_positive_integer(queues.get("subscriber_queue_bound")):
        _error(errors, "events.yaml: bounded_queues.subscriber_queue_bound must be positive")
    if queues.get("overflow_behavior") != "reset":
        _error(errors, "events.yaml: bounded_queues.overflow_behavior must be reset")
    if queues.get("overflow_reason") != "queue_overflow":
        _error(errors, "events.yaml: bounded_queues.overflow_reason must be queue_overflow")
    overflow_delivery = str(queues.get("overflow_delivery", "")).lower()
    if "closes" not in overflow_delivery or "snapshot" not in overflow_delivery:
        _error(
            errors,
            "events.yaml: bounded_queues.overflow_delivery must close the lagging stream "
            "and require a fresh snapshot",
        )
    if queues.get("writer_blocking") != "forbidden":
        _error(errors, "events.yaml: bounded_queues.writer_blocking must be forbidden")

    retention = optional_mapping(events_doc, "retention", "events.yaml", errors)
    min_hours = retention.get("min_hours")
    min_events = retention.get("min_events")
    if not is_positive_integer(min_hours) or min_hours < 24:
        _error(errors, "events.yaml: retention.min_hours must be at least 24")
    if not is_positive_integer(min_events) or min_events < 10000:
        _error(errors, "events.yaml: retention.min_events must be at least 10000")
    if retention.get("expiry_behavior") != "reset":
        _error(errors, "events.yaml: retention.expiry_behavior must be reset")
    if retention.get("expiry_reason") != "replay_expired":
        _error(errors, "events.yaml: retention.expiry_reason must be replay_expired")

    envelope = events_doc.get("event_envelope_schema")
    if not isinstance(envelope, dict):
        _error(errors, "events.yaml: event_envelope_schema must be a mapping")
    else:
        _check_json_schema("events.yaml: event_envelope_schema", envelope, errors)
        envelope_properties = envelope.get("properties") if isinstance(envelope.get("properties"), dict) else {}
        envelope_closure_view = dict(envelope)
        envelope_closure_view["properties"] = {
            **envelope_properties,
            # The generic payload slot is closed per event payload_schema below.
            "payload": {"type": "object", "additionalProperties": False},
        }
        _require_closed_objects(envelope_closure_view, "events.yaml: event_envelope_schema", errors)
        required = set(_required_fields(envelope, "events.yaml: event_envelope_schema", errors))
        missing = sorted(REQUIRED_ENVELOPE_FIELDS - required)
        if missing:
            _error(
                errors,
                f"events.yaml: event_envelope_schema must require {', '.join(missing)}",
            )
        props = envelope.get("properties") if isinstance(envelope.get("properties"), dict) else {}
        event_type_prop = props.get("event_type")
        if (
            not isinstance(event_type_prop, dict)
            or not isinstance(event_type_prop.get("pattern"), str)
            or event_type_prop["pattern"] != EVENT_NAME_PATTERN.pattern
        ):
            _error(errors, "events.yaml: event_envelope_schema.event_type pattern must match event names")
        event_id_prop = props.get("event_id")
        if (
            not isinstance(event_id_prop, dict)
            or not isinstance(event_id_prop.get("pattern"), str)
            or not event_id_prop["pattern"].startswith("^evt_")
        ):
            _error(errors, "events.yaml: event_envelope_schema.event_id must use evt_ prefix pattern")
        for field in ("room_seq", "entity_revision"):
            prop = props.get(field)
            if (
                not isinstance(prop, dict)
                or prop.get("type") != "integer"
                or prop.get("minimum") != 1
            ):
                _error(errors, f"events.yaml: event_envelope_schema.{field} must be integer >= 1")
        occurred = props.get("occurred_at")
        if (
            not isinstance(occurred, dict)
            or occurred.get("format") != "date-time"
            or "Z" not in str(occurred.get("pattern", ""))
        ):
            _error(errors, "events.yaml: event_envelope_schema.occurred_at must be UTC RFC 3339")
        cause = props.get("cause")
        if not isinstance(cause, dict):
            _error(errors, "events.yaml: event_envelope_schema.cause must be a schema")
        else:
            cause_required = set(_required_fields(cause, "events.yaml: cause", errors))
            if "kind" not in cause_required:
                _error(errors, "events.yaml: event_envelope_schema.cause must require kind")
            cause_props = cause.get("properties") if isinstance(cause.get("properties"), dict) else {}
            kind = cause_props.get("kind")
            kind_enum = kind.get("enum") if isinstance(kind, dict) else None
            if not isinstance(kind_enum, list) or {str(v) for v in kind_enum} != CAUSE_KINDS:
                _error(errors, "events.yaml: event_envelope_schema.cause.kind enum must be submission/mutation/system")
        payload_prop = props.get("payload")
        if not isinstance(payload_prop, dict) or payload_prop.get("type") != "object":
            _error(errors, "events.yaml: event_envelope_schema.payload must be an object schema")

    events = events_doc.get("events")
    if not isinstance(events, list) or not events:
        _error(errors, "events.yaml: events must be a non-empty list")
        return
    seen_names: set[str] = set()
    payload_required_by_name: dict[str, set[str]] = {}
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
        _scan_credential_fields(
            payload_schema, f"events.yaml: {name}.payload_schema", errors, {}
        )
        _require_closed_objects(
            payload_schema, f"events.yaml: {name}.payload_schema", errors
        )
        payload_required = set(
            _required_fields(payload_schema, f"events.yaml: {name}.payload_schema", errors)
        )
        if not payload_required:
            _error(errors, f"events.yaml: event {name!r} payload_schema must require fields")
        payload_required_by_name[name] = payload_required

    for canonical_name, required_fields in CANONICAL_EVENT_PAYLOADS.items():
        if canonical_name not in seen_names:
            _error(errors, f"events.yaml: canonical event {canonical_name!r} is missing")
            continue
        missing = sorted(required_fields - payload_required_by_name.get(canonical_name, set()))
        if missing:
            _error(
                errors,
                f"events.yaml: canonical event {canonical_name!r} payload_schema must require {missing}",
            )

    bindings = optional_mapping(events_doc, "entity_bindings", "events.yaml", errors)
    for binding_name in sorted(set(bindings) - seen_names):
        _error(errors, f"events.yaml: entity_bindings references unknown event {binding_name!r}")
    envelope_props = (
        envelope.get("properties") if isinstance(envelope, dict) and isinstance(envelope.get("properties"), dict) else {}
    )

    def _types_of(schema: Any) -> set[str]:
        if not isinstance(schema, dict):
            return set()
        value = schema.get("type")
        if isinstance(value, str):
            return {value}
        if isinstance(value, list):
            return {str(part) for part in value}
        return set()

    envelope_entity_types = _types_of(envelope_props.get("entity_id"))
    envelope_revision_types = _types_of(envelope_props.get("entity_revision"))
    payload_properties_by_name: dict[str, dict[str, Any]] = {}
    for entry in events:
        if isinstance(entry, dict) and isinstance(entry.get("name"), str) and isinstance(entry.get("payload_schema"), dict):
            props = entry["payload_schema"].get("properties")
            payload_properties_by_name[entry["name"]] = props if isinstance(props, dict) else {}
    # Every durable event (canonical or additive) must declare a validated
    # entity binding so envelope entity_id/entity_revision semantics are defined.
    for canonical_name in sorted(seen_names):
        binding = bindings.get(canonical_name)
        if not isinstance(binding, dict):
            _error(errors, f"events.yaml: entity_bindings must define {canonical_name!r}")
            continue
        payload_fields = payload_required_by_name.get(canonical_name, set())
        payload_props = payload_properties_by_name.get(canonical_name, {})
        entity_field = binding.get("entity_id_field")
        if not isinstance(entity_field, str) or entity_field not in payload_fields:
            _error(
                errors,
                f"events.yaml: {canonical_name}.entity_id_field must name a required payload field",
            )
        else:
            field_types = _types_of(payload_props.get(entity_field))
            if (
                not field_types
                or not envelope_entity_types
                or field_types != envelope_entity_types
            ):
                _error(
                    errors,
                    f"events.yaml: {canonical_name}.{entity_field} type {sorted(field_types)} "
                    f"is incompatible with envelope entity_id type {sorted(envelope_entity_types)}",
                )
        revision_field = binding.get("revision_field")
        if revision_field is not None and (
            not isinstance(revision_field, str) or revision_field not in payload_fields
        ):
            _error(
                errors,
                f"events.yaml: {canonical_name}.revision_field must be null or a required payload field",
            )
        elif isinstance(revision_field, str):
            field_types = _types_of(payload_props.get(revision_field))
            if (
                not field_types
                or not envelope_revision_types
                or field_types != envelope_revision_types
            ):
                _error(
                    errors,
                    f"events.yaml: {canonical_name}.{revision_field} type {sorted(field_types)} "
                    f"is incompatible with envelope entity_revision type {sorted(envelope_revision_types)}",
                )
        if not isinstance(binding.get("rule"), str) or not binding.get("rule"):
            _error(errors, f"events.yaml: {canonical_name} entity binding must explain its rule")


# ---------------------------------------------------------------------------
# Frozen v1 baseline and additive-only compatibility checks
# ---------------------------------------------------------------------------


def _canon(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def normalize_schema(schema: Any) -> dict[str, Any]:
    if not isinstance(schema, dict):
        return {"invalid": True}
    out: dict[str, Any] = {}
    reference = schema.get("$ref")
    if isinstance(reference, str):
        out["ref"] = reference.rsplit("/", 1)[-1] if reference.startswith("#/components/schemas/") else reference
    if "type" in schema:
        value = schema["type"]
        if isinstance(value, list):
            out["type"] = sorted(str(part) for part in value)
        else:
            out["type"] = str(value)
    for key in ("format", "pattern", "description"):
        if key in schema:
            out[key] = schema[key]
    for key in (
        "minimum",
        "maximum",
        "minItems",
        "maxItems",
        "minLength",
        "maxLength",
        "minProperties",
        "maxProperties",
        "multipleOf",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "uniqueItems",
        "additionalProperties",
        "unevaluatedProperties",
        "readOnly",
        "writeOnly",
        "deprecated",
    ):
        if key in schema:
            out[key] = schema[key]
    if "const" in schema:
        out["const"] = schema["const"]
    if "enum" in schema and isinstance(schema["enum"], list):
        out["enum"] = sorted(schema["enum"], key=_canon)
    if "required" in schema:
        required = schema["required"]
        if isinstance(required, list):
            out["required"] = sorted(str(field) for field in required)
    if isinstance(schema.get("properties"), dict):
        out["properties"] = {
            str(name): normalize_schema(prop) for name, prop in schema["properties"].items()
        }
    if isinstance(schema.get("patternProperties"), dict):
        out["patternProperties"] = {
            str(pattern): normalize_schema(prop)
            for pattern, prop in schema["patternProperties"].items()
        }
    if isinstance(schema.get("dependentRequired"), dict):
        out["dependentRequired"] = {
            str(field): sorted(str(dep) for dep in deps)
            if isinstance(deps, list)
            else deps
            for field, deps in schema["dependentRequired"].items()
        }
    if isinstance(schema.get("dependentSchemas"), dict):
        out["dependentSchemas"] = {
            str(field): normalize_schema(dep_schema)
            for field, dep_schema in schema["dependentSchemas"].items()
        }
    for key in ("items", "unevaluatedItems", "contains", "propertyNames", "not", "if", "then", "else"):
        if isinstance(schema.get(key), dict):
            out[key] = normalize_schema(schema[key])
        elif isinstance(schema.get(key), bool):
            out[key] = schema[key]
    for key in ("allOf", "oneOf", "anyOf", "prefixItems"):
        if isinstance(schema.get(key), list):
            out[key] = [normalize_schema(branch) for branch in schema[key]]
    if isinstance(schema.get("discriminator"), dict):
        discriminator = schema["discriminator"]
        mapping = discriminator.get("mapping") if isinstance(discriminator.get("mapping"), dict) else {}
        out["discriminator"] = {
            "propertyName": discriminator.get("propertyName"),
            "mapping": {
                str(key): (
                    str(value).rsplit("/", 1)[-1]
                    if isinstance(value, str) and value.startswith("#/components/schemas/")
                    else value
                )
                for key, value in sorted(mapping.items())
            },
        }
    # Fail closed for unrecognized schema keywords: freeze their raw value in
    # the normalized snapshot and compare them in compatibility checks.
    for key, value in schema.items():
        if key not in KNOWN_SCHEMA_KEYWORDS:
            out[key] = value
    return out


def _normalize_content(content: Any) -> dict[str, Any]:
    if not isinstance(content, dict):
        return {}
    return {
        str(media_type): normalize_schema(media.get("schema")) if isinstance(media, dict) else {}
        for media_type, media in content.items()
    }


def _normalize_header(header: Any) -> dict[str, Any]:
    if not isinstance(header, dict):
        return {"invalid": True}
    reference = header.get("$ref")
    if isinstance(reference, str):
        return {
            "ref": reference.rsplit("/", 1)[-1],
            "description": header.get("description"),
        }
    return {
        "schema": normalize_schema(header.get("schema")),
        "required": bool(header.get("required", False)),
        "description": header.get("description"),
    }


def _normalize_response_shape(response: Any) -> dict[str, Any]:
    if not isinstance(response, dict):
        return {"invalid": True}
    reference = response.get("$ref")
    if isinstance(reference, str):
        return {"ref": reference.rsplit("/", 1)[-1]}
    headers = response.get("headers") if isinstance(response.get("headers"), dict) else {}
    return {
        "content": _normalize_content(response.get("content")),
        "headers": {str(name): _normalize_header(header) for name, header in headers.items()},
    }


def _normalize_parameters(raw_parameters: Any) -> list[dict[str, Any]]:
    parameters: list[dict[str, Any]] = []
    if not isinstance(raw_parameters, list):
        return parameters
    def parameter_wire_fields(parameter: dict[str, Any]) -> dict[str, Any]:
        style = parameter.get(
            "style", "simple" if parameter.get("in") in ("path", "header") else "form"
        )
        return {
            "style": style,
            "explode": bool(parameter.get("explode", style == "form")),
            "allowReserved": bool(parameter.get("allowReserved", False)),
            "allowEmptyValue": bool(parameter.get("allowEmptyValue", False)),
            "deprecated": bool(parameter.get("deprecated", False)),
        }

    for parameter in raw_parameters:
        if not isinstance(parameter, dict):
            continue
        if isinstance(parameter.get("$ref"), str):
            parameters.append({"ref": str(parameter["$ref"]).rsplit("/", 1)[-1]})
        else:
            wire_fields = parameter_wire_fields(parameter)
            parameters.append(
                {
                    "name": parameter.get("name"),
                    "in": parameter.get("in"),
                    "required": bool(parameter.get("required", False)),
                    "style": wire_fields["style"],
                    "explode": wire_fields["explode"],
                    "allowReserved": wire_fields["allowReserved"],
                    "allowEmptyValue": wire_fields["allowEmptyValue"],
                    "deprecated": wire_fields["deprecated"],
                    "schema": normalize_schema(parameter.get("schema")),
                }
            )
    return parameters


def _collect_operations(openapi_doc: dict[str, Any]) -> tuple[dict[str, Any], dict[str, list[str]]]:
    paths = openapi_doc.get("paths") if isinstance(openapi_doc.get("paths"), dict) else {}
    operations: dict[str, Any] = {}
    path_methods: dict[str, list[str]] = {}
    for path, methods in paths.items():
        if not isinstance(path, str) or not isinstance(methods, dict):
            continue
        path_methods[path] = sorted(
            str(method) for method in methods.keys() if str(method).lower() in OPENAPI_HTTP_METHODS
        )
        path_parameters = _normalize_parameters(methods.get("parameters"))
        for method, operation in methods.items():
            if str(method).lower() not in OPENAPI_HTTP_METHODS or not isinstance(operation, dict):
                continue
            op_id = operation.get("operationId")
            if not isinstance(op_id, str):
                continue
            parameters = list(path_parameters) + _normalize_parameters(operation.get("parameters"))
            request_body = operation.get("requestBody")
            request_body_shape: Any = None
            if isinstance(request_body, dict):
                if isinstance(request_body.get("$ref"), str):
                    request_body_shape = {"ref": str(request_body["$ref"]).rsplit("/", 1)[-1]}
                else:
                    request_body_shape = {
                        "required": bool(request_body.get("required", False)),
                        "content": _normalize_content(request_body.get("content")),
                    }
            responses: dict[str, Any] = {}
            raw_responses = operation.get("responses")
            if isinstance(raw_responses, dict):
                responses = {
                    str(status): _normalize_response_shape(response)
                    for status, response in raw_responses.items()
                }
            operations[op_id] = {
                "path": path,
                "method": str(method),
                "summary": operation.get("summary"),
                "description": operation.get("description"),
                "security": operation.get("security"),
                "parameters": parameters,
                "request_body": request_body_shape,
                "responses": responses,
            }
    return operations, path_methods


def build_baseline_snapshot(
    openapi_doc: dict[str, Any], events_doc: dict[str, Any]
) -> dict[str, Any]:
    info = openapi_doc.get("info") if isinstance(openapi_doc.get("info"), dict) else {}
    version = str(info.get("version", ""))
    major = version.split(".", 1)[0] if "." in version else "1"
    operations, path_methods = _collect_operations(openapi_doc)
    components = openapi_doc.get("components") if isinstance(openapi_doc.get("components"), dict) else {}
    schemas = components.get("schemas") if isinstance(components.get("schemas"), dict) else {}
    security_schemes = (
        components.get("securitySchemes") if isinstance(components.get("securitySchemes"), dict) else {}
    )
    cookie = security_schemes.get("cookieAuth") if isinstance(security_schemes.get("cookieAuth"), dict) else {}
    raw_responses = components.get("responses") if isinstance(components.get("responses"), dict) else {}
    response_components = {
        str(name): {
            "content": _normalize_content(response.get("content")),
            "headers": {
                str(header_name): _normalize_header(header)
                for header_name, header in (
                    response.get("headers") if isinstance(response.get("headers"), dict) else {}
                ).items()
            },
        }
        for name, response in raw_responses.items()
        if isinstance(response, dict)
    }
    raw_headers = components.get("headers") if isinstance(components.get("headers"), dict) else {}
    header_components = {
        str(name): _normalize_header(header)
        for name, header in raw_headers.items()
        if isinstance(header, dict)
    }
    raw_parameters = components.get("parameters") if isinstance(components.get("parameters"), dict) else {}
    def component_parameter_wire_fields(parameter: dict[str, Any]) -> dict[str, Any]:
        style = parameter.get(
            "style", "simple" if parameter.get("in") in ("path", "header") else "form"
        )
        return {
            "style": style,
            "explode": bool(parameter.get("explode", style == "form")),
            "allowReserved": bool(parameter.get("allowReserved", False)),
            "allowEmptyValue": bool(parameter.get("allowEmptyValue", False)),
            "deprecated": bool(parameter.get("deprecated", False)),
        }

    parameter_components = {
        str(name): {
            "name": parameter.get("name"),
            "in": parameter.get("in"),
            "required": bool(parameter.get("required", False)),
            "style": component_parameter_wire_fields(parameter)["style"],
            "explode": component_parameter_wire_fields(parameter)["explode"],
            "allowReserved": component_parameter_wire_fields(parameter)["allowReserved"],
            "allowEmptyValue": component_parameter_wire_fields(parameter)["allowEmptyValue"],
            "deprecated": component_parameter_wire_fields(parameter)["deprecated"],
            "schema": normalize_schema(parameter.get("schema")),
        }
        for name, parameter in raw_parameters.items()
        if isinstance(parameter, dict)
    }
    raw_request_bodies = (
        components.get("requestBodies") if isinstance(components.get("requestBodies"), dict) else {}
    )
    request_body_components = {
        str(name): (
            {"ref": str(body["$ref"]).rsplit("/", 1)[-1]}
            if isinstance(body.get("$ref"), str)
            else {
                "required": bool(body.get("required", False)),
                "content": _normalize_content(body.get("content")),
            }
        )
        for name, body in raw_request_bodies.items()
        if isinstance(body, dict)
    }
    events_list = events_doc.get("events") if isinstance(events_doc.get("events"), list) else []
    event_names = [
        str(entry.get("name"))
        for entry in events_list
        if isinstance(entry, dict) and entry.get("name") is not None
    ]
    payloads = {
        str(entry.get("name")): normalize_schema(entry.get("payload_schema"))
        for entry in events_list
        if isinstance(entry, dict) and isinstance(entry.get("name"), str)
    }
    heartbeat = events_doc.get("heartbeat") if isinstance(events_doc.get("heartbeat"), dict) else {}
    reset = events_doc.get("reset") if isinstance(events_doc.get("reset"), dict) else {}
    events_snapshot = {
        "interface": events_doc.get("interface"),
        "media_type": events_doc.get("media_type"),
        "endpoint": events_doc.get("endpoint"),
        "identifier_pattern": events_doc.get("identifier_pattern"),
        "auth": events_doc.get("auth"),
        "cursor": events_doc.get("cursor"),
        "initial_handshake": events_doc.get("initial_handshake"),
        "entity_bindings": events_doc.get("entity_bindings"),
        "polling_fallback": events_doc.get("polling_fallback"),
        "framing": events_doc.get("framing"),
        "ordering": events_doc.get("ordering"),
        "bounded_queues": events_doc.get("bounded_queues"),
        "retention": events_doc.get("retention"),
        "heartbeat_controls": {
            key: heartbeat.get(key)
            for key in ("event", "durable", "interval_seconds", "advances_cursor", "id_field")
        },
        "reset_controls": {
            key: reset.get(key)
            for key in (
                "event",
                "durable",
                "advances_cursor",
                "id_field",
                "reasons",
                "requires_snapshot_before_resume",
                "authorization_change_rule",
                "delivery",
                "behavior",
            )
        },
        "event_names": sorted(event_names),
        "envelope": normalize_schema(events_doc.get("event_envelope_schema")),
        "payloads": payloads,
        "heartbeat_data": normalize_schema(heartbeat.get("data_schema")),
        "reset_data": normalize_schema(reset.get("data_schema")),
    }
    snapshot = {
        "interface": EXPECTED_BASELINE_INTERFACE,
        "openapi_version": version,
        "major": major,
        "operations": operations,
        "paths": path_methods,
        "servers": [
            server.get("url")
            for server in (openapi_doc.get("servers") or [])
            if isinstance(server, dict)
        ],
        "cookie_auth": {
            "type": cookie.get("type"),
            "in": cookie.get("in"),
            "name": cookie.get("name"),
        },
        "response_components": response_components,
        "request_body_components": request_body_components,
        "header_components": header_components,
        "parameter_components": parameter_components,
        "schemas": {str(name): normalize_schema(schema) for name, schema in schemas.items()},
        "events": events_snapshot,
    }
    snapshot["digest"] = baseline_digest(snapshot)
    return snapshot


def baseline_digest(snapshot: dict[str, Any]) -> str:
    payload = {key: value for key, value in snapshot.items() if key != "digest"}
    return hashlib.sha256(_canon(payload).encode("utf-8")).hexdigest()


def _compatible_branch(base: dict[str, Any], current: dict[str, Any]) -> bool:
    temp: list[str] = []
    _compat_shape(base, current, "", temp, 0, allow_additions=False)
    return not temp


def _compat_shape(
    base: dict[str, Any],
    current: Any,
    label: str,
    errors: list[str],
    depth: int,
    allow_additions: bool = True,
) -> None:
    if depth > 40 or not isinstance(base, dict) or not base:
        return
    if not isinstance(current, dict):
        _error(errors, f"{label}: breaking schema shape change (expected mapping)")
        return
    if "ref" in base:
        if current.get("ref") != base["ref"]:
            _error(
                errors,
                f"{label}: breaking $ref change {base['ref']!r} -> {current.get('ref')!r}",
            )
    elif "ref" in current:
        _error(errors, f"{label}: breaking change from inline schema to $ref {current['ref']!r}")

    scalar_keys = [
        "type",
        "format",
        "pattern",
        "description",
        "minimum",
        "maximum",
        "minItems",
        "maxItems",
        "minLength",
        "maxLength",
        "minProperties",
        "maxProperties",
        "multipleOf",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "uniqueItems",
        "additionalProperties",
        "unevaluatedProperties",
        "readOnly",
        "writeOnly",
        "deprecated",
        "const",
        "enum",
    ]
    for key in scalar_keys:
        if key in base:
            if key not in current or _canon(current[key]) != _canon(base[key]):
                _error(
                    errors,
                    f"{label}: breaking {key} change {base[key]!r} -> {current.get(key)!r}",
                )
        elif key in current:
            _error(errors, f"{label}: breaking added {key} constraint {current[key]!r}")

    base_required = base.get("required", [])
    current_required = current.get("required", [])
    if base_required != current_required:
        removed = sorted(set(base_required) - set(current_required))
        added = sorted(set(current_required) - set(base_required))
        _error(
            errors,
            f"{label}: breaking required-field change (removed={removed}, added={added})",
        )

    base_props = base.get("properties") if isinstance(base.get("properties"), dict) else {}
    current_props = current.get("properties") if isinstance(current.get("properties"), dict) else {}
    for prop_name in sorted(base_props):
        if prop_name not in current_props:
            _error(errors, f"{label}: breaking removed property {prop_name!r}")
            continue
        _compat_shape(
            base_props[prop_name],
            current_props[prop_name],
            f"{label}.{prop_name}",
            errors,
            depth + 1,
            allow_additions=allow_additions,
        )
    if not allow_additions:
        for prop_name in sorted(set(current_props) - set(base_props)):
            _error(
                errors,
                f"{label}: breaking added constraint on composed property {prop_name!r}",
            )

    if "items" in base:
        if "items" not in current:
            _error(errors, f"{label}: breaking removed array items schema")
        elif isinstance(base["items"], bool) or isinstance(current["items"], bool):
            if _canon(current["items"]) != _canon(base["items"]):
                _error(errors, f"{label}: breaking items schema change")
        else:
            _compat_shape(
                base["items"],
                current["items"],
                f"{label}.items",
                errors,
                depth + 1,
                allow_additions=allow_additions,
            )
    elif "items" in current:
        _error(errors, f"{label}: breaking added array items constraint")

    for strict_key in (
        "contains",
        "propertyNames",
        "not",
        "if",
        "then",
        "else",
        "patternProperties",
        "dependentRequired",
        "dependentSchemas",
        "unevaluatedItems",
        "prefixItems",
    ):
        if strict_key in base:
            if strict_key not in current or _canon(current[strict_key]) != _canon(base[strict_key]):
                _error(errors, f"{label}: breaking {strict_key} constraint change")
        elif strict_key in current:
            _error(errors, f"{label}: breaking added {strict_key} constraint")

    for keyword in ("allOf", "oneOf", "anyOf"):
        base_branches = base.get(keyword)
        current_branches = current.get(keyword)
        if isinstance(base_branches, list):
            if not isinstance(current_branches, list):
                _error(errors, f"{label}: breaking removed {keyword} constraints")
                continue
            if keyword in ("allOf", "oneOf") and len(current_branches) != len(base_branches):
                _error(
                    errors,
                    f"{label}: breaking {keyword} branch count change "
                    f"{len(base_branches)} -> {len(current_branches)}",
                )
            for index, branch in enumerate(base_branches):
                if not any(_compatible_branch(branch, candidate) for candidate in current_branches):
                    _error(
                        errors,
                        f"{label}: breaking {keyword} branch {index} is no longer compatible",
                    )
        elif isinstance(current_branches, list):
            _error(errors, f"{label}: breaking added {keyword} constraint")

    if "discriminator" in base:
        base_disc = base["discriminator"]
        current_disc = current.get("discriminator")
        if not isinstance(current_disc, dict):
            _error(errors, f"{label}: breaking removed discriminator")
        else:
            if base_disc.get("propertyName") != current_disc.get("propertyName"):
                _error(errors, f"{label}: breaking discriminator propertyName change")
            base_mapping = base_disc.get("mapping") if isinstance(base_disc.get("mapping"), dict) else {}
            current_mapping = current_disc.get("mapping") if isinstance(current_disc.get("mapping"), dict) else {}
            for key, value in base_mapping.items():
                if current_mapping.get(key) != value:
                    _error(
                        errors,
                        f"{label}: breaking discriminator mapping change for {key!r}",
                    )
    elif "discriminator" in current:
        _error(errors, f"{label}: breaking added discriminator")

    handled_keys = {
        "ref",
        "type",
        "format",
        "pattern",
        "required",
        "properties",
        "items",
        "allOf",
        "oneOf",
        "anyOf",
        "discriminator",
        "description",
        "title",
        "example",
        "examples",
        "default",
        "$comment",
    } | set(scalar_keys) | set(
        (
            "contains",
            "propertyNames",
            "not",
            "if",
            "then",
            "else",
            "patternProperties",
            "dependentRequired",
            "dependentSchemas",
            "unevaluatedItems",
            "prefixItems",
        )
    )
    for key in sorted(set(base) - handled_keys):
        if key not in current or _canon(current[key]) != _canon(base[key]):
            _error(errors, f"{label}: breaking unrecognized schema constraint {key} changed")
    for key in sorted(set(current) - handled_keys - set(base)):
        _error(errors, f"{label}: breaking added unrecognized schema constraint {key}")


def validate_baseline_compatibility(
    contract_root: Path,
    openapi_doc: dict[str, Any],
    events_doc: dict[str, Any],
    errors: list[str],
    summary: dict[str, Any],
) -> None:
    baseline_path = contract_root / BASELINE_FILE
    summary["baseline"] = "missing"
    baseline_source = _contained_artifact(
        contract_root.parent,
        baseline_path,
        f"contracts/{BASELINE_FILE}",
        errors,
    )
    if baseline_source is None:
        return
    try:
        baseline = strict_json_loads(baseline_source.read_text(encoding="utf-8"))
    except (OSError, UnicodeError) as exc:
        _error(errors, f"contracts/{BASELINE_FILE}: cannot read baseline: {exc.__class__.__name__}")
        return
    except ValueError as exc:
        _error(errors, f"contracts/{BASELINE_FILE}: invalid or ambiguous JSON: {exc}")
        return
    if not isinstance(baseline, dict) or baseline.get("interface") != EXPECTED_BASELINE_INTERFACE:
        _error(
            errors,
            f"contracts/{BASELINE_FILE}: interface must be {EXPECTED_BASELINE_INTERFACE}",
        )
        return
    summary["baseline"] = "checked"

    info = openapi_doc.get("info") if isinstance(openapi_doc.get("info"), dict) else {}
    current_version = str(info.get("version", ""))
    current_major = current_version.split(".", 1)[0] if "." in current_version else "1"
    baseline_major = str(baseline.get("major", "1"))
    baseline_events = baseline.get("events") if isinstance(baseline.get("events"), dict) else {}

    stored_digest = baseline.get("digest")
    computed_digest = baseline_digest(baseline)
    if stored_digest != computed_digest:
        _error(
            errors,
            f"contracts/{BASELINE_FILE}: digest does not match baseline payload "
            "(baseline tampered or regenerated without updating the digest)",
        )
    if computed_digest != BASELINE_DIGEST:
        _error(
            errors,
            f"contracts/{BASELINE_FILE}: baseline digest {computed_digest} is not the reviewed "
            f"pinned digest {BASELINE_DIGEST} in validate.py",
        )

    if current_major != baseline_major:
        # A breaking change is permitted only under a strictly newer major
        # interface version with a distinct SSE interface definition.
        if not current_major.isdigit() or not baseline_major.isdigit() or int(current_major) <= int(baseline_major):
            _error(
                errors,
                f"contracts/{BASELINE_FILE}: major version must increase for breaking changes "
                f"(baseline v{baseline_major}, found v{current_major})",
            )
            summary["baseline"] = "invalid"
            return
        if events_doc.get("interface") == baseline_events.get("interface"):
            _error(
                errors,
                f"contracts/{BASELINE_FILE}: major version bump requires a new SSE interface "
                f"identifier (still {events_doc.get('interface')!r})",
            )
        summary["baseline"] = f"new-major-v{current_major}"
        return

    # Operations, parameters, request bodies and responses must retain their
    # baseline wire contract and security requirements.
    current_snapshot = build_baseline_snapshot(openapi_doc, events_doc)
    current_operations = current_snapshot.get("operations") or {}
    current_path_methods = {
        path: set(methods) for path, methods in (current_snapshot.get("paths") or {}).items()
    }
    current_parameter_components = current_snapshot.get("parameter_components") or {}

    def _compat_parameters(
        base_params: Any, current_params: Any, label: str
    ) -> None:
        base_list = base_params if isinstance(base_params, list) else []
        current_list = current_params if isinstance(current_params, list) else []

        def key_of(parameter: dict[str, Any]) -> tuple[str, ...]:
            if "ref" in parameter:
                return ("ref", str(parameter["ref"]))
            return ("name", str(parameter.get("name")), str(parameter.get("in")))

        current_by_key = {
            key_of(parameter): parameter
            for parameter in current_list
            if isinstance(parameter, dict)
        }
        base_keys: set[tuple[str, ...]] = set()
        for base_param in base_list:
            if not isinstance(base_param, dict):
                continue
            key = key_of(base_param)
            base_keys.add(key)
            current_param = current_by_key.get(key)
            if current_param is None:
                _error(errors, f"{label}: breaking removed parameter {key}")
                continue
            if "ref" in base_param:
                if current_param.get("ref") != base_param.get("ref"):
                    _error(errors, f"{label}: breaking parameter reference change for {key}")
            else:
                if bool(current_param.get("required", False)) != bool(
                    base_param.get("required", False)
                ):
                    _error(errors, f"{label}: breaking parameter required flag change for {key}")
                for wire_field in (
                    "style",
                    "explode",
                    "allowReserved",
                    "allowEmptyValue",
                    "deprecated",
                ):
                    if current_param.get(wire_field) != base_param.get(wire_field):
                        _error(
                            errors,
                            f"{label}: breaking parameter serialization change {wire_field} "
                            f"for {key}: {base_param.get(wire_field)!r} -> {current_param.get(wire_field)!r}",
                        )
                _compat_shape(
                    base_param.get("schema") or {},
                    current_param.get("schema") or {},
                    f"{label} parameter {key} schema",
                    errors,
                    0,
                )
        for key, current_param in current_by_key.items():
            if key in base_keys:
                continue
            if "ref" in current_param:
                component = current_parameter_components.get(current_param["ref"])
                if isinstance(component, dict) and bool(component.get("required", False)):
                    _error(
                        errors,
                        f"{label}: breaking added required referenced parameter {key}",
                    )
            elif bool(current_param.get("required", False)):
                _error(errors, f"{label}: breaking added required parameter {key}")

    def _compat_content(
        base_content: Any, current_content: Any, label: str
    ) -> None:
        base_map = base_content if isinstance(base_content, dict) else {}
        current_map = current_content if isinstance(current_content, dict) else {}
        for media_type in sorted(base_map):
            if media_type not in current_map:
                _error(errors, f"{label}: breaking removed content type {media_type}")
                continue
            _compat_shape(
                base_map[media_type],
                current_map[media_type],
                f"{label} ({media_type}) schema",
                errors,
                0,
            )

    def _compat_request_body(base_body: Any, current_body: Any, label: str) -> None:
        if base_body is None:
            if current_body is not None:
                _error(errors, f"{label}: breaking added request body")
            return
        if current_body is None:
            _error(errors, f"{label}: breaking removed request body")
            return
        if "ref" in base_body:
            if current_body.get("ref") != base_body.get("ref"):
                _error(errors, f"{label}: breaking request body reference change")
            return
        if "ref" in current_body:
            _error(errors, f"{label}: breaking request body representation change")
            return
        if bool(current_body.get("required", False)) != bool(base_body.get("required", False)):
            _error(errors, f"{label}: breaking request body required flag change")
        _compat_content(base_body.get("content"), current_body.get("content"), label)
    def _compat_header(base_header: Any, current_header: Any, label: str) -> None:
        if not isinstance(base_header, dict) or not isinstance(current_header, dict):
            _error(errors, f"{label}: breaking header shape change")
            return
        if "ref" in base_header:
            if current_header.get("ref") != base_header.get("ref"):
                _error(errors, f"{label}: breaking header component reference change")
            if current_header.get("description") != base_header.get("description"):
                _error(errors, f"{label}: breaking header description change")
            return
        if "ref" in current_header:
            _error(errors, f"{label}: breaking header representation change")
            return
        if bool(current_header.get("required", False)) != bool(
            base_header.get("required", False)
        ):
            _error(errors, f"{label}: breaking header required flag change")
        if current_header.get("description") != base_header.get("description"):
            _error(errors, f"{label}: breaking header description change")
        _compat_shape(
            base_header.get("schema") or {},
            current_header.get("schema") or {},
            f"{label} schema",
            errors,
            0,
        )

    def _compat_headers(base_headers: Any, current_headers: Any, label: str) -> None:
        base_map = base_headers if isinstance(base_headers, dict) else {}
        current_map = current_headers if isinstance(current_headers, dict) else {}
        for header_name in sorted(base_map):
            if header_name not in current_map:
                _error(errors, f"{label}: breaking removed header {header_name}")
                continue
            _compat_header(
                base_map[header_name],
                current_map[header_name],
                f"{label} header {header_name}",
            )

    def _compat_response_shape(base_response: Any, current_response: Any, label: str) -> None:
        if not isinstance(base_response, dict) or not isinstance(current_response, dict):
            _error(errors, f"{label}: breaking response shape change")
            return
        if "ref" in base_response:
            if current_response.get("ref") != base_response.get("ref"):
                _error(errors, f"{label}: breaking response component reference change")
            return
        if "ref" in current_response:
            _error(errors, f"{label}: breaking response representation change")
            return
        _compat_headers(base_response.get("headers"), current_response.get("headers"), label)
        _compat_content(base_response.get("content"), current_response.get("content"), label)

    if current_snapshot.get("servers") != baseline.get("servers"):
        _error(
            errors,
            f"contracts/{BASELINE_FILE}: breaking change to local loopback servers declaration",
        )

    base_operations = baseline.get("operations") if isinstance(baseline.get("operations"), dict) else {}
    for op_name in sorted(base_operations):
        base_op = base_operations[op_name]
        current_op = current_operations.get(op_name)
        label = f"v1 baseline operation {op_name}"
        if not isinstance(current_op, dict):
            _error(errors, f"{label}: operation was removed")
            continue
        if current_op.get("path") != base_op.get("path") or current_op.get("method") != base_op.get("method"):
            _error(errors, f"{label}: changed path or method")
        for normative_field in ("summary", "description"):
            if current_op.get(normative_field) != base_op.get(normative_field):
                _error(
                    errors,
                    f"{label}: breaking change to normative operation {normative_field}",
                )
        if current_op.get("security") != base_op.get("security"):
            _error(errors, f"{label}: changed security requirements")
        _compat_parameters(base_op.get("parameters"), current_op.get("parameters"), label)
        _compat_request_body(base_op.get("request_body"), current_op.get("request_body"), label)
        base_responses = base_op.get("responses") if isinstance(base_op.get("responses"), dict) else {}
        current_responses = (
            current_op.get("responses") if isinstance(current_op.get("responses"), dict) else {}
        )
        for status, base_response in base_responses.items():
            if status not in current_responses:
                _error(errors, f"{label}: breaking removed response status {status}")
                continue
            _compat_response_shape(
                base_response, current_responses[status], f"{label} response {status}"
            )
        for status in sorted(set(current_responses) - set(base_responses)):
            _error(errors, f"{label}: breaking added response status {status}")

    base_responses = baseline.get("response_components")
    base_responses = base_responses if isinstance(base_responses, dict) else {}
    current_responses = current_snapshot.get("response_components") or {}
    for response_name in sorted(base_responses):
        label = f"v1 baseline component response {response_name}"
        if response_name not in current_responses:
            _error(errors, f"{label}: was removed")
            continue
        base_shape = base_responses[response_name]
        current_shape = current_responses[response_name]
        if not isinstance(base_shape, dict) or not isinstance(current_shape, dict):
            _error(errors, f"{label}: breaking response shape change")
            continue
        _compat_headers(base_shape.get("headers"), current_shape.get("headers"), label)
        _compat_content(
            base_shape.get("content"), current_shape.get("content"), label
        )

    base_request_bodies = baseline.get("request_body_components")
    base_request_bodies = (
        base_request_bodies if isinstance(base_request_bodies, dict) else {}
    )
    current_request_bodies = current_snapshot.get("request_body_components") or {}
    for body_name in sorted(base_request_bodies):
        label = f"v1 baseline component request body {body_name}"
        if body_name not in current_request_bodies:
            _error(errors, f"{label}: was removed")
            continue
        _compat_request_body(
            base_request_bodies[body_name], current_request_bodies[body_name], label
        )

    base_headers = baseline.get("header_components")
    base_headers = base_headers if isinstance(base_headers, dict) else {}
    current_headers = current_snapshot.get("header_components") or {}
    for header_name in sorted(base_headers):
        label = f"v1 baseline component header {header_name}"
        if header_name not in current_headers:
            _error(errors, f"{label}: was removed")
            continue
        _compat_header(base_headers[header_name], current_headers[header_name], label)

    base_params = baseline.get("parameter_components")
    base_params = base_params if isinstance(base_params, dict) else {}
    current_params = current_snapshot.get("parameter_components") or {}
    for parameter_name in sorted(base_params):
        label = f"v1 baseline component parameter {parameter_name}"
        if parameter_name not in current_params:
            _error(errors, f"{label}: was removed")
            continue
        base_param = base_params[parameter_name]
        current_param = current_params[parameter_name]
        if not isinstance(base_param, dict) or not isinstance(current_param, dict):
            _error(errors, f"{label}: breaking parameter shape change")
            continue
        for key in ("name", "in", "required"):
            if current_param.get(key) != base_param.get(key):
                _error(errors, f"{label}: breaking {key} change")
        for wire_field in (
            "style",
            "explode",
            "allowReserved",
            "allowEmptyValue",
            "deprecated",
        ):
            if current_param.get(wire_field) != base_param.get(wire_field):
                _error(
                    errors,
                    f"{label}: breaking parameter serialization change {wire_field}",
                )
        _compat_shape(
            base_param.get("schema") or {},
            current_param.get("schema") or {},
            f"{label} schema",
            errors,
            0,
        )

    base_paths = baseline.get("paths") if isinstance(baseline.get("paths"), dict) else {}
    for path, methods in base_paths.items():
        if path not in current_path_methods:
            _error(errors, f"contracts/{BASELINE_FILE}: path {path} was removed")
            continue
        missing_methods = sorted(set(methods) - current_path_methods[path])
        if missing_methods:
            _error(errors, f"contracts/{BASELINE_FILE}: path {path} removed method(s) {missing_methods}")

    components = openapi_doc.get("components") if isinstance(openapi_doc.get("components"), dict) else {}
    security_schemes = components.get("securitySchemes") if isinstance(components.get("securitySchemes"), dict) else {}
    cookie = security_schemes.get("cookieAuth") if isinstance(security_schemes.get("cookieAuth"), dict) else {}
    base_cookie = baseline.get("cookie_auth") if isinstance(baseline.get("cookie_auth"), dict) else {}
    for key in ("type", "in", "name"):
        if cookie.get(key) != base_cookie.get(key):
            _error(errors, f"contracts/{BASELINE_FILE}: cookieAuth {key} changed")

    schemas = components.get("schemas") if isinstance(components.get("schemas"), dict) else {}
    base_schemas = baseline.get("schemas") if isinstance(baseline.get("schemas"), dict) else {}
    for schema_name in sorted(base_schemas):
        if schema_name not in schemas:
            _error(errors, f"contracts/{BASELINE_FILE}: component schema {schema_name} was removed")
            continue
        _compat_shape(
            base_schemas[schema_name],
            normalize_schema(schemas[schema_name]),
            f"v1 baseline schema {schema_name}",
            errors,
            0,
        )

    # SSE normatives must remain identical; payloads may only add optional fields.
    if events_doc.get("interface") != baseline_events.get("interface"):
        _error(errors, f"contracts/{BASELINE_FILE}: SSE interface identifier changed")
    current_events_snapshot = current_snapshot["events"]
    for key in (
        "interface",
        "media_type",
        "endpoint",
        "identifier_pattern",
        "auth",
        "cursor",
        "initial_handshake",
        "polling_fallback",
        "framing",
        "ordering",
        "bounded_queues",
        "retention",
        "heartbeat_controls",
        "reset_controls",
    ):
        if events_doc.get("interface") == baseline_events.get("interface") and (
            current_events_snapshot.get(key) != baseline_events.get(key)
        ):
            _error(errors, f"contracts/{BASELINE_FILE}: breaking SSE change to {key}")

    base_bindings = baseline_events.get("entity_bindings")
    base_bindings = base_bindings if isinstance(base_bindings, dict) else {}
    current_bindings = current_snapshot["events"].get("entity_bindings") or {}
    for binding_name, binding in base_bindings.items():
        if current_bindings.get(binding_name) != binding:
            _error(
                errors,
                f"contracts/{BASELINE_FILE}: breaking entity binding change for {binding_name!r}",
            )

    current_names = set(current_events_snapshot.get("event_names") or [])
    base_names = baseline_events.get("event_names") if isinstance(baseline_events.get("event_names"), list) else []
    for name in base_names:
        if name not in current_names:
            _error(errors, f"contracts/{BASELINE_FILE}: event {name!r} was removed")

    _compat_shape(
        baseline_events.get("envelope") if isinstance(baseline_events.get("envelope"), dict) else {},
        current_events_snapshot.get("envelope") or {},
        "v1 baseline SSE envelope",
        errors,
        0,
    )
    base_payloads = baseline_events.get("payloads") if isinstance(baseline_events.get("payloads"), dict) else {}
    current_payloads = current_events_snapshot.get("payloads") or {}
    for name in sorted(base_payloads):
        if name not in current_payloads:
            _error(errors, f"contracts/{BASELINE_FILE}: payload schema for event {name!r} was removed")
            continue
        _compat_shape(
            base_payloads[name],
            current_payloads[name],
            f"v1 baseline event payload {name}",
            errors,
            0,
        )
    for key, label in (("heartbeat_data", "heartbeat data"), ("reset_data", "reset data")):
        _compat_shape(
            baseline_events.get(key) if isinstance(baseline_events.get(key), dict) else {},
            current_events_snapshot.get(key) or {},
            f"v1 baseline SSE {label}",
            errors,
            0,
        )


# ---------------------------------------------------------------------------
# Golden examples and SSE transcript validation
# ---------------------------------------------------------------------------


def _example_entries_without_symlink_traversal(
    directory: Path, errors: list[str]
) -> list[Path] | None:
    entries: list[Path] = []
    pending = [directory]
    while pending:
        current = pending.pop()
        try:
            children = sorted(current.iterdir(), reverse=True)
        except OSError as exc:
            _error(
                errors,
                f"contracts/examples: cannot enumerate directory: {exc.__class__.__name__}",
            )
            return None
        for path in children:
            entries.append(path)
            if not path.is_symlink() and path.is_dir():
                pending.append(path)
    return sorted(entries)


def validate_examples(
    contract_root: Path, openapi_doc: dict[str, Any], errors: list[str], summary: dict[str, Any]
) -> None:
    contract_root = Path(os.path.abspath(contract_root))
    examples_dir = contract_root / "examples"
    summary.setdefault("examples", 0)
    examples_source = _contained_artifact(
        contract_root.parent,
        examples_dir,
        "contracts/examples",
        errors,
        directory=True,
    )
    if examples_source is None:
        return
    entries = _example_entries_without_symlink_traversal(examples_source, errors)
    if entries is None:
        return
    if not entries:
        _error(errors, "contracts/examples: must contain at least one recognized contract example")
        return
    for example_path in entries:
        relative = example_path.relative_to(contract_root).as_posix()
        if example_path.is_symlink():
            _error(errors, f"{relative}: symbolic links are forbidden for contract examples")
            continue
        is_top_level_payload = (
            example_path.parent == examples_dir
            and example_path.is_file()
            and example_path.suffix == ".json"
        )
        is_transcript = (
            example_path.parent == examples_dir
            and example_path.is_file()
            and example_path.name == "events.stream.txt"
        )
        if not (is_top_level_payload or is_transcript):
            _error(
                errors,
                f"{relative}: is not a recognized contract example; use a mapped top-level JSON "
                "payload or examples/events.stream.txt",
            )
    registry = _build_registry(openapi_doc)
    components = openapi_doc.get("components")
    components = components if isinstance(components, dict) else {}
    schemas = components.get("schemas")
    schemas = schemas if isinstance(schemas, dict) else {}
    mapped_examples = sorted(
        path
        for path in entries
        if path.parent == examples_dir and path.suffix == ".json" and not path.is_symlink()
    )
    for example_path in mapped_examples:
        if not example_path.is_file():
            _error(errors, f"examples/{example_path.name}: mapped example must be a regular file")
            continue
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
            payload = strict_json_loads(example_path.read_text(encoding="utf-8"))
        except (OSError, UnicodeError) as exc:
            _error(
                errors,
                f"examples/{example_path.name}: cannot read mapped example: {exc.__class__.__name__}",
            )
            continue
        except ValueError as exc:
            _error(errors, f"examples/{example_path.name}: invalid or ambiguous JSON: {exc}")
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


def parse_sse_frames(text: str) -> list[list[str]]:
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
    if transcript_path.parent.is_symlink() or transcript_path.is_symlink():
        return
    if not transcript_path.is_file():
        return
    summary["transcript"] = "present"
    try:
        text = transcript_path.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as exc:
        _error(
            errors,
            f"events.stream.txt: cannot read transcript: {exc.__class__.__name__}",
        )
        return
    normalized_text = text.replace("\r\n", "\n").replace("\r", "\n")
    if not normalized_text.endswith("\n\n"):
        _error(
            errors,
            "events.stream.txt: transcript must terminate its final frame with a blank line",
        )
    frames = parse_sse_frames(normalized_text)
    if not frames:
        _error(errors, "events.stream.txt: transcript contains no SSE frames")
        return

    heartbeat_obj = events_doc.get("heartbeat")
    heartbeat_obj = heartbeat_obj if isinstance(heartbeat_obj, dict) else {}
    reset_obj = events_doc.get("reset")
    reset_obj = reset_obj if isinstance(reset_obj, dict) else {}
    bindings_obj = events_doc.get("entity_bindings")
    entity_bindings = bindings_obj if isinstance(bindings_obj, dict) else {}
    reset_template = str(reset_obj.get("snapshot_url_template", ""))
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
    reset_since_last_durable = True
    reset_terminal = False
    transcript_room: str | None = None
    durable_count = 0
    heartbeat_count = 0
    reset_count = 0

    for index, lines in enumerate(frames, start=1):
        label = f"events.stream.txt frame {index}"
        if reset_terminal:
            _error(
                errors,
                f"{label}: frames after reset must use a new connection/snapshot transcript "
                "(reset closes the stream and requires a fresh snapshot before resuming)",
            )
        fields: dict[str, str] = {}
        ordered_keys: list[str] = []
        for line in lines:
            if line.startswith(":"):
                continue
            match = FRAME_FIELD_PATTERN.match(line)
            if not match:
                _error(errors, f"{label}: malformed SSE field line {line[:60]!r}")
                continue
            key, value = match.group(1), match.group(2)
            ordered_keys.append(key)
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
            payload = strict_json_loads(fields["data"])
        except ValueError as exc:
            _error(errors, f"{label}: data is not valid single-line strict JSON: {exc}")
            continue
        if not isinstance(payload, dict):
            _error(errors, f"{label}: data must be a JSON object")
            continue

        if event_name == "heartbeat":
            if ordered_keys != ["event", "data"]:
                _error(errors, f"{label}: heartbeat frame fields must be ordered event, data")
            if "id" in fields:
                _error(errors, f"{label}: heartbeat frame must not carry an id")
            heartbeat_count += 1
            for problem in _jsonschema_errors(heartbeat_validator, payload):
                _error(errors, f"{label}: heartbeat data invalid: {problem}")
            room_id = payload.get("room_id")
            if transcript_room is None and isinstance(room_id, str):
                transcript_room = room_id
            elif isinstance(room_id, str) and room_id != transcript_room:
                _error(errors, f"{label}: heartbeat room_id {room_id!r} differs from transcript room")
            continue

        if event_name == "reset":
            if ordered_keys != ["event", "data"]:
                _error(errors, f"{label}: reset frame fields must be ordered event, data")
            if "id" in fields:
                _error(errors, f"{label}: reset frame must not carry an id")
            reset_count += 1
            reset_since_last_durable = True
            reset_terminal = True
            for problem in _jsonschema_errors(reset_validator, payload):
                _error(errors, f"{label}: reset data invalid: {problem}")
            if payload.get("required") is not True:
                _error(errors, f"{label}: reset must require a fresh snapshot")
            snapshot_url = payload.get("snapshot_url")
            if not reset_template:
                _error(errors, f"{label}: reset has no snapshot_url_template to bind against")
            elif isinstance(snapshot_url, str):
                room_match = re.search(
                    r"/rooms/([a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*)/snapshot$", snapshot_url
                )
                if transcript_room is None:
                    pattern = "^" + reset_template.replace("{room_id}", "[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*") + "$"
                    if not re.match(pattern, snapshot_url):
                        _error(errors, f"{label}: reset snapshot_url {snapshot_url!r} is not bound to a room snapshot")
                    elif room_match is not None:
                        transcript_room = room_match.group(1)
                else:
                    expected_url = reset_template.replace("{room_id}", transcript_room)
                    if snapshot_url != expected_url:
                        _error(
                            errors,
                            f"{label}: reset snapshot_url must be {expected_url!r} for the transcript room",
                        )
            continue

        if event_name not in durable_names:
            _error(errors, f"{label}: unknown event name {event_name!r}")
            continue
        durable_count += 1
        if ordered_keys != ["id", "event", "data"]:
            _error(errors, f"{label}: durable frame fields must be ordered id, event, data")
        frame_seq: int | None = None
        if "id" not in fields:
            _error(errors, f"{label}: durable event {event_name!r} must carry an id")
        else:
            if not re.match(r"^[0-9]+$", fields["id"]):
                _error(errors, f"{label}: id must be a decimal room sequence")
            else:
                frame_seq = int(fields["id"])
                if previous_seq is not None and frame_seq != previous_seq + 1:
                    if not reset_since_last_durable:
                        _error(
                            errors,
                            f"{label}: room sequence gap {previous_seq} -> {frame_seq} requires a reset frame",
                        )
                    elif frame_seq <= previous_seq:
                        _error(
                            errors,
                            f"{label}: room sequence {frame_seq} is not strictly greater than {previous_seq}",
                        )
                previous_seq = frame_seq
        reset_since_last_durable = False
        for problem in _jsonschema_errors(envelope_validator, payload):
            _error(errors, f"{label}: envelope invalid: {problem}")
        if payload.get("event_type") != event_name:
            _error(
                errors,
                f"{label}: event field {event_name!r} does not match envelope event_type "
                f"{payload.get('event_type')!r}",
            )
        if frame_seq is not None and payload.get("room_seq") != frame_seq:
            _error(errors, f"{label}: frame id does not match envelope room_seq")
        room_id = payload.get("room_id")
        if isinstance(room_id, str):
            if transcript_room is None:
                transcript_room = room_id
            elif room_id != transcript_room:
                _error(errors, f"{label}: event room_id {room_id!r} differs from transcript room")
        payload_validator = event_payload_validators[event_name]
        inner = payload.get("payload")
        for problem in _jsonschema_errors(payload_validator, inner):
            _error(errors, f"{label}: {event_name} payload invalid: {problem}")
        binding = entity_bindings.get(event_name)
        if isinstance(binding, dict) and isinstance(inner, dict):
            entity_field = binding.get("entity_id_field")
            if isinstance(entity_field, str) and payload.get("entity_id") != inner.get(entity_field):
                _error(
                    errors,
                    f"{label}: envelope entity_id must equal payload.{entity_field} for {event_name}",
                )
            revision_field = binding.get("revision_field")
            if isinstance(revision_field, str) and payload.get("entity_revision") != inner.get(revision_field):
                _error(
                    errors,
                    f"{label}: envelope entity_revision must equal payload.{revision_field} for {event_name}",
                )

    if durable_count == 0:
        _error(errors, "events.stream.txt: transcript must include at least one durable event frame")
    if heartbeat_count == 0:
        _error(errors, "events.stream.txt: transcript must demonstrate heartbeat framing")
    if reset_count == 0:
        _error(errors, "events.stream.txt: transcript must demonstrate reset behavior")


# ---------------------------------------------------------------------------
# Orchestration and CLI
# ---------------------------------------------------------------------------


def validate_contracts(root: Path) -> tuple[list[str], dict[str, Any]]:
    """Validate every contract artifact under ``root/contracts``."""
    errors: list[str] = []
    summary: dict[str, Any] = {
        "root": str(root),
        "examples": 0,
        "transcript": "absent",
        "baseline": "missing",
    }
    root = Path(os.path.abspath(root))
    contract_root = root / "contracts"
    if _contained_artifact(root, contract_root, "contracts", errors, directory=True) is None:
        return errors, summary

    openapi_doc = load_yaml_file(root, contract_root / "openapi.yaml", errors)
    openapi_major = "1"
    if isinstance(openapi_doc, dict):
        info = openapi_doc.get("info")
        info = info if isinstance(info, dict) else {}
        summary["openapi_version"] = info.get("version")
        version = str(info.get("version", ""))
        if re.match(r"^[0-9]+\.[0-9]+\.[0-9]+$", version):
            openapi_major = version.split(".", 1)[0]
        validate_openapi_structure(openapi_doc, errors)
        validate_examples(contract_root, openapi_doc, errors, summary)
    elif openapi_doc is not None:
        _error(errors, "openapi.yaml: document root must be a mapping")

    events_doc = load_yaml_file(root, contract_root / "events.yaml", errors)
    if isinstance(events_doc, dict):
        validate_events_structure(events_doc, errors, openapi_major)
        summary["events"] = [
            entry.get("name") for entry in (events_doc.get("events") or []) if isinstance(entry, dict)
        ]
        validate_transcript(contract_root, events_doc, errors, summary)
    elif events_doc is not None:
        _error(errors, "events.yaml: document root must be a mapping")

    if isinstance(openapi_doc, dict) and isinstance(events_doc, dict):
        validate_baseline_compatibility(contract_root, openapi_doc, events_doc, errors, summary)

    return errors, summary


def write_baseline(root: Path) -> int:
    errors: list[str] = []
    root = Path(os.path.abspath(root))
    contract_root = root / "contracts"
    if _contained_artifact(root, contract_root, "contracts", errors, directory=True) is None:
        for error in errors:
            sys.stderr.write(f"contract error: {error}\n")
        return 1
    openapi_doc = load_yaml_file(root, contract_root / "openapi.yaml", errors)
    events_doc = load_yaml_file(root, contract_root / "events.yaml", errors)
    if errors or not isinstance(openapi_doc, dict) or not isinstance(events_doc, dict):
        for error in errors:
            sys.stderr.write(f"contract error: {error}\n")
        return 1
    info = openapi_doc.get("info") if isinstance(openapi_doc.get("info"), dict) else {}
    version = str(info.get("version", ""))
    major = version.split(".", 1)[0] if re.match(r"^[0-9]+\.[0-9]+\.[0-9]+$", version) else "1"
    if major != "1":
        errors.append(
            f"openapi.yaml: --write-baseline only freezes the v1 baseline (found v{major})"
        )
    validate_openapi_structure(openapi_doc, errors)
    validate_events_structure(events_doc, errors, major)
    baseline_path = contract_root / BASELINE_FILE
    baseline_output = _contained_artifact(
        root,
        baseline_path,
        f"contracts/{BASELINE_FILE}",
        errors,
        allow_missing=True,
    )
    if baseline_output is not None:
        baseline_path = baseline_output
    if baseline_output is not None and baseline_path.exists():
        # Refreshing an existing baseline is permitted only for compatible,
        # additive v1 evolution; a breaking candidate cannot rewrite its own
        # frozen baseline.
        compatibility_errors: list[str] = []
        validate_baseline_compatibility(
            contract_root, openapi_doc, events_doc, compatibility_errors, {}
        )
        if compatibility_errors:
            for error in compatibility_errors:
                errors.append(
                    f"openapi.yaml: --write-baseline refused because the contract is incompatible "
                    f"with the frozen baseline: {error}"
                )
    if errors:
        for error in errors:
            sys.stderr.write(f"contract error: {error}\n")
        sys.stderr.write(f"baseline not written: {len(errors)} discrepancy(ies)\n")
        return 1
    snapshot = build_baseline_snapshot(openapi_doc, events_doc)
    baseline_path.write_text(json.dumps(snapshot, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(
        f"baseline written: contracts/{BASELINE_FILE} "
        f"(openapi {snapshot['openapi_version']}, {len(snapshot['schemas'])} schemas, "
        f"{len(snapshot['events']['payloads'])} event payloads, digest={snapshot['digest']})"
    )
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Validate TerminalQ contract artifacts.")
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Repository root containing contracts/ (defaults to this script's parent).",
    )
    parser.add_argument(
        "--write-baseline",
        action="store_true",
        help="Write contracts/v1-baseline.json from the current contract (maintainer use).",
    )
    args = parser.parse_args(argv)
    root = Path(os.path.abspath(args.root))
    if args.write_baseline:
        return write_baseline(root)
    errors, summary = validate_contracts(root)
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
        f"transcript={summary.get('transcript', 'absent')} "
        f"baseline={summary.get('baseline', 'missing')}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
