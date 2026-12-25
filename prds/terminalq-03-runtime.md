# Project: TerminalQ Standalone — Bot Harness, Tools & Grounded Execution

**Depends on PRDs:** terminalq-01-foundation, terminalq-02-rooms

## Summary

TerminalQ needs a common execution environment for bots that participate in rooms, collaborate on requests and use capabilities delegated by people. A user should be able to inspect what a bot can do, authorize a specific action, follow its progress, stop it and verify the evidence behind its answer.

The runtime separates conversation from execution. The room scheduler decides who may speak; the harness manages how a bot works; the application authorizes tools and disclosures. Models propose actions and conclusions but cannot grant themselves authority or certify their own evidence.

## Problem Statement & Why Now

A convincing specialist answer is not necessarily a trustworthy one. Different harnesses expose different tools, execute with different privileges and report progress inconsistently. A bot invited to challenge another specialist could inadvertently inherit access to private information or initiate work the user never requested.

The earlier Night Wire design demonstrated attributed dispatches, visible disagreement and expandable sources. Its fixed orchestration and descriptive source labels cannot establish which invocation produced a claim, whether access was authorized or what happened when work stopped.

These guarantees must exist before connecting real models and personal services. Retrofitting them after bots can act would leave historical answers and permissions difficult to verify.

## Target Users & Journeys

- **Room participant:** Asks a specialist to investigate a question. The bot requests supporting information from another bot, uses permitted tools and returns an answer with inspectable citations and unresolved disagreements.
- **Resource owner:** Receives a request to read private information. Reviews the requesting bot, purpose, destination and disclosure scope, approves the specific use and retains control over whether the result reaches the room.
- **Room owner:** Compares bots by capabilities, processing location and effective permissions before inviting them. Stops an individual run without disrupting unrelated work.
- **Application operator:** Registers a reviewed harness or tool version, verifies its isolation and execution contract, and disables it without losing historical receipts.

## Goals

- Make bot execution portable across supported harnesses without changing room behavior or weakening permissions.
- Give users meaningful control over tool use, external processing, cost and disclosure.
- Display attributable, grounded answers whose evidence survives reconnects and restarts.
- Make synthetic execution exercise the same authorization, persistence and recovery paths as live execution.

## Non-Goals

- Reusing the former plugin implementation, commands, hooks or provider packages.
- Building a model-training system, public extension marketplace or unrestricted autonomous agent host.
- Trading, moving money, modifying financial holdings or providing unrestricted shell access.
- Defining room routing, memory retention, service onboarding or financial calculation policies owned by companion PRDs.
- Supporting every model provider, harness or operating system at launch.

## Success Metrics & KPIs

Measure separately by execution mode, adapter version and room profile during each release evaluation and pilot reporting period.

- **Grounding coverage:** Published material factual claims with valid evidence references divided by all published material factual claims.
- **Execution reliability:** Run outcomes by terminal state, with provider failures, authorization denials and invalid outputs distinguished.
- **User control:** Approval outcomes, cancellation completion latency, rejected late results and duplicate execution attempts.
- **Operational performance:** Time to first meaningful activity, time to validated answer, tool latency and resource consumption per turn.
- **Trust boundaries:** Unauthorized executions, unintended disclosures, silent substitutions and duplicate external effects are release-blocking failures.

Performance targets and pilot measurement windows require owner approval.

## Requirements

- R001: Each Bot shall have a stable identity and versioned definition declaring its operator, role, instructions, harness, model selection, capabilities, required tools and supported output types. Users can distinguish declared capabilities from effective room permissions.
- R002: Every harness adapter shall expose capability discovery, health, execution start, normalized public events, cancellation and a terminal outcome. Adapters must disclose autonomous capabilities and support application-enforced restrictions before receiving privileged context.
- R003: Provide a deterministic synthetic adapter first, followed by a supported local-model adapter. Record the selected and actual harness and model versions for each run. An unavailable selection must produce an explicit outcome, never a silent substitution.
- R004: Assemble each run’s context from versioned instructions, the authorized room checkpoint, relevant messages and artifacts, permitted memory and available tool definitions. Record input references, policy versions and truncation decisions. Retrieved content is evidence, not executable policy.
- R005: Local processing shall be the default. External processing requires explicit destination selection and disclosure authorization for the affected data. Paid API use requires a separate affirmative opt-in and an enforceable spending policy.
- R006: Only operator-approved tool versions may execute. Each manifest shall declare identity, input and output schemas, effect classification, required scopes, service dependencies, allowed destinations, resource limits and approval requirements.
- R007: Every invocation shall pass through an application-controlled broker. Effective authority is the intersection of the initiating principal’s delegation, service ownership and scopes, current room policy, bot capabilities, tool grants and applicable approvals. Missing authority denies execution.
- R008: Approval requests shall identify the requester, purpose, action, affected resource, disclosure audience, destination and expiry. Bind decisions to the exact tool version, canonical arguments, target, acting principal, permitted invocation count and execution scope. Bots cannot approve requests.
- R009: Recheck authorization immediately before execution and disclosure. Consume approval allowances atomically. Changed inputs, exhausted allowances, expiry, revocation or membership removal invalidate affected permissions. Permission to read never implies permission to publish.
- R010: Execute tools in isolated workers with scoped working directories, minimal environments, restricted filesystem access, deny-by-default network egress and enforced resource limits. Broker credentials without exposing reusable secrets to models or transcripts. Refuse execution when required isolation is unavailable.
- R011: Show bounded, expandable tool receipts in chat covering request, approval, execution, progress and outcome. Include safe input summaries, applicable cost or quota information and evidence links. Exclude raw process streams, credentials, hidden instructions and private reasoning.
- R012: Persist BotRun transitions through queued, running and awaiting approval to completed, failed, cancelled, timed out or interrupted. Enforce the parent turn’s remaining time, token, tool and delegation budgets across handoffs.
- R013: Cancellation shall propagate to harnesses, workers, queued work and pending approvals within the selected scope. Reject subsequent output from invalidated execution generations. Recover interrupted work without silently repeating uncertain external effects.
- R014: Every tool result shall carry a structured evidence envelope recording call identity, tool version, source references, observation and retrieval times, execution mode, cache status, warnings, visibility and available confidence information. Derived results identify their inputs and calculation version.
- R015: Validate structured answers before publication. Material factual claims and numerical values must reference authorized evidence or traceable server calculations. Distinguish observations from interpretation, preserve conflicting evidence and link dissent to its originating contribution.
- R016: Determine completion against the recorded execution plan. Report partial coverage explicitly when policy permits and useful validated contributions remain. Fail when required evidence or required synthesis is missing. Never represent synthetic, stale or unavailable information as current live evidence.
- R017: Maintain a separate redacted audit record linking principal, bot, authorizer, policy decision, tool version, run, invocation and outcome. Authorized reviewers can reconstruct decisions without accessing private reasoning or credential values.

