# Project: TerminalQ Standalone — App Foundation & Night Wire Rebuild

## Summary

Build TerminalQ as an independently runnable, local-first application where users work with teams of specialist bots in persistent rooms. Night Wire is the first expression of that experience: a private desk where a reader can inspect a question, attributed contributions, a synthesized answer, disagreement and supporting evidence.

A fresh installation opens a working browser application without provider credentials or external services. A deterministic synthetic environment demonstrates the experience through the same storage, authorization and delivery mechanisms used by the application.

The new repository starts from scratch. The previous Night Wire mockup, design documents and REST/SSE specification inform product behavior but supply no implementation.

## Problem Statement & Why Now

The original TerminalQ design assumed a Claude Code plugin, command catalogue and MCP server. Its proposed redesign improved domain modeling and provenance but retained deployment and migration constraints that no longer serve the product.

A multi-bot workspace requires durable conversations, identifiable participants, independently owned resources and reliable recovery. A process-wide desk session and a fixed team answering isolated questions cannot provide those foundations.

The existing visual prototype demonstrates why the product matters: readers can see who contributed, where information came from and where specialists disagree. Rebuilding that experience alongside a room-oriented application foundation prevents the new product from becoming either a generic chat interface or a financial dashboard with conversation added afterward.

## Target Users & Journeys

- **Personal user evaluating TerminalQ:** Runs setup and start, opens the local browser application, recognizes the synthetic environment and explores a populated Night Wire room without supplying credentials.
- **Returning reader:** Reopens the application, returns to the previously selected room and inspects a saved briefing, including its evidence and dissent, without regenerating it.
- **Keyboard-first analyst:** Navigates the roster, filters contributions, expands sources and prepares a question while retaining reading position and context.
- **Local operator:** Diagnoses a failed launch, unavailable service or incompatible store using a short command that explains the problem without exposing private information.
- **Application contributor:** Extends the room experience through documented contracts, reproducible fixtures and automated integration tests without installing the predecessor application.

## Goals

- Deliver a self-contained browser application with a recognizable Night Wire experience.
- Make a useful offline demonstration available from first launch.
- Establish durable, ownership-aware state and recoverable real-time updates.
- Give subsequent room, bot, service, memory and intelligence work a shared contract and verification environment.
- Preserve the distinction between an authoritative answer, its supporting evidence and the presentation of that answer.

## Non-Goals

- Migrating plugin installations, Markdown portfolios, MCP tools, hooks, commands or historical plugin state.
- Maintaining compatibility with the previous REST surface or reproducing its operation counts.
- Delivering general bot orchestration, membership management, service authorization, durable semantic memory or live model integrations.
- Implementing financial ingestion, investment calculations, mandate-driven re-analysis or trading.
- Hosting remote workspaces, distributing native desktop packages or building mobile-native clients.

## Success Metrics & KPIs

Measure the following during clean-install testing and the local pilot, separating synthetic and live observations:

- Setup completion rate and elapsed time from start command to an interactive room.
- Time from browser navigation to visible shell, usable composer and populated briefing.
- Successful recovery rate after interrupted writes, application restarts and disconnected event streams.
- Frequency of duplicate visible contributions, stale-state conflicts and snapshot resets.
- Completion rate for keyboard-only briefing inspection and source discovery.

Synthetic determinism, absence of external runtime traffic in synthetic mode, ownership isolation and contract conformance are release gates rather than aspirational metrics. Performance and adoption targets require owner approval.

## Requirements

