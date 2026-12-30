# TerminalQ Contract Compatibility & Major-Version Policy

This policy defines the enforceable compatibility contract for TerminalQ's room-native REST (`contracts/openapi.yaml`) and Server-Sent Events (`contracts/events.yaml`) interfaces under requirement `R002` (`terminalq-05-qualification:T502`).

Version 1 accepts **backward-compatible additions only**. Any breaking schema, event, authorization, or behavioral change is rejected by `./scripts/check-contract-compat` and requires a new major interface version (for example, `/api/v2` and `terminalq-sse-v2`).

## 1. Frozen v1 Baseline Integrity

* `contracts/v1-baseline.json` freezes the canonical v1 OpenAPI and SSE interface snapshot.
* `contracts/validate.py` pins the reviewed SHA-256 payload digest in `BASELINE_DIGEST`.
* `./scripts/check-contract-compat` fails closed if `contracts/v1-baseline.json` is missing, symlinked, malformed, contains duplicate JSON keys or non-finite numbers, or does not match `BASELINE_DIGEST`.
* Never rewrite `contracts/v1-baseline.json` or `BASELINE_DIGEST` to silence a breaking change.

## 2. Allowed Additive Changes Within v1

A v1 candidate passes `./scripts/check-contract-compat` and records each backward-compatible addition in the structured compatibility report when it introduces only the following changes while preserving every baseline invariant:

| Category | Allowed additive change in v1 | Constraints |
| --- | --- | --- |
| `operation` | New path or HTTP method under `/api/v1/*` | Except for the bounded PRD 11 operations in §3.3, require a unique `operationId`, `security: [{cookieAuth: []}]`, `Cache-Control: no-store`, required `401`/`403`/`500`/`503` RFC 9457 Problem responses, closed schemas (`additionalProperties: false`), no `Set-Cookie`, no redirects or `default` response, no credential-like fields. |
| `schema` | New optional property on an existing schema (or nested object/array item) | Must not be added to `required`, must not alter locked security/error schemas (`Problem`, `ProblemFieldError`, `BootstrapRequest`, `Principal`, `Session`), must set `additionalProperties: false` for object schemas, and must not expose credential-like names. |
| `schema` | New component schema under `components.schemas` | Valid JSON Schema 2020-12, closed objects, no credential-like fields beyond the fixed inputs in §3.3. |
| `parameter` | New optional query or header parameter on an existing operation, or new `components.parameters` entry | Must have `required: false`, non-credential name, and must not use `in: cookie` or `in: path`. |
| `header` | New optional response header on an existing response, or new `components.headers` / `components.responses` entry | Must have `required: false`, must not be `Set-Cookie`, and must not use a credential-like name. |
| `content` | New negotiated media type on an existing request body or 2xx response, or new `components.requestBodies` entry | Must keep every baseline media type intact; forbidden on 4xx/5xx RFC 9457 Problem responses and on responses whose `Content-Type` header is fixed by `const` (such as `text/event-stream`). |
| `event` | New durable SSE event in `contracts/events.yaml` | Valid dotted event name (`^[a-z][a-z0-9]*(\.[a-z0-9]+)+$`), `durable: true`, closed `payload_schema` with required fields and no credential-like names, and a matching `entity_bindings` entry. |
| `event` | New optional property on `event_envelope_schema`, an existing event's `payload_schema`, `heartbeat.data_schema`, or `reset.data_schema` | Must not be added to `required`, must keep objects closed, and must not expose credential-like fields. |
| `version` | Minor or patch bump of `info.version` (for example, `1.0.0` to `1.1.0`) | Must remain strict semver `1.Y.Z` without leading zeros and never decrease below baseline. |

## 3. Breaking Changes Requiring a New Major Version

Any change in the four classes below is rejected with exit code `1` and `requires_major_bump: true`:

### 3.1 Schema Changes (`schema`)

* Removing a component schema or any property (required or optional) from a baseline schema, request body, response, parameter, or header.
* Adding a field to `required` or removing a field from `required`.
* Changing a property's `type`, `format`, `pattern`, `const`, `enum` (adding or removing enum values breaks exhaustive typed clients), numeric/length/item bounds, `additionalProperties`, `unevaluatedProperties`, `readOnly`, `writeOnly`, `deprecated`, or `$ref` target.
* Changing `items`, `allOf`, `oneOf`, `anyOf` branch counts or branch compatibility, `discriminator`, `if`/`then`/`else`, `not`, `patternProperties`, `dependentRequired`, `dependentSchemas`, or unrecognized JSON Schema keywords.
* Omitting `additionalProperties: false` on any object schema, or adding unexpected fields to locked schemas (`Problem`, `ProblemFieldError`, `BootstrapRequest`, `Principal`, `Session`).

### 3.2 Event Changes (`event`)

* Removing a baseline durable event or its `payload_schema`.
* Breaking shape changes to `event_envelope_schema`, any baseline event's `payload_schema`, `heartbeat.data_schema`, or `reset.data_schema`.
* Modifying `entity_bindings` for any baseline event (`entity_id_field`, `revision_field`, or `rule`).
* Modifying SSE interface normatives within v1: `interface`, `media_type`, `endpoint`, `identifier_pattern`, `cursor`, `initial_handshake`, `polling_fallback`, `framing`, `ordering`, `bounded_queues`, `retention`, `heartbeat` controls, or `reset` controls.
* Breaking `roomEventsStream` linkage (`text/event-stream`, `Last-Event-ID`, or SSE interface reference).