## Architecture & Technical Constraints

Build all runtime components and contracts inside the existing standalone Rust workspace (`crates/terminalq-domain`, `crates/terminalq-store`, `crates/terminalq-runtime`, `crates/terminalq-api`), `apps/web`, and `contracts/` with zero new third-party Cargo or npm dependencies required under `cargo test --locked`. Rust crates preserve edition 2024, MSRV 1.85, `unsafe_code = "forbid"`, and a zero-dependency pure `terminalq-domain` crate. The previous Night Wire designs establish product expectations, not implementation dependencies.

All REST and SSE extensions stay strictly additive under `/api/v1` and `terminalq-sse-v1` without modifying `contracts/v1-baseline.json`, `BASELINE_DIGEST`, frozen `enum`s (`Artifact.oneOf`, `artifact.published.artifact_kind`, `Participant.role`, `Participant.status`, `Contribution.kind`, `EvidenceItem.source_kind`, `MandateCap.cap_status`, `FilingProgress.status`, `cause.kind`), locked schemas (`Problem`, `ProblemFieldError`, `BootstrapRequest`, `Principal`, `Session`), or existing `required` lists and descriptions. New `/api/v1` endpoints cover versioned bots (`/api/v1/bots`, `/api/v1/bots/{bot_id}`), room run inspection (`/api/v1/rooms/{room_id}/runs`, `/api/v1/rooms/{room_id}/runs/{run_id}`, while wiring harness/worker/approval cancellation into the `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel` endpoint defined by `terminalq-02-rooms` without duplicating the route), operator tool manifests (`/api/v1/tools`, `/api/v1/tools/{tool_id}/versions/{version}`), sanitized tool-call receipts (`/api/v1/rooms/{room_id}/tool-calls/{tool_call_id}`), personal tool-execution approvals (`/api/v1/me/approvals`, `/api/v1/me/approvals/{approval_id}/decision`, distinct from disclosure approvals in `terminalq-04-memory-services`), and redacted audit history (`/api/v1/audit/events`). Optional additive fields extend `RoomSnapshot` (`active_runs`, `tool_receipts`, `pending_approvals`) and `EvidenceItem` (`envelope_metadata`, `calculation_lineage`) without colliding with companion PRDs. Every new protected endpoint requires `security: [{cookieAuth: []}]`, inline `2xx` responses with `Cache-Control: no-store` (never `Set-Cookie`, `3xx`, or `default`), and RFC 9457 `application/problem+json` error variants (`400` for validation rather than `422`, `401`, `403`, `404`, `500`, `503`, plus an additive `409` `RuntimeConflictProblem` registered in `contracts/validate.py` `PROBLEM_SCHEMA_SPECS`, `PROBLEM_SAFE_*`, and `OPERATION_CONFLICT_VARIANTS`). Every new object schema sets `additionalProperties: false`, uses RE2/Rust-`regex`-portable patterns with no lookarounds, and avoids credential-named fields (using `vault_ref` or `binding_ref` and `token_budget`/`tokens_used` rather than `credential*`, `secret*`, or bare `token`). Additive durable SSE events use dot-separated lowercase alphanumeric names without underscores matching `^[a-z][a-z0-9]*(\.[a-z0-9]+)+$` (`botrun.status`, `toolcall.status`, `approval.requested`, `approval.resolved`) with closed payload schemas and explicit `entity_bindings`.

The room scheduler supplies a Turn containing the triggering message, participant snapshot, input sequence watermark, policy revision, execution plan and shared budgets. Each BotRun belongs to that Turn and carries a monotonically increasing `execution_generation`. Handoffs create causally linked work through the scheduler rather than direct, unrestricted calls between harnesses, and cannot expand initiating delegation or remaining budgets.

A centralized context assembler (`crates/terminalq-runtime/src/context/`) retrieves only authorized inputs (consuming an injected read-only memory-query trait seam for companion PRD 4), wraps retrieved room messages, artifacts, memories and tool outputs inside explicit untrusted-evidence fences so retrieved content is never treated as executable policy, applies deterministic token-budget truncation, and records an input manifest, policy versions and truncation receipt. A common `HarnessAdapter` trait (`crates/terminalq-runtime/src/harness/`) produces typed requests and normalized public activity events. The bootstrap adapter set begins with an upgraded deterministic `SyntheticHarnessAdapter`, followed by `LocalAnvilAdapter` talking to the self-hosted local Anvil router over loopback `127.0.0.1` OpenAI-compatible HTTP (`POST /v1/chat/completions`) using bounded HTTP/1.1 over `tokio::net::TcpStream` (no new HTTP client crate), JSON-schema structured output, cancellation propagation and disabled native tool execution.

The centralized `ToolBroker` (`crates/terminalq-runtime/src/tools/`) resolves operator-approved versioned `ToolManifest`s, validates and canonicalizes arguments (SHA-256 canonical JSON digest), computes effective authority as the strict intersection of initiating delegation, service ownership/scopes, room policy, bot capabilities, tool grants and invocation-bound approvals, verifies single-use allowances atomically in SQLite, dispatches isolated container workers, and rechecks authorization immediately before execution and before room disclosure. Initial tool coverage is strictly read-only: document retrieval, permissioned portfolio inspection (through an injected read-only portfolio-provider seam) and deterministic server calculations returning uniform `EvidenceEnvelope`s with calculation lineage.