- R001: A fresh checkout builds and runs from the new repository without predecessor source, installed plugin packages, Claude Code, an MCP client or an external application harness.
- R002: Documented `tq setup`, `tq start` and `tq diagnose` commands respectively prepare the local environment, launch the browser-accessible application and report readiness with actionable remediation. `tq start` opens the local browser session using a one-time bootstrap secret exchanged for an HttpOnly, SameSite=Strict cookie. Repeating setup preserves existing application data.
- R003: Startup defaults to synthetic operation. Explicit mode selection supports synthetic and live environments, with separate stores, caches and configuration. Health, diagnostics and visible application chrome agree on the selected mode.
- R004: Synthetic operation requires no credentials, makes no external network requests and reproduces identical durable snapshots and ordered events for identical scripted inputs from the same initial state.
- R005: A newly authored OpenAPI 3.1 specification defines versioned REST operations, authentication, health, current identity, room discovery, room snapshots, scripted demonstration submission, user preferences, problem responses and SSE delivery.
- R006: Each persistent resource has a stable identity and explicit ownership or room scope. Human and bot identities are distinguishable. The server authorizes reads, mutations, snapshots and event delivery against the authenticated principal.
- R007: Users can reopen their last selected authorized room after restarting the application. Navigation state belongs to the user rather than a process-wide active conversation.
- R008: SQLite persists application state, ownership relationships, revisions, idempotency records and replayable events. Versioned migrations preserve supported existing application data and reject incompatible schemas without destructive initialization.
- R009: Each durable mutation commits its state change, revision and corresponding events atomically. Only committed events become observable. Repeated equivalent creation requests return the original result; conflicting key reuse and stale conditional updates cannot overwrite committed state.
- R010: Clients receive ordered, room-scoped SSE notifications with replay cursors and heartbeats. Reconnection, duplicate delivery, expired replay history and polling fallback converge on the authoritative snapshot without duplicate visible content.
- R011: Failed HTTP requests return RFC 9457 problem details with matching HTTP status, stable machine-readable code and safe explanatory text. Validation failures identify affected fields without echoing sensitive input.
- R012: First paint presents the Night Wire shell and accessible loading placeholders independently of data readiness. Empty, populated, interrupted, unavailable and partially loaded states remain distinguishable and offer appropriate recovery actions.
- R013: The synthetic Night Wire room supports an editable starter prompt, scripted submission, visible filing progress, attributed dispatches, a synthesized lede, linked dissent and expandable evidence with source and observation time.
- R014: Roster filtering changes presentation only. The interface renders server-provided counts, statuses, financial values, verdicts, summaries, warnings and evidence without deriving domain conclusions or substituting missing data.
- R015: The browser experience meets WCAG 2.2 AA, supports complete keyboard navigation and reduced motion, preserves focus during updates and reflows from desktop rails to a conversation-first narrow layout.
- R016: Every shipping capability maps to a contract operation or event, a representative fixture, an automated verification and an acceptance outcome. Continuous integration rejects contract, generated-type and fixture drift.

## Architecture & Technical Constraints

Organize the new repository as a Rust Cargo workspace of independently testable crates (domain, store, runtime, API) plus a React browser package and contract artifacts. Keep domain behavior independent of HTTP, browser rendering and any particular bot harness. The stack is Rust (Axum and Tokio, SQLite in WAL mode with SQLx migrations) for the backend and React 19 with TypeScript and Vite for the browser application. The initial release is a local-first browser application served on 127.0.0.1; hosted deployment and native shells are outside initial scope. Native desktop packaging is deferred; any later native client uses GPUI rather than a webview wrapper such as Tauri.

Author the contract before implementing consumers. Generate browser types from it and validate both REST examples and complete SSE transcripts, including framing. Record how each relevant predecessor contract-matrix obligation was retained, revised or retired. Breaking changes require a new API version.

A room snapshot contains authorized participants, ordered contributions, structured artifacts and an event watermark captured consistently. Durable events identify their room, sequence, entity, revision, cause and UTC timestamp. Authenticated fetch-based SSE resumes using `Last-Event-ID`. Bounded subscriber queues prevent a slow browser from blocking writers. A reset requires a fresh snapshot before resuming incremental updates.

Use serialized SQLite writes, foreign keys and short transactions. Persist work intent before asynchronous execution. On restart, reconcile interrupted work into an explicit recoverable outcome rather than silently repeating it. Inject clocks, identifiers, scheduling and scripted adapters for deterministic tests.

Bind locally, restrict accepted hosts and origins, authenticate application sessions, protect private files and prevent caching of sensitive responses. Never place service credentials in browser bundles, URLs, transcripts or diagnostics. Synthetic mode exercises real authorization and persistence rather than bypassing them.

Rebuild Night Wire using warm carbon, the amber masthead, bone reading text, square detents and the continuous dispatch rail. Self-host Spectral for editorial content, Archivo for controls and conversation, and Azeret Mono for data and apparatus. Reserve blue for provenance, labelled red for dissent and green for commit actions. One shared amber-on-carbon editorial shell applies to all rooms; finance-specific panels belong to the Night Wire profile.

