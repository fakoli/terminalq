# TQ-122: OpenAPI Contract Drift on `GET /api/v1/health`, Undocumented `/api/v1/{diagnostics,mode}`, and Missing `nosniff` Declaration

- **Severity:** `High`
- **Category:** `Contract Drift`
- **Status:** `Open`
- **Area:** `contracts`, `crates/terminalq-api`, `crates/terminalq-qualification`
- **Discovered By:** `Contracts, CI, MSRV & Docs Auditor` (`ca6ba5a9-de5c-43ba-a2d1-43a385eb3a95`)
- **Related:** `contracts/openapi.yaml`, `contracts/examples/health.json`, `AGENTS.md` contract-first rule

## 1. Bottom Line

The live `GET /api/v1/health` JSON payload emitted by `terminalq-api` **does not conform** to the `Health` schema (`additionalProperties: false`) in `contracts/openapi.yaml`: status enums, field names, and `remediation` type all disagree. In addition, `/api/v1/diagnostics` and `/api/v1/mode` are mounted under `/api/v1/` with zero OpenAPI definitions, `contracts/examples/health.json` still lists `schema_version: 3` (actual is `6`), and `X-Content-Type-Options: nosniff` is emitted on every response without being declared in `contracts/openapi.yaml`.

*(Note: all 82 OpenAPI operations and all 26 `contracts/events.yaml` event names are otherwise present in Rust source.)*

## 2. Verified Evidence

Live response from `GET /api/v1/health` (`crates/terminalq-api/src/health.rs:15-18, 38-48`, `server.rs:841-904`):
- Emits: `status: "ready" | "unconfigured"`, `instance_id`, `application_version`, `domain_model_version`, `store_configured`, `synthetic_isolated`, `remediation: string | null`.
- OpenAPI `Health` schema & `contracts/examples/health.json:1-11` require: `status: "ok" | "degraded" | "unconfigured"`, `app_version`, `startup_stage`, `synthetic`, `live_configured`, `remediation: string[]`, `generated_at` (with `additionalProperties: false`).
- `crates/terminalq-qualification/src/isolation.rs:1762` directly asserts the undocumented `health_json["synthetic_isolated"] == true`.
- `crates/terminalq-api/src/server.rs:972-973` mounts undocumented `/api/v1/diagnostics` and `/api/v1/mode`.
- `crates/terminalq-store/src/lib.rs:40` is `STORE_SCHEMA_VERSION = 6`, while `contracts/examples/health.json:5` pins `"schema_version": 3`.
- `crates/terminalq-api/src/policy_guard.rs:443` emits `X-Content-Type-Options: nosniff` on API responses, omitted from `contracts/openapi.yaml`.

## 3. Root Cause & Impact

`health.rs` and `contracts/openapi.yaml` evolved independently without a runtime-response-vs-OpenAPI schema test. Clients generated from `apps/web/src/api/schema.d.ts` cannot parse live `/api/v1/health` payloads strictly.

## 4. Where to Adjust Code

- Decide canonical v1 shape preserving `contracts/v1-baseline.json` compatibility:
  - `crates/terminalq-api/src/health.rs` (`HealthStatus`, `HealthReport`) & `server.rs` (`HealthEnvelope`) -> align serialized fields with `contracts/openapi.yaml` (keeping any additive fields documented in OpenAPI).
  - `crates/terminalq-qualification/src/isolation.rs:1762` -> align field name if renamed/standardized.
  - `contracts/openapi.yaml` -> additively document `/api/v1/diagnostics`, `/api/v1/mode`, and `X-Content-Type-Options: nosniff`.
  - `contracts/examples/health.json:5` -> update `schema_version` once reconciled with `STORE_SCHEMA_VERSION = 6`.
  - Regenerate browser types (`npm --prefix apps/web run generate:types`).

## 5. Acceptance Criteria & Verification

- [ ] Add an API test validating live `GET /api/v1/health` JSON strictly against the `Health` schema in `contracts/openapi.yaml` (no undeclared fields, matching enums/types).
- [ ] `./scripts/validate-contracts`, `./scripts/check-contract-compat`, `./scripts/check-traceability`, and `npm --prefix apps/web run check:types` all pass.
