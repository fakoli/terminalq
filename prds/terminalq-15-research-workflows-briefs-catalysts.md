# Project: TerminalQ Standalone — Slash Research Workflows, Compiled Briefs, Thesis Journal & Catalyst Heartbeats

**Depends on PRDs:** terminalq-12-open-financial-data-engines, terminalq-13-local-quant-and-visual-workbench, terminalq-14-local-document-vault

## Summary

Turn TerminalQ's `$0/month` native Rust data engines (PRD 12), quant/visual workbench (PRD 13), and local document vault (PRD 14) into a cohesive daily research operating system: **keyboard-first composer `/` slash workflows** (`/brief`, `/compare`, `/earnings`, `/macro`), **one-click compiled Investment Briefs with offline Markdown & clean print/PDF export** (auto-redacted by default on shared rooms), a **living Thesis & Decision Journal** backed by local SQLite, and a **local Catalyst Calendar wired to per-bot Heartbeat schedules**—auto-enabled on owner-private rooms with **`22:00–07:00` quiet hours** and upstream daily budget guards, and opt-in on shared rooms.

Every workflow stays transparent inside the room chat (full tool receipts, conflict flags, and visible `VIGIL` dissent), runs on local inference and open primary data (`$0/month` recurring data cost, zero external cloud storage), and enforces fail-closed privacy rules across rooms and exports.

## Problem Statement & Why Now

Even with strong primary-source, quant, and document engines, repeating daily research manually creates friction:

1. **Multi-step prompting overhead:** Analysts repeatedly type boilerplate instructions to get `MARA`, `QUILL`, `LEDGER`, and `VIGIL` to sweep a ticker, compare peers, preview earnings, or check macro conditions.
2. **No structured deliverable export:** Multi-turn room threads are awkward to hand off as a clean, versioned Investment Memo without risking accidental inclusion of owner-private holdings or documents.
3. **No closed-loop accountability:** Without a dated Thesis & Decision Journal tracking stances and invalidation triggers, teams cannot revisit whether past calls aged well.
4. **Reactive-only research:** Without a Catalyst Calendar driving polite Heartbeat schedules, pre-market and T-48h pre-earnings prep requires remembering to ask manually.

## Target Users & Journeys

- **Analyst running a morning sweep:** Types `/brief NVDA` or `/compare NVDA AMD SOXX` in the composer, picks the workflow from the accessible `/` menu, observes the specialist swarm run with live progress and tool receipts, and reviews `ATLAS`'s synthesis alongside `VIGIL`'s dissent.
- **Portfolio manager compiling a memo:** Clicks **Compile Brief** → exports clean Markdown or prints to PDF with structured sections (Verdict, Bull Case, Dissent/Bear Case, Key Numbers Table, Cited Sources, Open Risks), with owner-private holdings and documents automatically redacted on shared rooms.
- **Investor tracking convictions over time:** Records a `Hold` or `Trim` thesis entry with reference price, invalidation trigger, and 30-day review date; when the review date arrives, the Inspector flags it and authorized bots recall the prior thesis through `04-memory-services`.
- **Owner using automated quiet-hours prep:** On **owner-private rooms**, Catalyst Heartbeats are auto-enabled with **`22:00–07:00` quiet hours** and upstream daily budget guards; on **shared rooms**, Catalyst Heartbeats stay strictly **opt-in**.

## Goals

- Create accessible, keyboard-navigable `/` slash workflows (`/brief`, `/compare`, `/earnings`, `/macro`) orchestrated transparently through the Desk Chief and specialist swarm.
- Create versioned, evidence-grounded **Compiled Brief** artifacts with `$0` offline Markdown download and broadsheet `@media print` PDF export that automatically redact unapproved owner-private data.
- Record a local SQLite **Thesis & Decision Journal** linking dated calls, invalidation triggers, and review dates back to rooms and brief versions with authorized bot recall.
- Wire a local **Catalyst Calendar** (PRD 12 official schedules + honestly labeled SEC filing-cadence estimates + optional BYO calendar) to per-bot **Heartbeat** runners—auto-enabled on owner-private rooms (`22:00–07:00` quiet hours + budget guards) and opt-in on shared rooms.

