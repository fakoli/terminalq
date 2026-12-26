# Project: TerminalQ Standalone — Event Spine, Security & Contract Hardening

**Depends on PRDs:** terminalq-01-foundation, terminalq-02-rooms, terminalq-03-runtime, terminalq-04-memory-services, terminalq-05-qualification

## Summary

Harden TerminalQ's foundational event spine, SQLite concurrency guarantees, privacy SSE isolation, MSRV 1.85 compilation, runtime retry sanitization, worker directory custody, and live `/api/v1/health` contract conformance before wiring live execution and the Night Wire v2 chat-room UI. This PRD closes audit tickets `TQ-101`, `TQ-102`, `TQ-103` (CI freshness check), `TQ-109`, `TQ-110`, `TQ-111`, `TQ-112`, `TQ-115`, `TQ-119`, `TQ-120`, `TQ-122`, `TQ-123`, `TQ-133`, `TQ-136`, `TQ-137`, and `TQ-138`.

The `/api/v1` and `terminalq-sse-v1` contracts remain strictly additive against `contracts/v1-baseline.json` (`D-C1`). All endpoints under `/api/v1` verify strict `Health`, authenticated `diagnosticsGet` / `modeGet`, and optional `X-Content-Type-Options: nosniff` conformance.

## Problem Statement & Why Now

The post-build deep-dive audit at commit `215bd6a` exposed critical defects hidden behind isolated crate tests:

- `AuthorizedPrivacySseService` is orphaned while synthetic privacy events leak across principals (`TQ-101`).
- `EventStore::decode_event` rejects all five `PRIVACY_DURABLE_EVENT_TYPES` (`TQ-109`), `RunRecoveryStore::decode_replayed_event` omits room and privacy events (`TQ-110`), and deletion redaction mutates payloads into shapes rejected by `#[serde(deny_unknown_fields)]` (`TQ-111`).
- Rust 1.88+ `let`-chains break MSRV 1.85 compilation (`TQ-102`), primary SQLite pools omit `busy_timeout` (`TQ-112`), runtime idempotency clears globally across principals (`TQ-115`), `<validation_retry>` inserts unescaped text outside fences (`TQ-119`), and `/tmp/terminalq-workers` skips symlink and permission verification (`TQ-120`).
- Live `GET /api/v1/health` diverges from `contracts/openapi.yaml` (`TQ-122`), and CI omits `fmt`, `clippy`, embedded web freshness, and real qualification checks (`TQ-103`, `TQ-123`).

Resolving these defects first ensures that downstream runtime wiring (`terminalq-09-runtime-live-wiring`) and the chat-room UI (`terminalq-10-chat-room-ui-v2`) build on a fail-closed, contract-verified spine.

## Target Users & Journeys

- **Local operator launching TerminalQ:** Starts `tq` on `127.0.0.1:7313` under Rust 1.85+ toolchains, observes valid `/api/v1/health` JSON matching OpenAPI strictly, and receives `nosniff` response hygiene headers.
- **Multi-principal privacy owner:** Subscribes to room and privacy SSE streams without observing another principal's events, executes deletion redactions without breaking replay decoding, and never loses idempotency replay protection to another caller.
- **Release maintainer:** Runs CI checks that verify `rustfmt`, `clippy`, MSRV 1.85, embedded web bundle freshness, contract validation, and real qualification manifests without fabricated pass stubs.

## Goals

- Enforce principal-scoped isolation on privacy SSE delivery and runtime idempotency tables so zero cross-principal leakage or cache wipes occur.
- Restore complete durable event decoding and deletion-safe replay across `EventStore`, `RunRecoveryStore`, and SQLite transaction helpers with bounded `busy_timeout` concurrency.
- Align runtime `GET /api/v1/health`, authenticated `GET /api/v1/diagnostics`, authenticated `GET /api/v1/mode`, and `X-Content-Type-Options: nosniff` strictly to the additive `/api/v1` contract.
- Prevent prompt-injection escapes inside `<validation_retry>`, enforce symlink-safe `0700` worker directories, and restore MSRV 1.85 compilation.
- Validate formatting, linting, embedded web bundle freshness, contract compatibility, and qualification manifests automatically in CI.

## Non-Goals

- Wiring live LLM execution pipelines, market adapters, or portfolio ingestion into `tq start` (owned by `terminalq-09-runtime-live-wiring`).
- Implementing the Night Wire v2 chat-room UI, collapsed specialist threads, or embedded web bundle rebuild (owned by `terminalq-10-chat-room-ui-v2`).
- Breaking `contracts/v1-baseline.json` or introducing `/api/v2`.
- Adding third-party hosted telemetry or pay-per-token API calls.

