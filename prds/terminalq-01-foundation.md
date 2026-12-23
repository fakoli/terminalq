# Project: TerminalQ Standalone — App Foundation & Night Wire Rebuild

## Summary

Build TerminalQ as an independently runnable, local-first browser application in a new repository. Recreate Night Wire’s visual identity around a durable, ownership-aware foundation that supports the subsequent multi-bot room experience. This foundation precedes and enables Rooms & Conversation, Bot Execution, and Services & Memory.

No implementation from the old plugin repository survives. Its mockup, REST/SSE contract, and backend documents are design provenance, not compatibility commitments. This PRD supersedes the migration, shared-core reuse, MCP, and Claude Code constraints in TQ-023, TQ-024, and TQ-025.

The deliverable is a working application: supported installation and startup, an authenticated local owner, a rebuilt desk shell, deterministic synthetic content, durable preferences, and verified recovery. It does not claim that room collaboration or live bot execution is complete.

## Problem Statement & Why Now

The existing design assumes a singleton financial desk, fixed specialist roster, and one-question workflow. Those assumptions cannot safely underpin independent rooms, user-owned services, or concurrent bot work.

The design also contains conflicting foundations: synthetic mode bypasses persistence; authentication lacks a complete contract; global events lack ownership boundaries; and in-memory notification delivery can miss committed changes.

A fresh application boundary lets the team resolve these issues before implementing rooms. Night Wire supplies a recognizable visual language, while a new contract and durable service establish consistent behavior across later PRDs.

## Target Users & Journeys

- **Local owner:** installs the application, starts synthetic mode without provider credentials, opens the browser, and sees clearly labelled demo content.
- **Returning user:** restarts the application and recovers saved preferences and authorized content without restarting completed work.
- **Reader:** inspects an attributed artifact, expands its evidence, and distinguishes dissent, unavailable data, and synthetic content.
- **Developer or maintainer:** runs documented checks, diagnoses a failed startup, and restores a verified backup without exposing private content.

Financial research is the initial design reference. Whether it defines the launch audience remains an owner decision.

## Goals

- A clean checkout installs, starts in labelled synthetic mode, and displays the browser shell without provider keys or the old plugin.
- A returning user restarts the service and finds saved preferences, acknowledged state, and authorized artifacts intact.
- Every panel renders loading, empty, partial, denied, and error states; derived values and evidence come from the server.
- A synthetic browser run exercises the real database, authentication, migrations, snapshots, and SSE without network access.
- Later PRDs build rooms, execution, and services on shared identity, event, error, and storage contracts without redefining them.

## Non-Goals

Plugin compatibility, old-code migration, MCP delivery, Claude Code integration, desktop packaging, cloud hosting, distributed operation, trading, and money movement are excluded.

Room creation and invitations belong to Rooms & Conversation. Bot scheduling and tool execution belong to Bot Execution. Service connections, memory controls, and delegated permissions belong to Services & Memory. This foundation supplies their shared boundaries without implementing placeholder versions of those features.

## Success Metrics & KPIs

Release evidence records clean installation and synthetic startup outcomes, contract conformance, generated-type drift, restart consistency, replay correctness, backup restoration, and accessibility results.

Measure startup-to-shell, startup-to-usable-content, local API latency, and commit-to-display delay with build, platform, fixture, and storage conditions attached. The old documents’ latency and retention numbers are not accepted targets for this application.

Performance thresholds and the supported platform matrix require owner approval. Correctness gates are categorical: failed acceptance criteria block completion and cannot be reclassified as deferred work.

## Requirements

- R001: The application installs and runs from a new repository with fresh implementation, manifests, configuration, and tests. It requires neither the old checkout nor Claude Code.

- R002: The repository records adopted design references and attribution, distinguishing retained visual principles from superseded plugin, singleton-desk, and migration obligations.

- R003: A fresh OpenAPI 3.1 contract defines the application’s own `/api/v1`, including bootstrap, identity, preferences, snapshots, events, errors, and readiness. Examples, generated client types, and a requirement-to-test matrix remain synchronized.