## Features

### F001: Self-contained local launcher, authentication and mode isolation

Run the application from a clean checkout, authenticate the local browser and keep synthetic and live environments separate.

**Requirements:** R001, R002, R003

### F002: Room-native contract, safe errors and ordered SSE delivery

Define the room-native interface first, expose safe failures and deliver replayable room-scoped events.

**Requirements:** R005, R010, R011, R016

### F003: Durable ownership-aware state and recovery

Persist authoritative state, ownership, revisions, idempotency records and recoverable navigation.

**Requirements:** R006, R007, R008, R009

### F004: Deterministic synthetic Night Wire demonstration

Exercise the real application paths with scripted adapters and reproduce the Night Wire journey from fixed initial state.

**Requirements:** R004, R013

### F005: Night Wire browser shell, authoritative rendering and accessibility

Present the editorial shell from first paint, render server truth verbatim and meet the browser accessibility and responsive requirements.

**Requirements:** R012, R014, R015

## Tasks

### T102: Implement tq setup, tq start and tq diagnose lifecycle commands

**Feature:** F001
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-cli/src/main.rs, crates/terminalq-cli/src/setup.rs, crates/terminalq-cli/src/start.rs, crates/terminalq-cli/src/diagnose.rs, crates/terminalq-cli/tests/cli_tdd.rs, crates/terminalq-api/tests/health_tdd.rs
**Dependencies:** T120, T121

Provide the documented local lifecycle commands and readiness diagnostics.

**Acceptance criteria:**

- When the owner runs `tq setup`, then the local environment is prepared and repeating setup preserves existing application data.
- When the owner runs `tq start`, then the browser-accessible application launches on 127.0.0.1 and reports readiness.
- When the owner runs `tq diagnose`, then it reports startup stage, application and schema versions, mode and actionable remediation without exposing private content.

**Verification:**

- `cargo test --locked -p terminalq-cli --test cli_tdd` (covers 1, 2, 3)

### T103: Authenticate the local browser with a one-time bootstrap cookie

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-api/src/auth.rs, crates/terminalq-api/src/routes.rs, crates/terminalq-api/tests/auth_bootstrap_tdd.rs, crates/terminalq-cli/src/start.rs
**Dependencies:** T102

Implement the local session handshake without embedding a long-lived bearer token in browser assets.

**Acceptance criteria:**

- When `tq start` opens the local browser session, then a one-time bootstrap secret is exchanged for an HttpOnly, SameSite=Strict cookie and reuse of the secret fails.
- When a request comes from a disallowed host or origin or without an authenticated session, then protected endpoints fail closed and no credential appears in URLs, transcripts or diagnostics.

**Verification:**

- `cargo test --locked -p terminalq-api --test auth_bootstrap_tdd` (covers 1, 2)

### T104: Select synthetic or live mode with isolated state and consistent diagnostics

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-api/src/config.rs, crates/terminalq-api/src/health.rs, crates/terminalq-cli/src/config.rs, crates/terminalq-cli/tests/mode_isolation_tdd.rs, crates/terminalq-api/tests/health_tdd.rs
**Dependencies:** T102

Make mode selection explicit and prevent contamination between synthetic and live stores.

**Acceptance criteria:**

- When the application starts without explicit selection, then it defaults to synthetic operation; explicit synthetic and live modes use separate stores, caches and configuration.
- When live mode lacks its dependencies, then health, diagnostics and visible chrome agree on degraded or unconfigured state and live mode never reads the synthetic store.

**Verification:**

- `cargo test --locked -p terminalq-cli --test mode_isolation_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-api --test health_tdd` (covers 1, 2)

### T106: Generate browser types from the contract and reject contract drift in CI

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** apps/web/package.json, apps/web/src/api/schema.d.ts, apps/web/src/api/client.ts, apps/web/tests/contract-drift.test.ts, .github/workflows/ci.yml
**Dependencies:** T122, T123, T124, T125

Make the contract the source of truth for generated browser types and continuous integration.

**Acceptance criteria:**

- When types are regenerated from the OpenAPI document, then the committed generated types match regeneration exactly.
- When CI runs, then it rejects invalid specifications, fixture drift, generated-type drift or a shipping capability that lacks a contract operation or event, fixture, automated verification or acceptance outcome.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2)
- `npm --prefix apps/web test` (covers 1, 2)