## Non-Goals

- Unattended trade execution, automated investment advice, or silent bypass of `04-memory-services` disclosure approvals.
- Paid PDF-rendering SaaS, headless-browser export servers, or paid earnings-calendar subscriptions (optional BYO calendar stays opt-in).
- Bypassing quiet hours, rate limits, or upstream politeness ceilings during scheduled Heartbeat sweeps.
- Breaking changes to `/api/v1` or modifying `contracts/v1-baseline.json`.

## Success Metrics & KPIs

- **Workflow repeatability:** 100% of `/brief`, `/compare`, `/earnings`, and `/macro` runs execute the documented specialist tool plan, surface conflicts first, preserve `VIGIL`/steward dissent, and complete deterministically in synthetic mode with zero network calls.
- **Export safety:** 0 unapproved owner-private portfolio rows or `owner_private` document excerpts present in exported Markdown/PDF briefs for shared rooms.
- **Thesis traceability:** 100% of journal entries link to valid immutable room/brief revisions with RFC3339 UTC timestamps and exact server-stored reference figures.
- **Scheduler politeness & defaults:** 0 Heartbeat executions firing during `22:00–07:00` quiet hours or exceeding PRD 12 daily quotas; 100% auto-enabled default on owner-private rooms and opt-in default on shared rooms.

## Requirements

- R001: Add an accessible, keyboard-navigable `/` slash-command picker inside `RoomComposer.tsx` supporting `/brief <TICKER>`, `/compare <T1> <T2...>`, `/earnings <TICKER>`, and `/macro` with clean inline validation for missing/invalid ticker arguments without swallowing ordinary prose or URLs.
- R002: Execute slash workflows strictly on the server via the existing Desk Chief + specialist swarm scheduler (`crates/terminalq-runtime/` & `crates/terminalq-api/`), composing PRD 12 primary-source tools, PRD 13 `terminalq-finance` calculators, and PRD 14 `document_retrieve`—emitting transparent per-specialist tool receipts, conflict-first Ledger rows, and visible dissent.
- R003: Provide a one-click **Compile Brief** endpoint and UI action generating a versioned, immutable `CompiledBrief` artifact in local SQLite (`Verdict`, `Bull Case`, `Dissent / Bear Case`, `Key Numbers Table`, `Cited Sources`, `Open Risks`, `License & Disclaimers`) grounded strictly in room-visible evidence and prior version lineage.
- R004: Provide `$0` offline **Export Markdown** download and clean print-stylesheet **Export PDF** (`@media print` layout matching broadsheet editorial clarity, zero external rendering service) that automatically exclude or redact owner-private portfolio positions and `owner_private` document excerpts on shared rooms unless explicitly approved via `04-memory-services`.
- R005: Create a local SQLite **Thesis & Decision Journal** (`thesis_entries`) recording dated stance (`Watch`, `Hold`, `Trim`, `Pass`), ticker/topic, server-verified reference price/date, thesis summary, explicit invalidation trigger, target review date (RFC3339 UTC), and linked room/brief artifact ID. Expose strictly additive CRUD/list endpoints under `/api/v1/rooms/{room_id}/theses` with `member_access.rs` scoping.
- R006: Display due-for-review thesis entries in the Inspector **Overview** tab and allow authorized bots to recall prior room theses via `04-memory-services` when executing `/brief` or `/earnings` for the same ticker—highlighting what changed since the prior stance.
- R007: Build a local **Upcoming Catalysts** feed combining official Federal Reserve FOMC and BLS release schedules (PRD 12), estimated next-filing windows derived from historical SEC EDGAR 10-Q/10-K/8-K filing cadences (explicitly labeled `"estimated_from_filing_history"`), and optional opt-in BYO calendar dates for room-explicitly watched tickers—and for portfolio-held tickers **only** after the room's PRD 13 **Allow bots to read portfolio** `ServiceBinding` grant is explicitly enabled.
- R008: Wire the **Upcoming Catalysts** feed into TerminalQ's existing per-bot **Heartbeat** scheduler—**auto-enabled for newly created owner-private rooms** using only public/macro schedules and room-explicitly watched tickers until portfolio bot-read access is granted, with **`22:00–07:00` quiet hours** evaluated in a persisted, IANA-validated owner timezone setting (defaulting to `UTC` when unset, handling DST spring-forward/fall-back transitions deterministically against UTC catalyst timestamps) and upstream daily budget guards. Keep Catalyst Heartbeats **opt-in (disabled by default) on newly created shared rooms and on pre-existing rooms during upgrade migration** so background runs never start unexpectedly. Enforce deduplication per catalyst event, graceful `deferred_quiet_hours` / `deferred_budget` recording, and `$0` paid-spend enforcement.

