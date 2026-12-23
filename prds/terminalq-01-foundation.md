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

## Open Questions

- Which financial panels belong in the initial Night Wire profile: Mandate, Book, Ledger, verdict strip and watchlist? Recommend retaining the briefing, dissent and evidence hierarchy while making financial context panels profile-specific.
- Which accessibility platforms and screen-reader/browser combinations require recorded manual verification?
- Should TerminalQ remain the application name and Night Wire the first room profile, or should the standalone product adopt a new identity?
- What startup, first-paint, recovery, pilot completion and event-retention targets should govern release approval, and over what measurement period?

## Decisions

- D001: Stack: Rust Cargo workspace (Axum, Tokio, SQLite WAL, SQLx migrations) backend with a React 19 + TypeScript + Vite browser application; the interface remains OpenAPI 3.1 + SSE.
- D002: The first release is a local-first browser application served on 127.0.0.1 (`tq setup`, `tq start`, `tq diagnose`); hosted deployment is out of scope. Native desktop packaging is deferred; the later native client direction is GPUI, not Tauri.
- D003: `tq start` authenticates the local browser session by exchanging a one-time bootstrap secret for an HttpOnly, SameSite=Strict cookie; no long-lived bearer token is embedded in browser assets.
- D004: Single local owner at launch; object ownership and multi-principal isolation are modeled and tested from day one.
- D005: One shared amber-on-carbon editorial shell applies to all rooms; TerminalQ is a rooms workspace with Night Wire as the first finance profile and finance panels profile-specific.
- D006: Initial qualification covers desktop Chromium-based browsers (Chrome/Edge) and Firefox on macOS and Linux; mobile responsive behavior is best-effort. Manual screen-reader/browser combinations remain open.