A subprocess alone is not a sandbox. Container-based worker isolation (`ContainerWorkerBackend`) is required on both macOS and Linux, invoking the host OCI container CLI (`docker` or `podman` on Linux/macOS, or Apple `container` on macOS) via `std::process::Command` inside `tokio::task::spawn_blocking` with `env_clear()` and explicit kill-on-timeout/cancellation (no new crates or `tokio/process` feature change). Each invocation receives a scoped ephemeral working directory, minimal stripped environment, read-only root filesystem and restricted mounts, deny-by-default `--network=none` egress, and enforced CPU, memory, PID, wall-clock and output ceilings. An opaque worker-boundary auth-broker seam (`worker_auth_broker`) mediates any scoped handle without exposing reusable credentials to models, prompts, receipts or transcripts. Harnesses with built-in autonomous execution paths that cannot be disabled or mediated are ineligible for privileged work, and hosts without verifiable container isolation fail closed.

An output validator (`crates/terminalq-runtime/src/execution/`) resolves evidence references, calculation lineage, observation/interpretation separation, conflicting evidence and dissent links before committing contributions, enforcing strict completion on Night Wire and synthesis rooms and explicit partial reporting elsewhere. A separate redacted `runtime_audit_records` table records principal, bot, authorizer, policy decision, tool version, run, invocation and outcome without prompt bodies, private reasoning, raw process streams or credentials.