## Architecture & Technical Constraints

- All workflow planning, compilation, thesis storage, and catalyst scheduling run in safe Rust (`#![forbid(unsafe_code)]`, edition 2024, MSRV 1.85) backed strictly by local SQLite WAL.
- Strictly additive `/api/v1` contracts with RFC 9457 errors, `Cache-Control: no-store`, golden examples, and regenerated `apps/web/src/api/schema.d.ts` (`contracts/v1-baseline.json` untouched).
- Preserve `DESIGN.md` flatness, WCAG 2.2 AA keyboard operation, RTL mirroring, and `320px`/`200%` zoom reflow on the `/` picker, Compiled Brief view, Thesis Journal panel, and Catalyst strip.
- Zero external notification, calendar, or PDF services; synthetic mode replays deterministic fixtures for every slash workflow and catalyst entry.

## Edge Cases & Failure Modes

- Typing a URL (`https://...`) or mid-sentence slash must never open the `/` command menu.
- Invalid tickers, empty `/compare` lists, or unsupported slash verbs must fail with HTTP `400 ValidationProblem` without spawning partial specialist turns.
- Exporting a brief from a shared room with unapproved owner-private holdings or `owner_private` documents must strip private rows/excerpts cleanly without leaking identifiers or counts.
- Catalyst windows landing inside `22:00–07:00` quiet hours or while an upstream daily quota is exhausted must record `deferred_quiet_hours` or `deferred_budget` and issue zero outbound requests.
- Service restarts or retries after a catalyst brief fires must never post duplicate room briefs.
- Read-only `viewer` accounts must be denied thesis mutations while retaining permitted read views.

## Acceptance Criteria

- When typing `/` at message start, then `/brief`, `/compare`, `/earnings`, and `/macro` appear with ARIA listbox/option semantics and full keyboard control; mid-sentence slashes or URLs leave the menu closed.
- When `/brief AAPL` or `/compare NVDA AMD` runs in synthetic mode, then deterministic specialist turns, receipts, and dissent complete with zero outbound network requests.
- When compiling and exporting a brief from a shared room containing unapproved owner-private holdings or documents, then zero private rows/excerpts appear in the artifact or Markdown export.
- When recording or updating a thesis entry, then timestamps normalize to RFC3339 UTC, artifact references are validated, and viewer roles are denied mutations.
- When a thesis's `target_review_at` is reached, then the Inspector surfaces it verbatim and authorized `/brief` runs cite the prior stance without leaking private-room entries.
- When deriving an estimated earnings window from prior filings, then output explicitly carries `confidence: "estimated_from_filing_history"` and never asserts a confirmed issuer date.
- When creating a **new** owner-private room, Catalyst Heartbeats default enabled (public/macro + watched tickers only until portfolio grant is enabled) with `22:00–07:00` quiet hours evaluated against the persisted IANA timezone (`UTC` fallback, deterministic DST handling); when creating a shared room or upgrading pre-existing rooms, Catalyst Heartbeats default disabled (opt-in).
- When a catalyst window opens during quiet hours or with an exhausted daily quota, then the run records `deferred_quiet_hours` or `deferred_budget` with zero outbound requests and deduplicates across restarts.

## Risks

- Automated Heartbeat sweeps across many watched tickers could consume BLS/EDGAR quotas prematurely; mitigate with strict budget checks, quiet-hours defaults, and deduplication keys.
- Historical SEC filing cadence estimates can shift around holidays or calendar changes; mitigate by labeling them explicitly as estimates rather than confirmed dates.
- Shared-room brief compilation could accidentally surface cached private facts; mitigate by enforcing fail-closed scope filtering at compilation time and testing with mixed private/shared fixtures.