### 3.3 Authorization & Security Changes (`authorization`)

* Changing any baseline operation's `security` declaration (for example, dropping `cookieAuth`, adding an anonymous `{}` or bearer alternative, or changing public/protected classification).
* Adding a public operation outside the fixed `PUBLIC_OPERATIONS` list in `validate.py`, adding a second `securitySchemes` entry, or adding a weakening top-level `security` override. The list covers `healthGet`, launcher-only `sessionBootstrap` and six enrolled workspace operations. Only `sessionOptions` is readable while signed in. The signed-out operations are `sessionLogin`, `sessionPasskeyStart`, `sessionPasskeyFinish`, `sessionRecoveryRequest` and `sessionRecoveryComplete`. No public operation accepts a query string for account access.
* Changing `cookieAuth` (`type`, `in`, `name`, or weakening `HttpOnly`, `SameSite=Strict`, `Path=/api/v1` semantics).
* Changing the session cookie contract. Only `200` responses for `sessionBootstrap`, completed `sessionLogin` and verified `sessionPasskeyFinish` can issue it. `sessionLogout` and `sessionChangePassword` expire it. The header is forbidden on every other response and shared component. Recovery revokes prior sessions and requires a fresh sign-in.
* Declaring `in: cookie` parameters or exposing credentials. In addition to the launcher’s `BootstrapRequest.secret`, `PASSWORD_INPUTS` and `PROOF_INPUTS` pin each permitted write-only input to its exact request schema, operation and bounds. Passwords are limited to sign-in, change, setup or recovery, owner management and confirmation for email or passkey changes. Only the completion operations accept email codes, attestation or assertion fields. Public creation options and authentication challenges convey no session authority. Never expose passwords, verification codes or device proofs in responses, events or examples.
* Modifying `events.yaml` `auth` (`scheme`, `cookie`, `scope`, `authorized_only`) or `reset.authorization_change_rule`.

### 3.4 Behavioral Changes (`behavioral`)

* Removing or renaming a baseline `operationId`, path, or HTTP method, or altering normative operation `summary` or `description`.
* Changing loopback `servers` declarations.
* Removing a parameter, adding a `required: true` parameter (inline or referenced), or changing parameter `required`, `style`, `explode`, `allowReserved`, `allowEmptyValue`, or `deprecated`.
* Adding or removing a `requestBody` on a baseline operation, changing `requestBody.required`, or removing a baseline media type.
* Adding or removing HTTP response status codes on a baseline operation, declaring `3xx` redirects, or declaring an unbounded `default` response.
* Removing a response header, adding a `required: true` response header on a baseline response, altering `Cache-Control: no-store`, or changing header `required`/`description`/`schema`/`$ref`.
* Altering RFC 9457 Problem status mappings, allowed machine `code` sets, fixed safe `type`/`title`/`detail` constants, or `errors` requirements on `ValidationProblem` and non-validation variants.
* Adding a non-`application/problem+json` media type to a 4xx/5xx failure response, or adding a media type that conflicts with a fixed `const` `Content-Type` header.
* Removing baseline entries under `components.responses`, `components.requestBodies`, `components.headers`, or `components.parameters`.

## 4. Major-Version Transition Rules (`/api/v2`)

Breaking changes are permitted only under a strictly newer major interface version (`major > baseline_major`, such as `2.0.0`):

1. Set `openapi.yaml` `info.version` to a strict semantic version with a higher major number (for example, `2.0.0`, no leading zeros).
2. Version every OpenAPI path under `/api/v<major>/*` (for example, `/api/v2/health`, `/api/v2/rooms/{room_id}/snapshot`).
3. Update `cookieAuth` and `sessionBootstrap` `Set-Cookie` descriptions to scope `Path=/api/v<major>` cleanly with `HttpOnly, SameSite=Strict`.
4. Update `roomEventsStream` to reference `terminalq-sse-v<major>`.
5. Update `contracts/events.yaml` consistently:
   * `version: <major>`
   * `interface: terminalq-sse-v<major>`
   * `endpoint: /api/v<major>/rooms/{room_id}/events`
   * `polling_fallback.endpoint: /api/v<major>/rooms/{room_id}/snapshot`
   * `reset.snapshot_url_template: /api/v<major>/rooms/{room_id}/snapshot`
   * `reset.data_schema.snapshot_url` pattern anchored to `^/api/v<major>/rooms/.../snapshot$`
6. Preserve `contracts/v1-baseline.json` intact (matching `BASELINE_DIGEST`) so v1 provenance and auditability remain verifiable.
7. Continue satisfying all structural, security, and RFC 9457 error-contract invariants.

## 5. Running the Compatibility Gate

```bash
# Default human-readable check against the repository root
./scripts/check-contract-compat

# Machine-readable JSON report (suitable for CI and evidence pipelines)
./scripts/check-contract-compat --json

# Write a structured JSON compatibility record while checking
./scripts/check-contract-compat --record /tmp/contract-compat-report.json

# Check an alternate checkout or fixture tree
./scripts/check-contract-compat --root /path/to/repo
```

### Exit Codes

| Exit code | Meaning |
| --- | --- |
| `0` | Contract is unchanged vs. v1 baseline, backward-compatibly additive within v1, or a valid new major version. |
| `1` | Breaking v1 change detected (major version required), invalid major-version transition, structural violation, or baseline/record error. |
| `2` | Required Python dependencies missing (invoke through `./scripts/check-contract-compat` so `uv` resolves them). |