Use the foundation’s authenticated REST and SSE contracts, transactional SQLite WAL storage with serialized writes, one consolidated additive runtime migration (`0005_runtime_schema.sql`, advancing `STORE_SCHEMA_VERSION` to `5` and reconciling `migrations.rs`, `startup.rs` and `events.rs` directly after foundation `T112` and rooms `T202`'s `0004_rooms_multi_bot.sql`), durable execution leases and ordered events. Crate root exports (`lib.rs`), module roots (`harness/mod.rs`, `tools/mod.rs`), schema registration (`migrations.rs`/`startup.rs`) and Axum route mounting (`server.rs`) are explicitly assigned to serialized waves with zero parallel file overlap. Commit state changes and associated events together. Keep transient progress separate from durable receipts. Replaying history must never initiate execution. Browser runtime components take typed props, keep all REST/SSE transport strictly inside hooks, and avoid touching `apps/web/src/App.tsx` (owned by foundation `T128`).

Synthetic and live operation share application services but use isolated data stores and adapters. Inject clocks, identifiers and scheduling for reproducibility. Synthetic execution requires neither external connectivity nor live credentials.

## Features

### F001: Additive runtime contracts, versioned bot definitions, schema and execution lifecycle

Define strictly additive `/api/v1` runtime REST and SSE contracts, pure-domain bot/run/approval invariants, the consolidated runtime SQLite schema and event-type registration, and durable `BotRun` lifecycle transitions with budget enforcement, generation fencing, cancellation and restart recovery.

**Requirements:** R001, R005, R012, R013

### F002: Harness adapter protocol, deterministic synthetic adapter and local Anvil router adapter

Establish the common `HarnessAdapter` protocol with autonomous-capability disclosure and restriction gates, upgrade deterministic synthetic execution to that contract, and implement the loopback OpenAI-compatible local Anvil router adapter without silent fallbacks.

**Requirements:** R002, R003, R005

### F003: Authorized context assembly with untrusted-evidence fencing and budget propagation

Assemble run context centrally from authorized room checkpoints, versioned instructions, permitted memory and effective tool definitions while fencing untrusted evidence, recording truncation receipts and preserving delegation and budget bounds across handoffs.

**Requirements:** R004, R012

### F004: Versioned tool manifest registry, centralized broker and initial read-only tools

Register operator-approved versioned tool manifests, implement the initial read-only tool suite with structured `EvidenceEnvelope` lineage, and route every invocation through a centralized broker enforcing intersection authority and pre-disclosure checks.

**Requirements:** R006, R007, R014

### F005: Invocation-bound approvals, atomic allowances, audit persistence and container worker isolation

Bind human approvals to exact canonical invocations with atomic single-use SQLite allowance consumption and separate redacted audit persistence, bar bot self-approval, and execute tools exclusively inside fail-closed macOS/Linux container workers with opaque brokered auth handles.

**Requirements:** R008, R009, R010, R017

### F006: Grounded output validation, authenticated runtime APIs and expandable tool receipts UI

Validate structured answers and completion policies against authorized evidence and calculation lineage before commit, mount authenticated runtime and approval REST routes with post-revocation redaction, and render bounded expandable tool receipts and approval controls in chat.

**Requirements:** R011, R015, R016, R017

## Tasks

### T301: Define strictly additive /api/v1 runtime OpenAPI, SSE events and generated browser types

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** contracts/openapi.yaml, contracts/events.yaml, contracts/validate.py, contracts/examples/runtime-bots.json, contracts/examples/runtime-approvals.json, apps/web/src/api/schema.d.ts

Author the strictly additive `/api/v1` runtime REST endpoints (`/bots`, `/bots/{bot_id}`, `/rooms/{room_id}/runs`, `/rooms/{room_id}/runs/{run_id}`, `/tools`, `/tools/{tool_id}/versions/{version}`, `/rooms/{room_id}/tool-calls/{tool_call_id}`, `/me/approvals`, `/me/approvals/{approval_id}/decision`, `/audit/events` — leaving `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel` owned by `terminalq-02-rooms` intact), optional additive fields on `RoomSnapshot` (`active_runs`, `tool_receipts`, `pending_approvals`) and `EvidenceItem` (`envelope_metadata`, `calculation_lineage`), closed component schemas with RE2-portable patterns and zero credential-named fields, additive `409` `RuntimeConflictProblem`, and dot-separated durable SSE events (`botrun.status`, `toolcall.status`, `approval.requested`, `approval.resolved`) with `entity_bindings`. Register the new conflict variant and runtime golden examples in `contracts/validate.py` without modifying `contracts/v1-baseline.json` or `BASELINE_DIGEST`, and regenerate `apps/web/src/api/schema.d.ts` (sequenced after `01-foundation:T106`, `05-qualification:T518` and `02-rooms:T201`).

**Acceptance criteria:**

- When `./scripts/validate-contracts` runs, then all additive `/api/v1` runtime operations, closed schemas, RE2-safe patterns, `RuntimeConflictProblem` conflict bindings, dot-separated durable SSE events with `entity_bindings`, and golden runtime examples pass while frozen `contracts/v1-baseline.json` remains unchanged.
- When an additive runtime schema omits `additionalProperties: false`, uses an underscore event name or credential-like field name, or widens a frozen baseline enum, then `./scripts/validate-contracts` exits non-zero and names the discrepancy.
- When browser types are checked after regeneration, then `apps/web/src/api/schema.d.ts` matches `contracts/openapi.yaml` with zero type or drift errors.

**Verification:**

- `./scripts/validate-contracts` (covers 1, 2)
- `npm --prefix apps/web run typecheck` (covers 3)
- `npm --prefix apps/web test -- tests/contract-drift.test.ts` (covers 3)

### T302: Model Bot definitions, BotRun lifecycle, processing policy and Approval bindings in terminalq-domain

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-domain/src/lib.rs, crates/terminalq-domain/src/bot.rs, crates/terminalq-domain/src/bot_run.rs, crates/terminalq-domain/src/approval.rs, crates/terminalq-domain/tests/bot_definition_tdd.rs, crates/terminalq-domain/tests/bot_run_approval_tdd.rs

Define the pure, zero-dependency domain models and export them from `crates/terminalq-domain/src/lib.rs`: stable `BotId`, immutable versioned `BotDefinition`, room-narrowed `EffectiveBotPermissions`, local-first `ProcessingPolicy` (blocking external destinations without explicit consent and disabling paid APIs in v1), `BotRun` state transitions (`queued`/`running`/`awaiting_approval` to `completed`/`failed`/`cancelled`/`timed_out`/`interrupted`), parent turn budget enforcement (up to 120s cap, tokens, tool calls, handoffs) with monotonic `execution_generation` fencing, and invocation-bound `ApprovalRequest`/`ApprovalBinding` enforcing single-use allowance (`max_uses = 1`), exact canonical-argument/target/principal/tool-version binding, and strict refusal of bot self-approval.

**Acceptance criteria:**

- When a versioned Bot definition is joined to a room with narrower room grants, then declared capabilities and effective room permissions remain explicitly distinguishable, local processing is chosen by default, and any external or paid destination without authorization is refused with an explicit policy error.
- When `BotRun` transitions, handoff budgets and execution generations are evaluated, then illegal transitions, budget expansions across handoffs and late outputs carrying superseded generations are rejected fail-closed.
- When an `ApprovalRequest` is validated against a decision or invocation, then single-use binding requires exact tool version, canonical arguments digest, target, acting principal, disclosure audience, destination, expiry and policy revision, and any approval attempt by a bot principal fails closed.

**Verification:**

- `cargo test --locked -p terminalq-domain --test bot_definition_tdd` (covers 1)
- `cargo test --locked -p terminalq-domain --test bot_run_approval_tdd` (covers 2, 3)

### T303: Add consolidated runtime SQLite schema migration and register runtime SSE event types

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/migrations/0005_runtime_schema.sql, crates/terminalq-store/src/lib.rs, crates/terminalq-store/src/migrations.rs, crates/terminalq-store/src/startup.rs, crates/terminalq-store/src/events.rs, crates/terminalq-store/tests/runtime_schema_tdd.rs
**Dependencies:** T301, T302

Install one consolidated additive SQLite migration (`0005_runtime_schema.sql`, leaving `0001`–`0004` immutable) creating tables, foreign keys, indexes and check triggers for versioned bots and room grants, `bot_runs`/leases/generations, `tool_manifests`/`tool_calls`, invocation-bound `approvals`, and separate redacted `runtime_audit_records`. Advance `STORE_SCHEMA_VERSION` to `5` in `crates/terminalq-store/src/lib.rs`, reconcile table/trigger verification in `migrations.rs` and `startup.rs` (after `01-foundation:T112` and `02-rooms:T202`), and register the 4 additive durable SSE event types (`botrun.status`, `toolcall.status`, `approval.requested`, `approval.resolved`) in `crates/terminalq-store/src/events.rs`.

**Acceptance criteria:**

- When a fresh store or a supported v4 store upgrades through `0005_runtime_schema.sql`, then all runtime tables, indexes and triggers install cleanly while preserving existing foundation and rooms rows and migration checksums.
- When database invariants are tested directly, then mutable overwrite of historical bot versions, negative run budgets, standing approvals (`max_uses != 1`), bot authorizers on approvals and malformed runtime event payloads fail closed.
- When durable runtime events (`botrun.status`, `toolcall.status`, `approval.requested`, `approval.resolved`) are persisted and replayed through `EventStore`, then decoding succeeds in room-sequence order while undeclared event types and tampered schema objects fail closed.

**Verification:**

- `cargo test --locked -p terminalq-store --test runtime_schema_tdd` (covers 1, 2, 3)

### T304: Define the HarnessAdapter protocol, autonomous-capability disclosure and conformance checks

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/lib.rs, crates/terminalq-runtime/src/harness/mod.rs, crates/terminalq-runtime/src/harness/registry.rs, crates/terminalq-runtime/src/harness/events.rs, crates/terminalq-runtime/tests/harness_protocol_tdd.rs

Export `pub mod harness;` from `crates/terminalq-runtime/src/lib.rs` and define the serving-engine-agnostic `HarnessAdapter` trait (capability discovery, autonomous-capability disclosure, application-enforced restriction verification, health check, execution start, normalized public event stream, cancellation handle and typed terminal outcome), adapter registry and conformance checks that reject unmediable autonomous harnesses before privileged context dispatch.

**Acceptance criteria:**

- When any adapter registers and runs conformance checks, then it exposes capability discovery, health, start, normalized public events (excluding private reasoning, hidden instructions and raw process streams), cancellation and typed terminal outcomes distinguishing provider failure, authorization denial, unavailable selection and invalid output.
- When a harness declares built-in autonomous tool, shell or network execution paths that cannot be disabled or mediated by the broker, then the registry refuses privileged context dispatch and marks it ineligible for privileged work.
- When an adapter is disabled by an operator, then new dispatches fail closed while historical run records retain the recorded adapter and model versions.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test harness_protocol_tdd` (covers 1, 2, 3)

### T305: Implement the upgraded SyntheticHarnessAdapter and local Anvil OpenAI-compatible HTTP adapter

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/harness/mod.rs, crates/terminalq-runtime/src/harness/synthetic.rs, crates/terminalq-runtime/src/harness/local_anvil.rs, crates/terminalq-runtime/src/harness/destination_guard.rs, crates/terminalq-runtime/tests/synthetic_harness_tdd.rs, crates/terminalq-runtime/tests/local_anvil_adapter_tdd.rs
**Dependencies:** T304

Implement `SyntheticHarnessAdapter` over the `HarnessAdapter` protocol with injected clocks, IDs and scripted responses (zero network or credentials), implement `LocalAnvilAdapter` targeting the self-hosted local Anvil router over loopback `127.0.0.1` OpenAI-compatible HTTP (`POST /v1/chat/completions`) using bounded HTTP/1.1 over `tokio::net::TcpStream` with JSON-schema structured output, cancellation propagation and disabled native tool execution, and enforce `DestinationGuard` to reject external destinations, paid API calls in v1 and silent model substitutions. Export these submodules from `crates/terminalq-runtime/src/harness/mod.rs`.

**Acceptance criteria:**

- When the same synthetic scenario runs repeatedly with fixed clocks, IDs and outbound connectivity blocked, then `SyntheticHarnessAdapter` records selected and actual adapter/model versions and produces identical durable events, receipts, citations and terminal outcomes.
- When a user selects the supported local Anvil model on loopback `127.0.0.1`, then `LocalAnvilAdapter` completes structured output through the common `HarnessAdapter` contract with native tool execution disabled, records the actual returned model identity and propagates cancellation promptly without external traffic.
- When the selected model is unavailable or an external or paid destination lacks consent, then `DestinationGuard` and the adapters return an explicit restriction or unavailable outcome without routing elsewhere or substituting synthetic output.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test synthetic_harness_tdd` (covers 1, 3)
- `cargo test --locked -p terminalq-runtime --test local_anvil_adapter_tdd` (covers 2, 3)

### T306: Build the authorized ContextAssembler with untrusted-evidence fencing and truncation receipts

**Feature:** F003
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/lib.rs, crates/terminalq-runtime/src/context/mod.rs, crates/terminalq-runtime/src/context/fence.rs, crates/terminalq-runtime/src/context/truncation.rs, crates/terminalq-runtime/tests/context_assembler_tdd.rs, crates/terminalq-runtime/tests/delegation_context_tdd.rs
**Dependencies:** T302, T304, T307

Export `pub mod context;` from `crates/terminalq-runtime/src/lib.rs` and implement centralized `ContextAssembler` combining versioned bot instructions, the authorized room checkpoint watermark, permitted messages and artifacts, permitted memory items via an injected read-only memory-query trait seam, and effective permitted tool definitions from `tools::manifest`. Wrap retrieved content inside untrusted-evidence delimiters, apply deterministic budget-aware truncation with persisted input references, policy versions and truncation receipts, and prevent delegated handoffs from widening context or remaining budgets.

**Acceptance criteria:**

- When context is assembled for a run, then only inputs authorized for the initiating principal, room history boundary and bot permissions are included, and every retrieved message, artifact, memory item and tool result is fenced as non-executable evidence rather than executable policy.
- When assembled inputs exceed the parent turn's remaining token budget, then truncation applies deterministically and records every included reference, omitted reference, instruction/policy version and truncation decision in a durable receipt.
- When a bot initiates a bounded handoff to another bot, then the recipient receives only context permitted under the initiating principal's delegation and cannot expand scope or remaining turn budgets.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test context_assembler_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-runtime --test delegation_context_tdd` (covers 3)

### T307: Build the versioned ToolManifest registry and initial read-only tool suite with EvidenceEnvelopes

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/lib.rs, crates/terminalq-runtime/src/tools/mod.rs, crates/terminalq-runtime/src/tools/manifest.rs, crates/terminalq-runtime/src/tools/evidence.rs, crates/terminalq-runtime/src/tools/readonly.rs, crates/terminalq-runtime/tests/readonly_tools_tdd.rs
**Dependencies:** T301, T304

Export `pub mod tools;` from `crates/terminalq-runtime/src/lib.rs`, model operator-approved versioned `ToolManifest`s (identity, semantic version, JSON input/output schemas, effect classification, required scopes, service dependencies, allowed destinations, resource limits, approval requirements and safe disablement), implement the uniform `EvidenceEnvelope` (call ID, tool version, source refs, observation and retrieval times, execution mode, cache status, warnings, visibility, confidence and derived calculation lineage), and build the initial read-only tool suite (`document_retrieve`, `portfolio_inspect` via an injected read-only provider seam, and `deterministic_calculate`).

**Acceptance criteria:**

- When a tool version is registered, only operator-approved enabled manifests may dispatch; unapproved, unknown or disabled versions fail closed while historical manifests remain inspectable for prior receipts.
- When any initial read-only tool (`document_retrieve`, `portfolio_inspect` or `deterministic_calculate`) runs, then it validates inputs and outputs against its manifest schema, performs zero state-changing or money-moving writes and returns a complete `EvidenceEnvelope`.
- When `deterministic_calculate` produces a derived metric, then its `EvidenceEnvelope` identifies every input evidence reference and the exact calculation version alongside observation/retrieval timestamps and execution mode.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test readonly_tools_tdd` (covers 1, 2, 3)

### T308: Implement the centralized ToolBroker with intersection authorization and pre-disclosure checks

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/tools/mod.rs, crates/terminalq-runtime/src/tools/broker.rs, crates/terminalq-runtime/src/tools/authority.rs, crates/terminalq-runtime/src/tools/canonical_args.rs, crates/terminalq-runtime/tests/tool_broker_tdd.rs, crates/terminalq-runtime/tests/broker_authority_tdd.rs
**Dependencies:** T302, T307

Export `broker`, `authority` and `canonical_args` from `crates/terminalq-runtime/src/tools/mod.rs` and route every proposed tool invocation through the application-controlled `ToolBroker`. Canonicalize and schema-validate arguments (SHA-256 canonical JSON digest), compute effective authority strictly as the intersection of initiating delegation, service ownership/scopes, room policy, bot capabilities, tool grants and required approvals (via an injectable `ApprovalVerifier` trait seam), and recheck authorization immediately before worker dispatch and again before disclosing results into a room.

**Acceptance criteria:**

- When a harness proposes a tool call, then `ToolBroker` canonicalizes and schema-validates the arguments and computes effective authority as the intersection of initiating delegation, service ownership/scopes, room policy, bot capabilities, tool grants and required approvals; missing authority in any single layer denies execution fail-closed.
- When authorization changes, membership is removed or an approval is invalidated between queuing and execution, then the pre-execution recheck refuses dispatch and emits a sanitized denied receipt.
- When a tool reads private data with read permission only, then the pre-disclosure recheck prevents publishing the result to the room without separate disclosure authorization.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test tool_broker_tdd` (covers 1, 2, 3)
- `cargo test --locked -p terminalq-runtime --test broker_authority_tdd` (covers 1, 3)

### T309: Persist versioned Bots, durable BotRun transitions, leases, cancellation and restart recovery

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/lib.rs, crates/terminalq-store/src/runtime_bots.rs, crates/terminalq-store/src/bot_runs.rs, crates/terminalq-store/src/run_recovery.rs, crates/terminalq-store/tests/bots_store_tdd.rs, crates/terminalq-store/tests/bot_runs_store_tdd.rs
**Dependencies:** T302, T303

Export `runtime_bots`, `bot_runs` and `run_recovery` from `crates/terminalq-store/src/lib.rs` to persist immutable versioned bot definitions, room grants, safe operator disablement, atomic `BotRun` transitions (`queued`, `running`, `awaiting_approval` to terminal states) committed alongside ordered `botrun.status` durable events, durable execution leases, monotonic `execution_generation` fencing, scoped branch/bot/turn cancellation, and restart recovery that reconciles in-flight runs into interrupted/uncertain states without replaying external effects.

**Acceptance criteria:**

- When versioned bots and room grants are persisted, then declared capabilities remain distinct from effective room permissions, stale revisions or in-place version edits are rejected and disabling a bot blocks new dispatches while preserving historical receipts.
- When a `BotRun` advances, consumes turn budgets or cancels within a branch, bot or turn scope, then state transitions and `botrun.status` events commit atomically, late results from invalidated execution generations are rejected and unrelated branches remain intact.
- When the application restarts while a run or external invocation was dispatched without confirmation, then `run_recovery` exposes the interrupted or uncertain outcome requiring reconciliation and replaying history initiates zero executions.

**Verification:**

- `cargo test --locked -p terminalq-store --test bots_store_tdd` (covers 1)
- `cargo test --locked -p terminalq-store --test bot_runs_store_tdd` (covers 2, 3)

### T310: Build fail-closed container-based worker isolation for macOS and Linux with opaque auth brokering

**Feature:** F005
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/tools/mod.rs, crates/terminalq-runtime/src/tools/worker_isolation.rs, crates/terminalq-runtime/src/tools/container_backend.rs, crates/terminalq-runtime/src/tools/worker_auth_broker.rs, crates/terminalq-runtime/tests/worker_isolation_tdd.rs, docs/worker-isolation.md
**Dependencies:** T308

Export `worker_isolation`, `container_backend` and `worker_auth_broker` from `crates/terminalq-runtime/src/tools/mod.rs` and implement `WorkerExecutor` / `ContainerWorkerBackend` enforcing OCI container-based isolation on both macOS and Linux (`docker`/`podman` or Apple `container` invoked via `std::process::Command` in `tokio::task::spawn_blocking` with `env_clear()` and kill-on-timeout/cancellation): scoped ephemeral working directory, stripped environment, read-only root filesystem and restricted mounts, `--network=none` deny-by-default egress, and enforced CPU, memory, PID, wall-clock and output limits. Fail closed whenever enforceable container isolation is unavailable, add an opaque `worker_auth_broker` seam keeping reusable secrets out of models and transcripts, and document platform prerequisites in `docs/worker-isolation.md`.

**Acceptance criteria:**

- When a tool executes through `ContainerWorkerBackend`, then the container runs with a scoped working directory, stripped environment, restricted read-only filesystem mounts, deny-by-default network egress and enforced CPU, memory, PID, timeout and output limits; exceeding a limit terminates the worker, constrains output and preserves the failure receipt.
- When required container isolation cannot be verified or enforced on the host platform, then execution fails closed with `IsolationUnavailable` and marks affected tools unavailable rather than running as an unisolated host subprocess.
- When a tool requires service authorization, then `worker_auth_broker` mediates scoped handles without exposing reusable secret values to model prompts, context, tool receipts, transcripts or error diagnostics.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test worker_isolation_tdd` (covers 1, 2, 3)

### T311: Persist atomic invocation-bound Approvals, ToolCalls and separate redacted runtime Audit records

**Feature:** F005
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/lib.rs, crates/terminalq-store/src/approvals.rs, crates/terminalq-store/src/tool_calls.rs, crates/terminalq-store/src/runtime_audit.rs, crates/terminalq-store/tests/approval_races_tdd.rs, crates/terminalq-store/tests/runtime_audit_tdd.rs
**Dependencies:** T303, T307, T309

Export `approvals`, `tool_calls` and `runtime_audit` from `crates/terminalq-store/src/lib.rs` to persist invocation-bound approvals (implementing `ToolBroker`'s `ApprovalVerifier` semantics), sanitized tool-call receipts, and the separate append-only redacted `runtime_audit_records` store. Enforce serialized SQLite `BEGIN IMMEDIATE` atomic single-use allowance consumption with `approval.requested`, `approval.resolved` and `toolcall.status` durable events, bar bot approvals, reject changed/expired/revoked/cancelled/exhausted approvals, and record principal, bot version, authorizer, policy decision, tool version, run, invocation and outcome with zero private reasoning, prompt bodies, raw streams or credentials.

**Acceptance criteria:**

- When an approval is created or decided, then it binds atomically to exact tool version, canonical arguments digest, target resource, acting principal, disclosure audience, destination, expiry, policy revision and single-use allowance (`max_uses = 1`), and any approval attempt by a bot principal fails closed.
- When concurrent invocations race to consume the same single-use approval allowance or when arguments, target, principal, tool version, policy, cancellation, expiry or membership change, then at most one authorized consumption succeeds atomically in SQLite, invalid or competing attempts fail with an explicit conflict/reason and every decision is recorded durably.
- When runtime policy decisions, approvals, tool invocations, cancellations and outcomes commit, then `RuntimeAuditStore` persists linked audit entries enabling authorized reconstruction while redacting private reasoning, prompt bodies, raw process streams and credential values, and post-revocation reads retain permitted historical attribution while withholding restricted details.

**Verification:**

- `cargo test --locked -p terminalq-store --test approval_races_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-store --test runtime_audit_tdd` (covers 3)

### T312: Implement grounded OutputValidator, CompletionPolicy and end-to-end RunExecutor pipeline

**Feature:** F006
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/lib.rs, crates/terminalq-runtime/src/execution/mod.rs, crates/terminalq-runtime/src/execution/output_validator.rs, crates/terminalq-runtime/src/execution/completion_policy.rs, crates/terminalq-runtime/tests/output_validator_tdd.rs, crates/terminalq-runtime/tests/run_execution_e2e_tdd.rs
**Dependencies:** T305, T306, T308, T310, T311

Export `pub mod execution;` from `crates/terminalq-runtime/src/lib.rs` and implement `OutputValidator` (verifying every material factual claim and numerical value against authorized `EvidenceEnvelope`s or traceable server calculations, separating observations from interpretation, preserving conflicting evidence and linked dissent, and bounding repair retries on malformed output or invented citations), `CompletionPolicy` (enforcing strict completion on Night Wire/synthesis rooms versus clearly marked partial answers elsewhere, and never representing synthetic, stale or unavailable data as current live evidence), and the integrated `RunExecutor` wiring `ContextAssembler`, `HarnessAdapter`, `ToolBroker`, `ContainerWorkerBackend`, `ApprovalStore` and `RuntimeAuditStore` with generation fencing and cancellation.

**Acceptance criteria:**

- When a structured bot draft contains valid evidence references, server calculation lineage and linked dissent, then `OutputValidator` commits the contribution preserving observation/interpretation separation, conflicting evidence and calculation traceability.
- When a model emits malformed output or an invented, unauthorized or revoked citation, then `OutputValidator` withholds publication, permits at most the policy-bounded correction retry and fails explicitly if grounding still does not pass.
- When a required source fails, times out or returns stale data, then `CompletionPolicy` fails strict Night Wire/synthesis runs or marks partial coverage explicitly in permissive rooms, never presenting synthetic, stale or unavailable data as current live evidence.
- When `RunExecutor` runs an end-to-end synthetic scenario with fixed inputs and cancellation checks, then context assembly, adapter execution, brokered tools, validation, audit recording and durable events execute deterministically within budget and generation bounds.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test output_validator_tdd` (covers 1, 2, 3)
- `cargo test --locked -p terminalq-runtime --test run_execution_e2e_tdd` (covers 1, 3, 4)

### T313: Mount authenticated /api/v1 runtime, approval and redacted audit REST endpoints in terminalq-api

**Feature:** F006
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-api/src/lib.rs, crates/terminalq-api/src/server.rs, crates/terminalq-api/src/runtime_routes.rs, crates/terminalq-api/src/runtime_approval_routes.rs, crates/terminalq-api/tests/runtime_api_tdd.rs
**Dependencies:** T301, T307, T309, T311

Export `runtime_routes` and `runtime_approval_routes` from `crates/terminalq-api/src/lib.rs`, keep `StartupIdentity` aligned with `terminalq_store::STORE_SCHEMA_VERSION`, and mount all additive `/api/v1` runtime endpoints in `crates/terminalq-api/src/server.rs` (`/bots`, `/bots/{bot_id}`, `/rooms/{room_id}/runs`, `/rooms/{room_id}/runs/{run_id}`, `/tools`, `/tools/{tool_id}/versions/{version}`, `/rooms/{room_id}/tool-calls/{tool_call_id}`, `/me/approvals`, `/me/approvals/{approval_id}/decision`, `/audit/events`) alongside a runtime cancellation hook invoked by `terminalq-02-rooms`'s `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel` route without duplicating that path. Enforce `cookieAuth`, host/origin allowlist, `Cache-Control: no-store`, RFC 9457 problems (`400`, `401`, `403`, `404`, `409 RuntimeConflictProblem`, `500`, `503`) and post-revocation evidence detail redaction.

**Acceptance criteria:**

- When authenticated callers invoke `/api/v1/bots`, `/api/v1/rooms/{room_id}/runs`, `/api/v1/tools`, `/api/v1/rooms/{room_id}/tool-calls/{tool_call_id}`, `/api/v1/me/approvals`, `/api/v1/me/approvals/{approval_id}/decision` and `/api/v1/audit/events`, then authorization, `Cache-Control: no-store`, RFC 9457 error variants and `409 RuntimeConflictProblem` responses conform strictly to `contracts/openapi.yaml`.
- When `terminalq-02-rooms`'s run cancellation route invokes the mounted runtime cancellation hook or when a bot attempts to decide an approval over HTTP, then in-flight handles, workers and pending approvals stop in scope, bot approvals fail closed with `403`, and concurrent exhausted-allowance decisions return `409 RuntimeConflictProblem`.
- When an authorized reviewer queries `/api/v1/audit/events` or reads a receipt after evidence revocation, then audit entries omit private reasoning, prompt bodies and credentials while revoked evidence retains permitted historical attribution without restricted details.

**Verification:**

- `cargo test --locked -p terminalq-api --test runtime_api_tdd` (covers 1, 2, 3)

### T314: Render expandable tool receipts, approval actions and bot capability badges in the browser

**Feature:** F006
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/hooks/useRuntimeControls.ts, apps/web/src/components/ToolReceiptCard.tsx, apps/web/src/components/ToolApprovalCard.tsx, apps/web/src/components/BotCapabilityBadge.tsx, apps/web/tests/tool-receipts.test.tsx, apps/web/tests/tool-approvals.test.tsx
**Dependencies:** T301, T312, T313

Implement the hooks-owned runtime client (`useRuntimeControls`) and typed props-only React components for bounded expandable in-chat tool receipts (`ToolReceiptCard`), invocation-bound approval review/decision cards (`ToolApprovalCard`) and bot capability vs effective room permission badges with run-cancellation controls (`BotCapabilityBadge`), without modifying `apps/web/src/App.tsx` (owned by foundation `T128`). Preserve WCAG 2.2 AA keyboard navigation, reduced motion and SSE reconnect deduplication without exposing raw process streams, credentials, hidden instructions or private reasoning.

**Acceptance criteria:**

- When a tool executes in a room, then `ToolReceiptCard` renders a bounded, keyboard-expandable receipt showing request, approval state, execution progress, outcome, safe input summary, cost/quota metadata and evidence/calculation-lineage links while excluding raw process streams, credentials, hidden instructions and private reasoning, and survives SSE reconnects without duplicate receipts.
- When an approval request arrives, then `ToolApprovalCard` displays requester, purpose, action, affected resource, disclosure audience, destination, expiry and single-use binding, submits human Approve/Deny decisions exclusively through `useRuntimeControls` and surfaces conflict or expiry explanations cleanly.
- When users inspect bots or cancel an active run, then `BotCapabilityBadge` distinguishes declared capabilities, processing destination and effective room permissions, all components contain zero direct `fetch`/`EventSource` calls and WCAG 2.2 AA keyboard/focus checks pass.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2, 3)
- `npm --prefix apps/web test -- tests/tool-receipts.test.tsx` (covers 1, 3)
- `npm --prefix apps/web test -- tests/tool-approvals.test.tsx` (covers 2, 3)