## Success Metrics & KPIs

- `0` cross-principal privacy SSE events delivered in multi-principal authorization tests.
- `0` dropped `ROOM_DURABLE_EVENT_TYPES` or `PRIVACY_DURABLE_EVENT_TYPES` across live decode, restart recovery, and post-deletion replay.
- `0` Rust 1.88+ `let`-chain syntax errors under MSRV 1.85 checks.
- `100%` schema conformance of live `GET /api/v1/health`, `/api/v1/diagnostics`, and `/api/v1/mode` responses against `contracts/openapi.yaml`.
- `0` CI gate stubs using fabricated manifests in `.github/workflows/ci.yml`.

## Requirements

- R001: Remove all Rust 1.88+ `let`-chains so the entire workspace compiles cleanly under MSRV 1.85 (`TQ-102`).
- R002: Enforce principal-scoped authorization on privacy SSE subscriptions (`AuthorizedPrivacySseService`) and eliminate global `guard.clear()` wipes on runtime idempotency state (`TQ-101`, `TQ-115`).
- R003: Accept all `PRIVACY_DURABLE_EVENT_TYPES` and `ROOM_DURABLE_EVENT_TYPES` in `EventStore::decode_event` and `RunRecoveryStore::decode_replayed_event`, and preserve `#[serde(deny_unknown_fields)]` compatibility after deletion/backup redaction (`TQ-109`, `TQ-110`, `TQ-111`).
- R004: Configure explicit SQLite `busy_timeout` on primary pools, replace fragile `BEGIN`/`ROLLBACK`/`BEGIN IMMEDIATE` sequences with direct `BEGIN IMMEDIATE`, and reconcile `revocation_epoch` defaults (`TQ-112`, `TQ-138`).
- R005: Fence and budget `<validation_retry>` feedback inside `<untrusted_evidence>` delimiters and harden worker workdir creation with private `0700` permissions, owner checks, and symlink refusal (`TQ-119`, `TQ-120`).
- R006: Align live `GET /api/v1/health` (`status: ok | degraded | unconfigured`), authenticated `GET /api/v1/diagnostics`, authenticated `GET /api/v1/mode`, and `X-Content-Type-Options: nosniff` strictly to `contracts/openapi.yaml`, enforcing request body limits and strict JSON decoding (`TQ-122`, `TQ-133`, `D002`, `D003`).
- R007: Add a dedicated MSRV `1.85` CI check alongside stable Rust `rustfmt`/`clippy`/tests, fail closed on `git diff --exit-code crates/terminalq-api/assets/web/` after `npm --prefix apps/web run build`, enforce real qualification manifest checks, CLI lock safety, and documentation parity (`TQ-103`, `TQ-123`, `TQ-133`, `TQ-136`, `TQ-137`, `D001`, `D004`).

## Architecture & Technical Constraints

- Keep Rust edition 2024, MSRV 1.85, `#![forbid(unsafe_code)]`, and IPv4 loopback `127.0.0.1` binding across all crates.
- Do not modify `contracts/v1-baseline.json`, `BASELINE_DIGEST`, or `docs/provenance/`.
- Preserve `application/problem+json` RFC 9457 error contracts (HTTP `400` validation, never `422`) and `Cache-Control: no-store` on all `/api/v1` responses.
- Coordinate any shared `crates/terminalq-api/src/server.rs` changes ahead of `terminalq-09-runtime-live-wiring`.

## Edge Cases & Failure Modes

- Concurrent SQLite writers during startup migration, idempotency pruning, or deletion redaction must retry cleanly within `busy_timeout` without dropping events or corrupting replay JSON.
- Worker root directory replaced by a symlink or owned by another UID must fail closed before spawning any subprocess.
- Model-controlled `<validation_retry>` strings containing closing delimiter tags must be escaped inside `<untrusted_evidence>` and truncated to budget.
- Unauthenticated calls to `/api/v1/diagnostics` or `/api/v1/mode` must return HTTP `401 UnauthorizedProblem`, while `/api/v1/health` remains unauthenticated and free of private data.
- Replayed deletion tombstones must decode cleanly without triggering `SequenceGap` resets.

## Acceptance Criteria