- R004: Setup establishes a durable local-owner identity. Human, bot, session, resource, and execution identifiers have distinct meanings; display names and browser sessions never substitute for ownership.

- R005: Every protected read, mutation, snapshot, and event delivery checks the authenticated principal’s access. Resources carry ownership or explicit scope; absent scope fails closed. Authentication failures and denied access have documented responses.

- R006: SQLite migrations create and upgrade the real store in both modes. State, resource revision, idempotency result, and corresponding durable events commit atomically before success is acknowledged.

- R007: Conflicting edits use version preconditions. Retried mutations use atomically claimed idempotency keys scoped to principal, operation, and resource context. Reusing a key with different content returns a conflict.

- R008: SSE provides stable event IDs, scope, resource revisions, UTC timestamps, actor identity, and applicable causal references. Delivery is at least once; clients deduplicate by event identity without discarding distinct events sharing a revision.

- R009: Snapshots include replay watermarks. Snapshot-to-stream handoff cannot lose intervening changes. Expired cursors trigger explicit reset and resnapshot; polling recovers the same authorized state.

- R010: Committed events remain discoverable after a crash between persistence and notification. Restart preserves acknowledged changes; replay reconstructs public state without executing tools or external actions.

- R011: Failures return RFC 9457 problems with stable codes, safe explanations, and correlation references. Validation, conflict, authentication, authorization, request limits, unavailable storage, and internal errors are represented without leaking submitted secrets or internal traces.

- R012: The rebuilt shell preserves amber-on-carbon, the amber masthead, square marks, hairline divisions, dispatch rail, and distinct editorial, conversational, and data typography. Navigation and an inspector frame the central wire without requiring a fixed bot roster.

- R013: First paint renders the shell independently of optional panels. Loading, empty, partial, disconnected, denied, and failed states remain distinguishable; retries preserve unsaved input. An empty live store never displays demo holdings.

- R014: Counts, financial calculations, cap status, verdicts, mandate summaries, and target text come from the server wherever displayed. The browser only formats presentation; artifacts expose stable evidence references and freshness.

- R015: All controls support keyboard use, visible focus, semantic labels, non-color status cues, and reduced motion. Narrow layouts prioritize the wire, preserve drafts and reading position, and keep actions reachable.

- R016: Synthetic mode boots without provider keys, blocks external network access, uses isolated storage, and exercises production authentication, migrations, transactions, snapshots, and SSE. Fixed inputs, clocks, identifiers, and event ordering reproduce equivalent state.

- R017: Mode selection is explicit and visible. Live mode reports unconfigured capabilities without substituting synthetic content. Ambient credentials cannot activate providers or paid execution; this foundation makes no model calls.

- R018: Supported short commands cover setup, start, diagnose, backup, and restore. Setup owns configuration and local assets. Diagnostics expose version, mode, schema, readiness, and safe corrective guidance without printing credentials or private content.

- R019: Consistent backups preserve database state and required artifacts. Restore validates compatibility and integrity before activation, preserves the existing installation, and leaves credentials outside the archive.

- R020: Delivery requires contract and type checks, transactional concurrency checks, isolation checks, migration and restoration checks, transport recovery checks, and browser acceptance against the actual synthetic backend.

## Architecture & Technical Constraints

Use a browser client and a local application service backed by SQLite. Keep transport, domain operations, persistence, and external adapters separate within the application; separate deployable services are unnecessary.

React/TypeScript and FastAPI/Pydantic are the recommended implementation baseline from the design provenance. New code and dependency pins must be independently established. Contracts precede implementation; generated clients must not introduce a competing schema.

Use short SQLite transactions, foreign-key enforcement, and WAL-compatible backup procedures. Choose and document durability settings consistent with acknowledged-write guarantees. External work occurs outside transactions. A durable event reader, rather than an in-memory notification alone, drives delivery.