### T107: Implement RFC 9457 problem responses and typed browser errors

**Feature:** F002
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-api/src/errors.rs, crates/terminalq-api/tests/problem_details_tdd.rs, apps/web/src/api/client.ts, apps/web/tests/problem.test.ts
**Dependencies:** T103, T106, T123

Return safe machine-readable problems from failed requests and consume them as typed errors in the browser.

**Acceptance criteria:**

- When an HTTP request fails, then the response uses RFC 9457 problem details with matching HTTP status, a stable machine-readable code and safe explanatory text; validation failures identify affected fields without echoing sensitive input.
- When the browser encounters a problem, then it raises a typed problem error and preserves pending user input when a conflict occurs.

**Verification:**

- `cargo test --locked -p terminalq-api --test problem_details_tdd` (covers 1, 2)
- `npm --prefix apps/web test` (covers 2)

### T108: Deliver ordered room-scoped SSE events with replay and bounded queues

**Feature:** F002
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-api/src/sse.rs, crates/terminalq-api/tests/sse_tdd.rs, crates/terminalq-store/src/events.rs
**Dependencies:** T103, T110, T111

Deliver only committed events through ordered, room-scoped SSE with replay cursors, heartbeats and bounded subscriber queues.

**Acceptance criteria:**

- When a subscriber connects or reconnects, then events arrive in order with sequence identifiers, UTC timestamps and heartbeat framing; replay resumes from `Last-Event-ID` and a slow subscriber cannot block writers.
- When replay history has expired or delivery has gaps, then the stream requires a fresh snapshot reset before resuming incremental updates.

**Verification:**

- `cargo test --locked -p terminalq-api --test sse_tdd` (covers 1, 2)

### T109: Build the browser SSE hook and polling fallback with snapshot convergence

**Feature:** F002
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/api/sse.ts, apps/web/src/api/client.ts, apps/web/src/hooks/useRoomStream.ts, apps/web/tests/sse-hook.test.ts
**Dependencies:** T106, T108

Keep transport and subscriptions in hooks so reconnection converges without duplicating visible contributions.

**Acceptance criteria:**

- When the browser reconnects after missed events, replay expiry or stream unavailability, then the hook resumes from the replay cursor or polling fallback and converges on the authoritative server snapshot.
- When authenticated identity changes, then protected cached delivery is terminated and stale private content is cleared.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T110: Model principals, ownership, room scope and authorization in the domain and schema

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-domain/src/identity.rs, crates/terminalq-domain/src/authorization.rs, crates/terminalq-domain/src/room.rs, crates/terminalq-domain/tests/authorization_tdd.rs, crates/terminalq-store/migrations/0001_initial.sql, crates/terminalq-store/tests/schema_tdd.rs
**Dependencies:** T119, T120

Define stable resource identity, explicit ownership or room scope and server-side authorization before data is exposed.

**Acceptance criteria:**

- When resources are persisted, then each has a stable identity and explicit ownership or room scope, and human and bot identities are distinguishable.
- When one authenticated principal requests another principal's private snapshot, mutation or event history, then the server refuses access and no unauthorized data is delivered.

**Verification:**

- `cargo test --locked -p terminalq-domain --test authorization_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-store --test schema_tdd` (covers 1)

### T111: Make durable mutations atomic with idempotency and conflict control

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/tx.rs, crates/terminalq-store/src/idempotency.rs, crates/terminalq-domain/src/ids.rs, crates/terminalq-store/tests/atomic_mutations_tdd.rs
**Dependencies:** T110

Serialize SQLite writes and commit state, revision and events together.

**Acceptance criteria:**

- When a durable mutation commits, then its state change, revision and corresponding events commit atomically and only committed events become observable.
- When an equivalent creation request is repeated, then the original result is returned; conflicting key reuse or a stale conditional update is rejected without overwriting committed state.
- When execution stops during a transaction or after commit before acknowledgement, then recovery exposes neither a partial mutation nor a duplicate result.

**Verification:**

- `cargo test --locked -p terminalq-store --test atomic_mutations_tdd` (covers 1, 2, 3)