- When two authenticated principals subscribe to privacy SSE streams, then neither principal receives events belonging to the other (`TQ-101`).
- When a room or privacy durable event is committed, redacted, and replayed after restart, then both `EventStore` and `RunRecoveryStore` decode every event without errors or schema violations (`TQ-109`, `TQ-110`, `TQ-111`).
- When runtime idempotency reaches capacity for principal A, then principal B's recorded idempotency keys remain intact (`TQ-115`).
- When live `GET /api/v1/health`, `/api/v1/diagnostics`, and `/api/v1/mode` respond, then payloads conform strictly to `contracts/openapi.yaml` and include `X-Content-Type-Options: nosniff` (`TQ-122`).
- When CI executes on a candidate branch, then `fmt`, `clippy`, contract gates, web bundle freshness, and real qualification manifests all fail closed on drift (`TQ-103`, `TQ-123`).

## Risks

- Aligning `Health.status` (`ok | degraded | unconfigured`) with existing `tq diagnose` callers requires updating CLI expectations in lockstep to verify `status == "ok"`, `mode`, and `instance_id` (`D002`, `TQ-138`).
- Enforcing `0700` checks on existing shared temp directories requires creating an operator-scoped runtime subdirectory rather than altering `/tmp` itself (`TQ-120`, `TQ-133`).
- Tightening `#[serde(deny_unknown_fields)]` redaction placeholders must remain backward-compatible with already-persisted local SQLite rows.

## Rollout, Observability & Rollback

- Land fixes behind existing unit/integration tests and CI gates without schema-breaking migrations.
- Surface SQLite busy-wait retries, privacy SSE auth denials, worker-dir custody rejections, and health schema mismatches via structured redacted diagnostics (`request_id`, `room_id`, safe codes only).
- Roll back by reverting individual scoped task commits; no destructive data migration is required.

## Decisions

- D001: **Dedicated MSRV 1.85 CI job alongside stable Rust:** Add a dedicated MSRV `1.85` `cargo check --locked --workspace --all-targets` job alongside the existing stable Rust test, `clippy`, and `rustfmt` job in `.github/workflows/ci.yml`.
- D002: **Standardized `Health.status` vocabulary:** Standardize `Health.status` strictly on `ok | degraded | unconfigured` and update `tq diagnose` to verify `status == "ok"` (with matching `mode` and `instance_id`), keeping `startup_stage == "ready"` strictly for HTML shell status injection.
- D003: **Cookie-authenticated diagnostics and mode routes:** Keep `GET /api/v1/diagnostics` and `GET /api/v1/mode` strictly cookie-authenticated (`401 UnauthorizedProblem` when unauthenticated), and have `tq diagnose` probe unauthenticated `GET /api/v1/health` (`mode`, `instance_id`, `status`) plus local disk state.
- D004: **Embedded web bundle freshness via CI rebuild diff:** Run `npm --prefix apps/web run build` in CI and fail closed on `git diff --exit-code crates/terminalq-api/assets/web/`.

## Features

### F001: Privacy SSE isolation & idempotency safety

Enforce principal-scoped SSE delivery and per-principal idempotency retention without global cache wipes.

**Requirements:** R002

### F002: Complete durable event spine, deletion-safe replay & SQLite concurrency

Accept all room and privacy events during decode/recovery, preserve schema validity across redactions, and configure safe SQLite locking.

**Requirements:** R003, R004

### F003: Runtime prompt fencing, worker custody & MSRV 1.85 hygiene

Prevent prompt-injection escapes in retries, harden worker workdirs, and remove Rust 1.88+ `let`-chains.

**Requirements:** R001, R005

### F004: Live health/diagnostics contract alignment, CI gates & docs parity

Match runtime `/health`, `/diagnostics`, `/mode`, `nosniff`, strict JSON limits, CLI locking, and CI checks to `/api/v1` contracts.

**Requirements:** R006, R007

## Tasks

### T801: Enforce principal-scoped privacy SSE delivery and idempotency retention

**Feature:** F001
**Priority:** critical
**Type:** bugfix
**Likely files:** crates/terminalq-api/src/services_disclosure_routes.rs, crates/terminalq-api/src/runtime_routes.rs, crates/terminalq-api/src/runtime_approval_routes.rs, crates/terminalq-api/tests/privacy_sse_isolation_tdd.rs

Wire `AuthorizedPrivacySseService` to filter privacy SSE streams by authenticated principal and replace global `guard.clear()` idempotency wipes with bounded per-principal eviction (`TQ-101`, `TQ-115`).

**Acceptance criteria:**

- When principal A and principal B open privacy SSE streams simultaneously, then each principal receives only their own authorized events.
- When idempotency storage reaches its configured bound for principal A, then principal B's in-flight and recent keys remain preserved and conflicting reuse still returns HTTP `409`.

**Verification:**