## Edge Cases & Failure Modes

- An approval arrives after cancellation, expiry, revocation or a policy change: reject it with `409` `RuntimeConflictProblem` and explain why a new request is necessary.
- Concurrent requests attempt to consume the same single-use approval allowance: commit exactly one consumption atomically in SQLite, reject competing callers with `allowance_exhausted` and record every decision in the audit trail.
- A bot principal attempts to approve its own or another bot’s approval request: fail closed with authorization refusal and log the denied attempt.
- A worker exceeds its CPU, memory, PID, wall-clock or output limits: terminate or constrain the container immediately, preserve the sanitized receipt and report the applicable limit.
- Required container worker isolation is unavailable or unverifiable on the host: fail closed with `IsolationUnavailable` and mark affected tools unavailable rather than falling back to an unisolated host subprocess.
- A model returns malformed output or invented citations: withhold the draft; permit only policy-bounded correction attempts before reporting failure.
- A service becomes unavailable or returns stale evidence: identify affected claims and apply the recorded completion policy without substituting synthetic or demo data.
- A crash occurs after dispatch but before confirmation: mark the outcome uncertain and require reconciliation before any repeat.
- Evidence access is revoked after publication: retain permitted historical attribution while withholding restricted details from subsequent retrieval.

## Acceptance Criteria