The foundation owns identity primitives and owner-scoped authorization enforcement. Services & Memory extends these with grants and revocation; Rooms & Conversation supplies membership semantics. Agree those interfaces before stabilizing shared schemas. Foundation acceptance uses owner-scoped preferences and persisted demo artifacts, without inventing temporary room APIs.

Bind locally, authenticate by default, validate Host and origin, protect state files, and render content safely. Bundle fonts and assets locally. Never embed tokens in frontend bundles or URLs, load the old shared environment file, or place provider secrets in application records.

## Edge Cases & Failure Modes

A missing optional panel produces a local error, while failed authentication prevents private content display. Losing the connection preserves drafts and marks cached content as stale.

Disk exhaustion or lock contention must not yield a success response for an uncommitted mutation. An unsupported schema stops writable startup without modifying the database.

Slow event consumers reconnect through replay or reset. Permission changes apply to replay and live delivery, including queued events. Restored stores invalidate incompatible cursors and client caches.

Synthetic identifiers remain distinct for repeated actions within a run. Determinism means reproducible input sequences, not collapsing repeated requests into one resource.

## Acceptance Criteria

- When a clean installation starts synthetic mode without provider credentials, then the authenticated browser application opens with local assets and labelled synthetic content.
- When external networking is blocked, then synthetic boot and browser acceptance still pass through the real database and service.
- When a preference change succeeds and the service restarts, then its value, revision, and event remain consistent.
- When concurrent edits or duplicate submissions occur, then conflicts are explicit and accepted mutations appear only once.
- When the service stops after commit but before notification, then reconnecting clients recover the committed change.
- When replay is duplicated, interrupted, or unavailable, then snapshot recovery produces the same authorized state without repeating actions.
- When a principal lacks access, then REST, snapshots, replay, and live events disclose no protected content.
- When a panel fails or live data is absent, then the shell remains usable and displays no invented financial data.
- When artifacts render, then derived values match server responses and evidence expansion preserves attribution and freshness.
- When keyboard, reduced-motion, narrow-layout, zoom, and screen-reader checks run, then all foundation actions remain understandable and operable.
- When migration or restore fails validation, then activation stops and the prior state remains recoverable.
- When live mode has no configured integrations, then diagnostics identify unavailable capabilities without making model calls or switching modes.

## Risks

- The financial mockup could dictate a singleton architecture; keep finance-specific panels separate from identity and navigation.
- A polished demo could imply live capability; persistent mode labels and separately recorded qualification prevent that confusion.
- Shared ownership and event schemas can diverge across PRDs; review their contracts together before dependent implementation begins.
- Recovery promises can exceed tested durability; record interruption conditions and restore evidence precisely.

## Rollout, Observability & Rollback

Deliver the synthetic browser foundation first. Qualification & Release records build, contract revision, fixture revision, environment, and acceptance evidence before dependent capabilities activate.

Observe readiness, transaction failures, migration outcomes, replay resets, event lag, and rendering failures through local diagnostics. Exclude content, credentials, and raw provider payloads from operational logs.

Before upgrades, capture a consistent backup and record schema compatibility. Roll back the binary only when the schema remains compatible; otherwise restore the verified checkpoint into separate storage and preserve newer data for recovery. Failed acceptance blocks rollout.

## Open Questions

- Is launch finance-first or a general rooms workspace? Recommend finance-first workflows with domain-neutral room foundations.
- Which financial panels must ship: Book, Mandate, Ledger, verdicts, and scenario starters? Recommend evidence inspection universally; select financial panels explicitly.
- Which operating systems, browsers, and assistive technologies define the initial support matrix?
- Is the first release limited to a local owner, or must it include shared human rooms?
- Should desktop packaging follow browser acceptance, and which distribution format should be evaluated then?
- Is TerminalQ the permanent product name, with Night Wire as its visual identity?
- What measured performance thresholds, replay retention, idempotency retention, and backup retention should gate release?