- `cargo test --locked -p terminalq-api --test privacy_sse_isolation_tdd` (covers 1, 2)

### T802: Decode room and privacy durable events with deletion-safe replay

**Feature:** F002
**Priority:** critical
**Type:** bugfix
**Likely files:** crates/terminalq-store/src/events.rs, crates/terminalq-store/src/run_recovery.rs, crates/terminalq-store/src/deletion_journal.rs, crates/terminalq-store/tests/event_replay_privacy_tdd.rs

Extend `EventStore::decode_event` and `RunRecoveryStore::decode_replayed_event` to cover all room and privacy durable events and keep redaction markers strictly compliant with `#[serde(deny_unknown_fields)]` (`TQ-109`, `TQ-110`, `TQ-111`).

**Acceptance criteria:**

- When all 5 `PRIVACY_DURABLE_EVENT_TYPES` and all `ROOM_DURABLE_EVENT_TYPES` are persisted and replayed, then neither `EventStore` nor `RunRecoveryStore` drops frames or emits false `SequenceGap` resets.
- When deletion or backup redaction rewrites `durable_events.payload_json`, then strict `#[serde(deny_unknown_fields)]` deserialization succeeds with redacted placeholders intact.

**Verification:**

- `cargo test --locked -p terminalq-store --test event_replay_privacy_tdd` (covers 1, 2)

### T803: Add SQLite busy timeouts, safe BEGIN IMMEDIATE and epoch defaults

**Feature:** F002
**Priority:** high
**Type:** bugfix
**Likely files:** crates/terminalq-store/src/startup.rs, crates/terminalq-store/src/tx.rs, crates/terminalq-store/src/service_bindings.rs, crates/terminalq-store/tests/sqlite_concurrency_tdd.rs

Configure `busy_timeout(Duration::from_secs(5))` on primary SQLite pools, replace fragile `BEGIN`/`ROLLBACK`/`BEGIN IMMEDIATE` sequences with direct `BEGIN IMMEDIATE`, and unify `revocation_epoch` defaults (`TQ-112`, `TQ-138`).

**Acceptance criteria:**

- When concurrent writers execute transactions against the same SQLite database, then transactions wait within `busy_timeout` instead of failing immediately with `database is locked`.
- When a new service binding is inserted or revoked, then `revocation_epoch` follows one consistent initial value across store and API checks.

**Verification:**

- `cargo test --locked -p terminalq-store --test sqlite_concurrency_tdd` (covers 1, 2)

### T804: Remove Rust 1.88+ let-chains in `terminalq-api` for MSRV 1.85

**Feature:** F003
**Priority:** critical
**Type:** bugfix
**Likely files:** crates/terminalq-api/src/routes.rs, crates/terminalq-api/src/rooms_messages.rs

Refactor Rust 1.88+ `let`-chain sites inside `terminalq-api` to standard nested `if let` / `match` forms compatible with MSRV 1.85 (`TQ-102`).

**Acceptance criteria:**

- When `terminalq-api` compiles under Rust 1.85 edition 2024 rules, then zero `let_chains` unstable/version errors remain in production or test code.
- When `terminalq-api` unit tests run after refactoring, then control-flow and error-path behavior match prior semantics with zero regressions.

**Verification:**

- `cargo test --locked -p terminalq-api --lib` (covers 1, 2)

### T808: Remove Rust 1.88+ let-chains in `terminalq-runtime` and `terminalq-live` for MSRV 1.85

**Feature:** F003
**Priority:** critical
**Type:** bugfix
**Likely files:** crates/terminalq-runtime/src/lib.rs, crates/terminalq-live/src/lib.rs

Refactor Rust 1.88+ `let`-chain sites inside `terminalq-runtime` and `terminalq-live` to standard nested `if let` / `match` forms compatible with MSRV 1.85 (`TQ-102`).

**Acceptance criteria:**

- When `terminalq-runtime` and `terminalq-live` compile under Rust 1.85 edition 2024 rules, then zero `let_chains` unstable/version errors remain in production or test code.
- When unit tests run in both crates after refactoring, then control-flow and error-path behavior match prior semantics with zero regressions.

**Verification:**

- `cargo test --locked -p terminalq-runtime --lib` (covers 1, 2)
- `cargo test --locked -p terminalq-live --lib` (covers 1, 2)

### T805: Fence validation retries and harden worker directory custody

**Feature:** F003
**Priority:** high
**Type:** bugfix
**Likely files:** crates/terminalq-runtime/src/prompt_builder.rs, crates/terminalq-runtime/src/worker_isolation.rs, crates/terminalq-runtime/tests/security_hardening_tdd.rs