### T112: Add versioned migrations, compatible upgrades and recoverable backup and restore

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/migrations.rs, crates/terminalq-store/tests/migrations_tdd.rs, crates/terminalq-cli/src/backup.rs, crates/terminalq-cli/tests/backup_tdd.rs
**Dependencies:** T110, T111

Preserve supported data across upgrades and refuse incompatible schemas without destructive initialization.

**Acceptance criteria:**

- When a supported existing database is upgraded, then committed application state, ownership, revisions and replayable events are preserved; incompatible schemas are rejected without destructive initialization.
- When a migration fails or a verified pre-upgrade backup is restored, then the prior store remains recoverable and restoration reproduces its committed state and history.

**Verification:**

- `cargo test --locked -p terminalq-store --test migrations_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-cli --test backup_tdd` (covers 2)

### T114: Build deterministic synthetic operation with injected clocks, identifiers and adapters

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/clock.rs, crates/terminalq-runtime/src/ids.rs, crates/terminalq-runtime/src/adapters.rs, crates/terminalq-runtime/src/synthetic.rs, crates/terminalq-runtime/src/fixture.rs, crates/terminalq-runtime/src/night_wire_fixture.json, crates/terminalq-runtime/tests/synthetic_determinism_tdd.rs
**Dependencies:** T104, T110, T111

Run synthetic mode through real application mechanisms with no credentials and no external requests.

**Acceptance criteria:**

- When synthetic mode runs without credentials, then it makes no external network requests and reproduces identical durable snapshots and ordered events for identical scripted inputs from the same initial state.
- When clocks, identifiers and scheduling are exercised, then injected sources control ordering and completion deterministically.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test synthetic_determinism_tdd` (covers 1, 2)

### T115: Implement the scripted Night Wire submission journey and evidence artifacts

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/night_wire.rs, crates/terminalq-runtime/src/submission.rs, crates/terminalq-api/src/submission.rs, crates/terminalq-runtime/tests/night_wire_tdd.rs
**Dependencies:** T103, T114

Turn an editable starter prompt and scripted submission into filing progress, attributed dispatches, a lede, linked dissent and evidence.

**Acceptance criteria:**

- When a reader submits a supported synthetic prompt, then filing progress resolves into attributed dispatches, a synthesized lede, linked dissent and expandable evidence with source and observation time.
- When an unsupported synthetic question is submitted, then the application returns an honest scope explanation instead of fabricated analysis.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test night_wire_tdd` (covers 1, 2)

### T117: Render server-authoritative roster, Night Wire panels and evidence with presentation-only filters

**Feature:** F005
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/components/DispatchCard.tsx, apps/web/src/components/RoomPanel.tsx, apps/web/src/components/EvidencePanel.tsx, apps/web/src/components/Roster.tsx, apps/web/src/hooks/useDeskSnapshot.ts, apps/web/tests/authoritative-rendering.test.tsx
**Dependencies:** T106, T128, T129

Render server-provided counts, statuses, financial values, verdicts, summaries, warnings and evidence verbatim.

**Acceptance criteria:**

- When roster filters change, then only presentation changes; the interface renders server-provided values and evidence without deriving domain conclusions or substituting missing data.
- When a Night Wire snapshot loads, then Mandate, Book, Ledger, the verdict/dissent strip and watchlist appear from server data, with missing panels handled by retry.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T118: Implement keyboard, focus preservation, reduced motion and responsive reflow

**Feature:** F005
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/styles/global.css, apps/web/src/components/NightWireShell.tsx, apps/web/src/components/Roster.tsx, apps/web/src/components/Composer.tsx, apps/web/src/components/DispatchCard.tsx, apps/web/tests/accessibility.test.tsx, docs/accessibility-checklist.md
**Dependencies:** T128, T129, T117

Meet the browser accessibility and responsive requirements for the shared shell and Night Wire room.

**Acceptance criteria:**

- When a keyboard-first reader navigates the roster, filters contributions, expands sources and prepares a question, then all controls are reachable with visible focus and focus is preserved during live updates.
- When the browser uses reduced motion or a narrow viewport, then motion is suppressed, the desktop rails reflow to a conversation-first layout at the reviewed widths and the interface remains usable at 320 CSS pixels.
- When automated accessibility checks run, then WCAG 2.2 AA keyboard, contrast and axe checks pass. The VoiceOver and Orca walkthroughs are optional.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2, 3)