## Rollout, Observability & Rollback

- Keep slash workflows and Compiled Brief exports wired cleanly into existing room views and run offline synthetic tests for all four workflows before enabling live runs.
- Record `deferred_quiet_hours`, `deferred_budget`, and deduplication hits cleanly in scheduler diagnostics (zero prompt text or secrets logged).
- Roll back any workflow, export, thesis, or catalyst feature independently via commit revert without altering existing room message transcripts.

## Decisions

- D001: **Workflows stay transparent inside chat:** Slash commands dispatch ordinary attributable room messages and specialist sweeps rather than hiding reasoning behind opaque single-shot prompts.
- D002: **Print stylesheet over headless PDF daemons:** Client-side `@media print` plus deterministic server-generated Markdown download delivers publication-grade offline exports with `$0` infrastructure.
- D003: **Honest filing-cadence estimates:** Without a paid earnings-calendar feed, next-earnings windows derived from prior SEC filing dates are explicitly tagged `estimated_from_filing_history`—never presented as confirmed issuer dates.
- D004: **Fail-closed redaction-by-default exports:** Every brief compiled or exported from a shared room strips owner-private holdings and `owner_private` document quotes automatically unless explicitly disclosure-approved.
- D005: **Owner-private vs. shared Catalyst Heartbeat defaults:** Auto-enable Catalyst Heartbeats on **newly created owner-private rooms** (public/macro + room-explicitly watched tickers only until PRD 13's portfolio grant is enabled) with **`22:00–07:00` quiet hours** evaluated in a persisted IANA timezone (`UTC` fallback, deterministic DST handling) and upstream daily budget guards; keep Catalyst Heartbeats **opt-in (disabled by default)** on **newly created shared rooms and pre-existing rooms on upgrade migration**.

## Features

### F001: Keyboard-First Composer Slash Research Workflows

Accessible `/` command picker and server-side workflow dispatcher for `/brief`, `/compare`, `/earnings`, and `/macro` across the specialist swarm.

**Requirements:** R001, R002

### F002: Compiled Investment Brief & Offline Markdown/PDF Export

Immutable versioned `CompiledBrief` artifact compiler plus offline Markdown download and broadsheet `@media print` PDF export with fail-closed redaction-by-default enforcement.

**Requirements:** R003, R004

### F003: Living Thesis & Decision Journal

Local SQLite conviction log with invalidation triggers, review dates, due-for-review Inspector cues, and authorized bot recall via `04-memory-services`.

**Requirements:** R005, R006

### F004: Local Catalyst Calendar & Polite Heartbeat Briefings

Official FOMC/BLS + estimated SEC cadence catalyst feed wired to per-bot Heartbeat runs (auto-enabled on owner-private rooms with `22:00–07:00` quiet hours; opt-in on shared rooms) with deduplication and rate-budget enforcement.

**Requirements:** R007, R008

## Tasks

### T1501: Add accessible slash-command picker to RoomComposer

**Feature:** F001
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/components/RoomComposer.tsx, apps/web/src/components/SlashCommandMenu.tsx, apps/web/tests/slash-workflows.test.tsx

Add keyboard-navigable `/` autocomplete (`ArrowUp`/`ArrowDown`/`Enter`/`Escape`) supporting `/brief`, `/compare`, `/earnings`, and `/macro` with inline syntax hints and non-interference with regular prose/paths/URLs.

**Acceptance criteria:**

- When typing `/` at message start, then all four research workflows appear with ARIA listbox/option semantics and full keyboard selection.
- When typing a URL or mid-sentence slash, then the slash menu stays closed.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T1502: Implement server-side slash workflow planner and synthetic fixtures

**Feature:** F001
**Priority:** high
**Type:** feature
**Dependencies:** T1503
**Likely files:** crates/terminalq-runtime/src/research_workflows.rs, crates/terminalq-runtime/src/lib.rs, crates/terminalq-api/src/research_workflows_api.rs, crates/terminalq-api/src/lib.rs

Translate validated slash invocations into explicit specialist sweep plans (`Mara`, `Quill`, `Ledger`, `Vigil` → `Atlas` synthesis) invoking PRD 12–14 tools in live mode and deterministic fixtures in synthetic mode.

**Acceptance criteria:**

- When `/brief AAPL` or `/compare NVDA AMD` runs in synthetic mode, then deterministic specialist turns, receipts, and dissent complete with zero outbound network requests.
- When an invalid ticker list or unsupported command is submitted, then the server rejects it with HTTP `400 ValidationProblem` without spawning partial turns.

**Verification:**

- `cargo test --locked -p terminalq-runtime research_workflows` (covers 1)
- `cargo test --locked -p terminalq-api research_workflows_api` (covers 1, 2)

### T1503: Add additive OpenAPI contracts for workflows, briefs, theses, catalysts, and Heartbeat config

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** contracts/openapi.yaml, contracts/examples/compiled-brief.json, contracts/examples/thesis-entry.json, contracts/examples/catalysts.json, apps/web/src/api/schema.d.ts

Declare strictly additive REST routes for slash-workflow invocation, compiling/exporting `CompiledBrief` artifacts, CRUD/list endpoints under `/api/v1/rooms/{room_id}/theses`, upcoming catalyst reads, and room Catalyst Heartbeat/timezone configuration with `Cache-Control: no-store`, RFC 9457 errors, golden examples, and regenerated browser types.

**Acceptance criteria:**

- When contract validators and compatibility checks run, then all checks pass with `contracts/v1-baseline.json` unchanged.
- When `check:types` runs, then generated declarations match `contracts/openapi.yaml` byte-for-byte.

**Verification:**

- `./scripts/validate-contracts` (covers 1)
- `./scripts/check-contract-compat` (covers 1)
- `npm --prefix apps/web run check:types` (covers 2)

### T1504: Build CompiledBrief compiler and redaction-safe Markdown/print exports

**Feature:** F002
**Priority:** high
**Type:** feature
**Dependencies:** T1503
**Likely files:** crates/terminalq-api/src/compiled_brief.rs, crates/terminalq-api/src/lib.rs, apps/web/src/components/CompiledBriefView.tsx, apps/web/src/nightwire/print.css, apps/web/tests/compiled-brief.test.tsx

Compile versioned `CompiledBrief` artifacts strictly from visible room evidence, serve deterministic Markdown downloads, and render a clean broadsheet `@media print` stylesheet auto-redacting unapproved owner-private data.

**Acceptance criteria:**

- When compiling and exporting a brief from a shared room containing unapproved owner-private holdings or documents, then zero private rows/excerpts appear in the artifact or Markdown export.
- When printing via browser print stylesheet, then navigation chrome, composer, and peek rails are hidden while headings, tables, dissent, and citations remain crisp.

**Verification:**

- `cargo test --locked -p terminalq-api compiled_brief` (covers 1)
- `npm --prefix apps/web test` (covers 2)

### T1505: Add local SQLite Thesis & Decision Journal and API

**Feature:** F003
**Priority:** high
**Type:** feature
**Dependencies:** T1503
**Likely files:** crates/terminalq-store/src/thesis_journal.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-api/src/thesis_api.rs, crates/terminalq-api/src/member_access.rs, crates/terminalq-api/src/lib.rs

Store dated stances (`Watch`/`Hold`/`Trim`/`Pass`), reference prices, invalidation triggers, review dates (UTC), and artifact links with owner/member-scoped `/api/v1/rooms/{room_id}/theses` endpoints denying mutations to viewer roles.

**Acceptance criteria:**

- When recording or updating a thesis entry, then timestamps normalize to RFC3339 UTC, artifact references are validated, and viewer roles are denied mutations.
- When `member_route_allowed` evaluates thesis endpoints, then access matches the room role contract cleanly.

**Verification:**

- `cargo test --locked -p terminalq-store thesis_journal` (covers 1)
- `cargo test --locked -p terminalq-api thesis_api` (covers 1)
- `sh scripts/check-member-access` (covers 2)

### T1506: Surface due-for-review theses and enable authorized prior-thesis bot recall

**Feature:** F003
**Priority:** medium
**Type:** feature
**Dependencies:** T1505
**Likely files:** apps/web/src/components/ThesisJournalPanel.tsx, apps/web/src/components/RoomInspector.tsx, apps/web/tests/thesis-journal.test.tsx, crates/terminalq-api/src/bot_tools_live.rs

Display due-for-review theses in Inspector **Overview** and feed authorized prior room theses via `04-memory-services` into `/brief` and `/earnings` runs so specialists highlight what changed.

**Acceptance criteria:**

- When a thesis's `target_review_at` is reached, then the Inspector surfaces it with verbatim server status and date.
- When running `/brief` on a ticker with a prior thesis in an authorized scope, then prior stance and invalidation trigger are cited verbatim without leaking private-room entries.

**Verification:**

- `npm --prefix apps/web test` (covers 1)
- `cargo test --locked -p terminalq-api thesis_api` (covers 2)

### T1507: Build local Catalyst Calendar feed from official schedules and SEC filing cadence

**Feature:** F004
**Priority:** medium
**Type:** feature
**Dependencies:** T1503
**Likely files:** crates/terminalq-live/src/catalysts.rs, crates/terminalq-live/src/lib.rs, crates/terminalq-api/src/catalysts_api.rs

Aggregate FOMC/BLS schedule dates (PRD 12), estimated next-filing windows computed from historical SEC 10-Q/10-K/8-K filing cadences (explicitly labeled as estimates), and optional opt-in BYO dates for watched/held tickers.

**Acceptance criteria:**

- When deriving an estimated earnings window from prior filings, then output explicitly carries `confidence: "estimated_from_filing_history"` and never asserts a confirmed issuer date.
- When serving catalyst endpoints, then all timestamps are stored and emitted in RFC3339 UTC.

**Verification:**

- `cargo test --locked -p terminalq-live catalysts` (covers 1, 2)

### T1508: Connect Catalyst Calendar to Heartbeat scheduler with quiet hours and room defaults

**Feature:** F004
**Priority:** medium
**Type:** feature
**Dependencies:** T1503, T1507
**Likely files:** crates/terminalq-runtime/src/scheduler.rs, crates/terminalq-api/src/heartbeat_catalysts.rs, crates/terminalq-api/src/member_access.rs, crates/terminalq-api/src/lib.rs

Auto-enable Catalyst Heartbeats on **newly created owner-private rooms** (public/macro + watched tickers only until PRD 13's portfolio bot-read grant is enabled) with **`22:00–07:00` quiet hours** evaluated against a persisted IANA timezone preference (`UTC` fallback, deterministic DST spring-forward/fall-back conversion); keep Catalyst Heartbeats **opt-in (disabled by default) on newly created shared rooms and pre-existing rooms on upgrade migration**. Enforce deduplication keys per catalyst event and `$0` paid-spend checks.

**Acceptance criteria:**

- When creating a new owner-private room, Catalyst Heartbeats default enabled (never reading portfolio holdings without PRD 13's grant); when creating a shared room or migrating pre-existing rooms, Catalyst Heartbeats default disabled.
- When a catalyst window opens during `22:00–07:00` quiet hours (including DST transitions in the configured IANA timezone) or while an upstream daily quota is exhausted, then the run records `deferred_quiet_hours` or `deferred_budget` and makes zero outbound requests.
- When a catalyst event has already fired for a room and bot, then restart/retry never posts duplicate briefs.

**Verification:**

- `cargo test --locked -p terminalq-runtime scheduler` (covers 1, 2, 3)
- `cargo test --locked -p terminalq-api heartbeat_catalysts` (covers 1, 2, 3)

### T1509: Build CatalystsPanel UI rendering server catalyst events verbatim

**Feature:** F004
**Priority:** medium
**Type:** feature
**Dependencies:** T1507
**Likely files:** apps/web/src/components/CatalystsPanel.tsx, apps/web/tests/catalysts-panel.test.tsx

Render upcoming FOMC/BLS releases, honestly labeled historical SEC filing cadence estimates, and optional BYO catalyst dates in the user's locale without client-side date forecasting.

**Acceptance criteria:**

- When rendered in `CatalystsPanel`, then estimated filing windows clearly display the server-provided estimate label and timestamps format cleanly in the user's locale.
- When no catalysts are available, then an honest empty state renders with zero invented dates.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)