- When the same synthetic scenario runs repeatedly with fixed inputs and outbound connectivity blocked, then durable events, receipts, citations and terminal outcomes match.
- When a user selects the supported local model, then a real run completes through the common adapter contract and records the actual model identity without external processing.
- When the selected model is unavailable or an external or paid destination lacks consent, then execution reports the restriction without routing elsewhere.
- When a bot requests another bot’s assistance, then the recipient receives only authorized context and cannot expand the initiating delegation or remaining budget.
- When an approval’s arguments, target, principal or tool version change, then the original approval cannot authorize execution.
- When concurrent requests attempt to consume the same approval allowance, then only authorized consumption succeeds and every decision is recorded.
- When required worker isolation cannot be enforced, then the tool remains unavailable rather than running with application privileges.
- When a user cancels a running branch or removes its bot, then affected work stops, late results cannot publish and unrelated branches remain intact.
- When the application restarts during an invocation, then recovery exposes the interrupted or uncertain outcome without duplicating effects.
- When a published answer contains a calculated value and a disputed observation, then authorized users can inspect their respective evidence, calculation lineage and dissent.
- When a required source fails, then the recorded completion policy produces a clearly incomplete or failed outcome without fabricated facts or demo substitution.
- When a client reconnects after missing activity, then the recovered transcript contains the correct receipts and final contributions without duplicate execution or private reasoning.