### T119: Create the Cargo workspace root and domain crate skeleton

**Feature:** F001
**Priority:** high
**Type:** feature
**Likely files:** Cargo.toml, crates/terminalq-domain/Cargo.toml, crates/terminalq-domain/src/lib.rs

Establish the Rust workspace with glob-discovered crates and a domain crate independent of HTTP, browser rendering and bot harnesses.

**Acceptance criteria:**

- When a clean checkout runs workspace discovery, then the Cargo workspace discovers the domain crate without predecessor source, plugin packages, Claude Code or an MCP client.
- When the domain crate is compiled, then it contains no HTTP, browser-rendering or bot-harness dependency; a missing member or invalid manifest fails the build.

**Verification:**

- `cargo test --locked -p terminalq-domain` (covers 1, 2)

### T120: Add the store and runtime crate skeletons

**Feature:** F001
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-store/Cargo.toml, crates/terminalq-store/src/lib.rs, crates/terminalq-runtime/Cargo.toml, crates/terminalq-runtime/src/lib.rs
**Dependencies:** T119

Add the store and runtime workspace crates with buildable library targets.

**Acceptance criteria:**

- When the workspace builds, then the store and runtime crates compile as independent library targets through the root workspace.
- When the crates are tested, then both pass their startup tests and an invalid or missing crate target fails the workspace check.

**Verification:**

- `cargo test --locked -p terminalq-store` (covers 1, 2)
- `cargo test --locked -p terminalq-runtime` (covers 1, 2)

### T121: Add the API and CLI crate skeletons

**Feature:** F001
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-api/Cargo.toml, crates/terminalq-api/src/lib.rs, crates/terminalq-cli/Cargo.toml, crates/terminalq-cli/src/main.rs
**Dependencies:** T119, T120

Add the Axum API library and the `tq` command-line binary skeleton.

**Acceptance criteria:**

- When the workspace builds, then the API library and `tq` binary compile against the domain, store and runtime crates.
- When either crate is tested, then its build and unit tests fail on a broken target rather than silently skipping compilation.

**Verification:**

- `cargo test --locked -p terminalq-api` (covers 1, 2)
- `cargo test --locked -p terminalq-cli` (covers 1, 2)

### T122: Scaffold the React browser package and CI workflow

**Feature:** F001
**Priority:** high
**Type:** feature
**Likely files:** apps/web/package.json, apps/web/tsconfig.json, apps/web/vite.config.ts, apps/web/index.html, apps/web/src/main.tsx, .github/workflows/ci.yml
**Dependencies:** T121

Create the Vite React 19 TypeScript browser package and the continuous-integration workflow that builds the workspace and browser checks.

**Acceptance criteria:**

- When a clean checkout installs and typechecks, then the browser package builds without predecessor source or plugin packages.
- When CI runs, then it executes the Rust workspace tests and browser typecheck and fails when either build or typecheck is broken.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2)

### T123: Author the room-native OpenAPI contract, SSE definitions and validator script

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** contracts/openapi.yaml, contracts/events.yaml, contracts/validate.py, scripts/validate-contracts

Define the interface before implementation and make invalid contract syntax fail non-zero.

**Acceptance criteria:**

- When a developer reads the contract, then OpenAPI 3.1 defines versioned REST operations for authentication, health, current identity, room discovery, room snapshots, scripted demonstration submission, user preferences, RFC 9457 problems and SSE delivery.
- When SSE definitions are inspected, then canonical event names, identifiers, ordering, payload schemas, heartbeat framing and reset behavior are defined independently of ordinary JSON responses.
- When the contract or SSE definitions are invalid, then the validation script exits non-zero; additive v1 changes are allowed while breaking changes require a new interface version.

**Verification:**

- `./scripts/validate-contracts` (covers 1, 2, 3)

### T124: Author golden REST response examples for the contract

**Feature:** F002
**Priority:** high
**Type:** feature
**Likely files:** contracts/examples/health.json, contracts/examples/session.json, contracts/examples/rooms.json, contracts/examples/room-snapshot.json, contracts/examples/submission.json, contracts/examples/problem.json
**Dependencies:** T123

Add validated golden payloads for the public REST surface.

**Acceptance criteria:**