Escape and budget `<validation_retry>` feedback inside `<untrusted_evidence>` fences, harden worker root creation with private `0700` checks and symlink refusal, and improve token estimation bounds (`TQ-119`, `TQ-120`, `TQ-136`).

**Acceptance criteria:**

- When model feedback contains closing fence tags or exceeds retry budget, then the prompt escapes delimiters and truncates feedback inside `<untrusted_evidence>`.
- When the worker root directory is a symlink, group/world-writable, or owned by another user, then worker spawn fails closed with a safe error before launching subprocesses.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test security_hardening_tdd` (covers 1, 2)

### T806: Align Health, Diagnostics, Mode endpoints, nosniff and CLI lock hygiene

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-api/src/health.rs, crates/terminalq-api/src/server.rs, crates/terminalq-api/src/policy_guard.rs, crates/terminalq-cli/src/privacy_admin.rs, crates/terminalq-cli/src/diagnose.rs, crates/terminalq-api/tests/health_contract_tdd.rs

Emit contract-conforming `Health` JSON (`status: ok | degraded | unconfigured`, `schema_version`, optional `instance_id`/`domain_model_version`/`synthetic_isolated`/`store_configured`), update `tq diagnose` to verify `status == "ok"` with matching `mode` and `instance_id` plus local disk state, authenticate `/api/v1/diagnostics` and `/api/v1/mode`, emit `X-Content-Type-Options: nosniff`, add `DefaultBodyLimit`, and keep `privacy_admin.rs` lock/chmod scoped strictly to managed directories (`TQ-122`, `TQ-133`, `TQ-138`, `D002`, `D003`).

**Acceptance criteria:**

- When `GET /api/v1/health`, `/api/v1/diagnostics`, and `/api/v1/mode` are called, then responses satisfy `contracts/openapi.yaml` strictly with `Health.status` in `ok | degraded | unconfigured`, emit `X-Content-Type-Options: nosniff` and `Cache-Control: no-store`, and `tq diagnose` validates `status == "ok"`, `mode`, and `instance_id` against unauthenticated `/api/v1/health`.
- When unauthenticated callers request `/api/v1/diagnostics` or `/api/v1/mode`, then HTTP `401 UnauthorizedProblem` is returned, and `privacy_admin.rs` never calls `chmod 0700` on user parent directories.

**Verification:**

- `cargo test --locked -p terminalq-api --test health_contract_tdd` (covers 1, 2)

### T807: Harden CI MSRV 1.85, fmt/clippy, embedded web diff and qualification manifest checks

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** .github/workflows/ci.yml, crates/terminalq-qualification/src/isolation.rs, crates/terminalq-qualification/tests/ci_manifest_guard_tdd.rs

Add a dedicated MSRV `1.85` `cargo check --locked --workspace --all-targets` job alongside the stable Rust `fmt`/`clippy`/tests job, run `npm --prefix apps/web run build` with `git diff --exit-code crates/terminalq-api/assets/web/`, and enforce real non-fabricated qualification manifest verification in CI (`TQ-103`, `TQ-123`, `D001`, `D004`).

**Acceptance criteria:**

- When CI runs on a branch with MSRV `1.85` syntax drift, formatting drift, clippy warnings, or stale `crates/terminalq-api/assets/web/`, then the corresponding CI job exits non-zero.
- When a qualification manifest omits required provenance fields or injects a fabricated stub result, then the manifest guard test rejects it fail-closed.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test ci_manifest_guard_tdd` (covers 1, 2)

### T809: Align CLI, health and allowed-origin documentation with v1 contracts

**Feature:** F004
**Priority:** medium
**Type:** feature
**Likely files:** docs/live-verification.md, docs/contract-decisions.md, scripts/verify-design-provenance

Update stale CLI, `/api/v1/health`, `/api/v1/diagnostics`, `tq diagnose`, and `--allowed-origin` documentation to match current runtime behavior and synthetic `127.0.0.1` / `example.test` hygiene without altering `docs/provenance/` (`TQ-136`, `TQ-137`).

**Acceptance criteria:**

- When documentation references `/api/v1/health`, `/api/v1/diagnostics`, `tq diagnose`, and `--allowed-origin`, then descriptions match current cookie-auth and `status: ok | degraded | unconfigured` runtime behavior with zero private hostnames or `localhost` URLs.
- When `./scripts/verify-design-provenance` runs, then every read-only `docs/provenance/` checksum remains unchanged and verified.

**Verification:**

- `./scripts/verify-design-provenance` (covers 1, 2)