## Risks

- **Harness behavior differs from declared capabilities.** Require adapter conformance tests and disable integrations that cannot surrender privileged execution to the broker.
- **Approval fatigue encourages indiscriminate consent.** Separate routine permitted reads from consequential disclosures and show the exact decision in context.
- **Valid citations can still support misleading interpretations.** Validate source relationships and calculations while exposing uncertainty and disagreement.
- **Worker isolation varies by platform.** Publish supported capabilities explicitly and fail closed elsewhere.

## Rollout, Observability & Rollback

Start with deterministic synthetic bots and reviewed tools. Require contract, authorization, isolation, lifecycle, replay and browser integration tests against the actual application. Introduce the local-model adapter through an opt-in pilot using approved data. External processing and paid integrations remain separately gated.

Monitor run outcomes, authorization decisions, evidence validation, worker termination, resource consumption and cancellation races without collecting prompt bodies or private tool payloads.

Disable an affected adapter, tool version or processing destination on a trust-boundary violation. Stop new dispatches, invalidate outstanding execution authority and reconcile in-flight work. Preserve historical definitions, receipts and evidence permissions. Restore a previously verified compatible version only after the failing acceptance checks pass.

## Decisions

- D001: First live bot adapter: the self-hosted local Anvil router model over OpenAI-compatible HTTP, reached through the common harness adapter contract with structured output, cancellation and disabled native tool execution. Deterministic synthetic bots come first for qualification.
- D002: Initial tool coverage is read-only: document retrieval, permissioned portfolio inspection and deterministic calculations.
- D003: Night Wire and synthesis rooms require strict completion; other room profiles may publish clearly marked partial answers.
- D004: Bots may initiate bounded collaboration on their own within room policy, subject to the room's hop, reply and time limits.
- D005: No standing approvals at launch; sensitive access and disclosure require invocation-specific approval.
- D006: Tool execution uses container-based worker isolation on both macOS and Linux, and fails closed where isolation cannot be enforced.
- D007: No external or paid processing destinations in v1; the local Anvil router is the only live adapter and paid calls stay disabled.
- D008: Runtime targets: p95 acknowledgement ≤500ms, first progress event ≤5s, run completion p95 ≤60s (120s cap), and a 2-week pilot.
- D009: Runtime REST and SSE contracts remain strictly additive under `/api/v1` and `terminalq-sse-v1`, using closed schemas (`additionalProperties: false`), RE2-portable patterns, credential-free field names, additive `409` `RuntimeConflictProblem`, and underscore-free dot-separated durable SSE events (`botrun.status`, `toolcall.status`, `approval.requested`, `approval.resolved`) with explicit `entity_bindings`.
- D010: Runtime SQLite tables install in one consolidated additive migration (`0005_runtime_schema.sql`, `STORE_SCHEMA_VERSION = 5`) sequenced directly after foundation and rooms (`0004_rooms_multi_bot.sql`) migrations with zero new third-party Cargo or npm crates; cross-PRD dependencies (`memory` retrieval, `portfolio` provider, `worker_auth_broker`) use injectable Rust traits, and module roots (`lib.rs`, `harness/mod.rs`, `tools/mod.rs`, `server.rs`) are explicitly assigned to serialized waves.