- When the contract validator runs, then every golden REST example validates against its OpenAPI schema.
- When an example omits a required field or changes a declared type, then validation exits non-zero and identifies the invalid example.

**Verification:**

- `./scripts/validate-contracts` (covers 1, 2)

### T125: Record the SSE transcript, traceability matrix and contract provenance

**Feature:** F002
**Priority:** high
**Type:** feature
**Likely files:** contracts/examples/events.stream.txt, contracts/contract-matrix.md, docs/contract-decisions.md
**Dependencies:** T123

Capture a complete SSE transcript and record how predecessor obligations were retained, revised or retired.

**Acceptance criteria:**

- When the SSE transcript validates, then it includes ordered frames, identifiers, heartbeat framing and reset behavior.
- When the traceability matrix and provenance decisions are checked, then each relevant predecessor obligation is marked retained, revised or retired and every shipping capability maps to a contract operation or event, fixture and acceptance outcome.

**Verification:**

- `./scripts/validate-contracts` (covers 1, 2)

### T126: Persist per-user last selected room and authorize reopen

**Feature:** F003
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-store/src/preferences.rs, crates/terminalq-api/src/routes.rs, crates/terminalq-api/tests/preferences_tdd.rs
**Dependencies:** T103, T110, T111

Store navigation state on the user rather than in a process-wide conversation and return only authorized rooms.

**Acceptance criteria:**

- When an authorized user reopens after restart, then the API returns the previous authorized room and saved briefing identifiers, content and evidence.
- When the previous room is no longer authorized or accessible, then the API returns a safe unavailable outcome without exposing private content.

**Verification:**

- `cargo test --locked -p terminalq-api --test preferences_tdd` (covers 1, 2)

### T127: Restore the last selected authorized room in the browser

**Feature:** F003
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/hooks/useLastRoom.ts, apps/web/tests/last-room.test.ts
**Dependencies:** T122, T126

Restore user navigation in the browser from the server preference without inventing state.

**Acceptance criteria:**

- When the user reopens the application, then the browser opens the last authorized room and preserves its saved briefing, evidence and identifiers without regenerating it.
- When the saved room is unavailable or unauthorized, then the browser shows a safe empty or unavailable state and clears stale protected content.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T128: Rebuild the Night Wire visual shell and first paint

**Feature:** F005
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/styles/tokens.css, apps/web/src/styles/global.css, apps/web/src/App.tsx, apps/web/src/components/NightWireShell.tsx, apps/web/tests/shell.test.tsx, apps/web/public/fonts/
**Dependencies:** T122, T106

Establish the shared amber-on-carbon editorial shell, self-hosted typography and first-paint loading behavior.

**Acceptance criteria:**

- When the browser first paints, then the Night Wire masthead, carbon shell, bone reading text, amber accent and accessible loading placeholders render independently of data readiness.
- When required fonts or shell assets fail to load, then the shell remains usable and reports the failure without blocking the reading surface.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T129: Implement empty, interrupted, unavailable and partial-panel recovery states

**Feature:** F005
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/components/LoadingState.tsx, apps/web/src/components/ErrorState.tsx, apps/web/tests/states.test.tsx
**Dependencies:** T128

Make loading, empty, interrupted, unavailable and partially loaded states distinguishable with recovery actions.

**Acceptance criteria:**

- When data is empty, populated, interrupted, unavailable or partially loaded, then each state is distinguishable and offers an appropriate recovery action.
- When an optional panel fails, then the working wire remains visible and the panel exposes a panel-specific retry without replacing the whole room.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)


## Edge Cases & Failure Modes

- An unavailable live dependency produces an explicit unconfigured or degraded state, never synthetic holdings presented as live data.
- A failed optional panel retains the working wire and exposes a panel-specific retry. Session failure blocks private content until access is restored.
- An unsupported synthetic question returns an honest scope explanation rather than fabricated analysis.
- A lost acknowledgement permits safe retry. A competing update presents a conflict and preserves the user's pending input.
- An inaccessible or corrupted store stops writes and offers recovery guidance. Startup never silently replaces it.
- Expired authorization terminates protected delivery; cached private content is cleared when the authenticated identity changes.

## Acceptance Criteria

- When a clean installation starts without the predecessor repository, provider keys or external runtime connectivity, then the browser opens a usable, visibly labelled synthetic Night Wire room.
- When the same scripted journey runs from equivalent clean stores, then persisted snapshots and ordered event transcripts match, and external network monitoring records no outbound requests.
- When a reader submits a supported demonstration prompt, then filing progress resolves into attributed contributions, an inspectable synthesis, linked dissent and expandable evidence.
- When the application restarts after a committed briefing, then the authorized reader can reopen it with the same content, identifiers and evidence.
- When execution stops during a transaction or after commit but before acknowledgement, then recovery exposes neither a partial mutation nor a duplicate result.
- When a client reconnects after missed events, replay expiry or stream unavailability, then replay or polling restores the authoritative state without missing or duplicated contributions.
- When independent test identities request each other's private snapshots, mutations or event history, then unauthorized data remains inaccessible.
- When live mode lacks its dependencies, then the interface reports that condition without reading the synthetic store or displaying demonstration content.
- When a migration fails, then the prior store remains recoverable and restoration reproduces its committed state and history.
- When browser journeys run at the reference desktop, intermediate and mobile widths of 1440, 960 and 390 pixels, then reviewed screenshots preserve Night Wire's hierarchy, keyboard and accessibility checks pass, and the interface reflows at 320 CSS pixels.
- When CI exercises the application, then specification validation, generated-type checks, backend contract tests, migration tests, SSE recovery tests and Playwright journeys against the real synthetic backend pass.

## Risks

- **Overgeneralizing the foundation:** Keep the shared schema focused on identity, rooms, contributions, artifacts and delivery. Use Night Wire to verify usefulness.
- **Mistaking a demonstration for working intelligence:** Label scripted behavior throughout the experience and reject unsupported analysis explicitly.
- **Visual regression into generic chat:** Review the first viewport, dispatch rail, typography and visible disagreement against the design provenance.
- **Local data loss or disclosure:** Require isolation, interrupted-write and restore evidence before expanding distribution.

## Rollout, Observability & Rollback

Release first to local contributors and pilot users in synthetic mode. Establish browser and contract verification before enabling live integrations or considering packaging.

Record local, redacted diagnostics for startup stage, application and schema versions, mode, request duration, migration outcome, event lag, replay resets and recovery failures. Exclude conversation text, holdings, credentials and private source payloads.

Block promotion on any failed acceptance criterion. Halt rollout on ownership leakage, synthetic-to-live contamination, lost committed state or unrecoverable migration failure.

Before upgrades, create and verify a consistent private SQLite backup. Roll back using the matching application release and verified pre-upgrade store, preserving the upgraded store separately for recovery. Never silently downgrade a newer schema or discard post-upgrade work.

## Decisions

- D001: Stack: Rust Cargo workspace (Axum, Tokio, SQLite WAL, SQLx migrations) backend with a React 19 + TypeScript + Vite browser application; the interface remains OpenAPI 3.1 + SSE.
- D002: The first release is a local-first browser application served on 127.0.0.1 (`tq setup`, `tq start`, `tq diagnose`); hosted deployment is out of scope. Native desktop packaging is deferred; the later native client direction is GPUI, not Tauri.
- D003: `tq start` authenticates the local browser session by exchanging a one-time bootstrap secret for an HttpOnly, SameSite=Strict cookie; no long-lived bearer token is embedded in browser assets.
- D004: Single local owner at launch; object ownership and multi-principal isolation are modeled and tested from day one.
- D005: One shared amber-on-carbon editorial shell applies to all rooms; TerminalQ is a rooms workspace with Night Wire as the first finance profile and finance panels profile-specific.
- D006: Initial qualification covers desktop Chromium-based browsers (Chrome/Edge) and Firefox on macOS and Linux; mobile responsive behavior is best-effort.
- D007: The initial Night Wire profile includes Mandate, Book, Ledger, the verdict/dissent strip and watchlist.
- D008: Under the 2026-12-30 owner decision, macOS VoiceOver and Linux Orca walkthroughs in Chromium and Firefox are optional. Record only observed results. Automated accessibility checks remain required.
- D009: Keep the TerminalQ application name; Night Wire remains the first room profile.
- D010: Release targets: startup ≤5s cold, first paint ≤2s, crash recovery ≤30s, a 2-week pilot, and event retention ≥24h / 10,000 events.
