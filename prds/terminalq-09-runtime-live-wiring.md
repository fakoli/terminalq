# Project: TerminalQ Standalone — Live Runtime Wiring & Chat-Room Orchestration

**Depends on PRDs:** terminalq-06-night-wire, terminalq-07-live-intelligence, terminalq-08-spine-security-contracts

## Summary

Wire TerminalQ's landed runtime, lifecycle, live-intelligence, and privacy services into `tq start`, and implement the server-side Night Wire v2 chat-room semantics agreed under `D-C1`–`D-C3`: canonical `/api/v1/rooms/{room_id}/messages` addressing (`@BOT`, `@desk`, `coordinator_opt_in`), server-computed `CollapsedThreadSummary` (`default_collapsed: true`, parallel `wall_time_ms`), `unknown_mentions` pre-send warnings, row-aligned `RebriefComparisonSummary` deltas, and atomic `APPROVE ONCE` auto-resumption publishing follow-up contributions into the main chat stream. This PRD closes `TQ-104`, `TQ-105`, `TQ-106`, `TQ-113`, `TQ-114`, `TQ-116`, `TQ-117`, `TQ-118`, `TQ-121`, `TQ-127`, `TQ-128`, `TQ-129`, `TQ-130`, `TQ-131`, and `TQ-132`.

## Problem Statement & Why Now

The audit identified a recurring "landed library, unwired binary" gap across runtime and live crates:

- `TurnScheduler`, `RunExecutor`, tools, and cancel handles are never wired into `tq start` (`TQ-104`), and recovery/expiry/`PurgeWorker`/idempotency-pruning loops never start (`TQ-113`).
- `Mode::Live` unmounts durable SSE (`TQ-114`), hardcodes empty sources and `DenyAllDisclosureVerifier` (`TQ-106`), and splits portfolio persistence between CLI import and live API (`TQ-105`).
- Revoked `ServiceBinding` enforcement fails open on SQLite error (`TQ-117`), `FredMacroAdapter` rejects real FRED JSON and `"."` bank-holiday rows (`TQ-118`), retry budgets drift (`TQ-121`), and `MemoryStore::recall_memories` leaks cross-owner audit counts (`TQ-127`).
- Chat-room v2 contracts (`CollapsedThreadSummary`, `unknown_mentions`, `RebriefComparisonSummary`, `APPROVE ONCE` main-chat auto-resume) require server-computed fields so the browser performs zero domain math.

Wiring these services now turns TerminalQ from isolated passing modules into a complete, live, end-to-end multi-agent chat room.

## Target Users & Journeys

- **Owner using live or synthetic `#night-wire`:** Sends `@desk` to trigger a parallel specialist run and receives a collapsed `CollapsedThreadSummary` with parallel `wall_time_ms` and an inline `ATLAS` Brief card; sends `@VIGIL` for a direct 1-on-1 reply in main chat; approves a pending tax-lot card (`APPROVE ONCE`) and sees `VIGIL` auto-resume and post the follow-up contribution into main chat.
- **Mandate-driven analyst:** Changes `Risk Band` and receives a preserved `v1`, newly published `v2`, and row-aligned `RebriefComparisonSummary` delta table without destructive history loss.
- **Live-mode investor:** Runs `tq portfolio import`, restarts `tq start --mode live`, and observes identical imported holdings, real FRED observations, durable SSE events, and fail-closed revoked connector enforcement.

## Goals

- Return deterministic scheduled turns, startup recovery sweeps, temporary-room expiries, `PurgeWorker` execution, and idempotency pruning inside `tq start` with bounded cancellation.
- Display identical imported portfolio holdings, real FRED observations, and ordered durable SSE events across `Mode::Synthetic` and `Mode::Live`.
- Prevent fail-open revocation access, cross-owner memory recall leaks, unbounded SSE/live caches, and retry budget drift.
- Record server-computed `CollapsedThreadSummary`, `unknown_mentions`, `convened_via_desk`, `RebriefComparisonSummary`, and `APPROVE ONCE` main-chat resumption under `/api/v1`.

## Non-Goals

- Implementing React components, CSS styling, or Playwright visual baselines (owned by `terminalq-10-chat-room-ui-v2`).
- Bypassing explicit opt-in flags or introducing pay-per-token API calls by default.
- Adding trade execution, brokerage order submission, or external cloud storage.

## Success Metrics & KPIs

- `100%` of imported portfolio rows visible via `GET /api/v1/portfolio/imports/latest` and Night Wire after a full `tq start --mode live` restart.
- `0` fail-open service accesses when SQLite revocation lookups return an error.
- `0` cross-owner FTS5 matches or denied-audit count leaks from `MemoryStore::recall_memories`.
- `100%` of `@desk` runs populate `thread_summary` with `default_collapsed: true` and parallel `wall_time_ms` (never sum of specialist latencies).
- `100%` of `APPROVE ONCE` decisions resume blocked work atomically and record `published_contribution_id` in main chat.

## Requirements

- R001: Wire `TurnScheduler`, `RunExecutor`, tool executors, cancellation handles, startup recovery, temporary-room expiry sweeps, `PurgeWorker`, and idempotency pruning into `tq start`, cancelling timed-out futures cleanly (`TQ-104`, `TQ-113`, `TQ-129`).
- R002: Mount durable room/privacy SSE routing in `Mode::Live`, bound `LiveNightWireService` and `SseService` overflow maps, and add conservative exponential backoff (`250ms` to `15s` ceiling) + dead-letter telemetry after `10` consecutive failures to `EventDispatcher` (`TQ-114`, `TQ-116`, `TQ-128`, `D002`).
- R003: Unify portfolio persistence between CLI import and live API, preserve fractional shares in `content_sha256` and valuation, normalize mixed ISO 4217 currencies into the portfolio base currency via deterministic FX rates (recording optional `source_currency`, `source_market_value`, `fx_rate_applied`, and `fx_as_of` provenance), wire real live observation/disclosure adapters behind `TERMINALQ_LIVE_OPT_IN`, and standardize loopback validation (`TQ-105`, `TQ-106`, `TQ-130`, `TQ-132`, `D004`).
- R004: Fail closed on revoked `ServiceBinding` lookup errors and persist revocation epochs across restarts (`TQ-117`); parse real St. Louis Fed FRED JSON including `"."` holiday observations (`TQ-118`); fix conflict rollup counts and grounding suffix binding (`TQ-131`).
- R005: Fix retry budget tracking (`effective_budget`, prompt tokens, failed-run token accounting) and eliminate cross-owner `MemoryStore::recall_memories` FTS5/audit leaks (`TQ-121`, `TQ-127`).
- R006: Implement server-side `@mention` / `@desk` addressing (`unknown_mentions`, `convened_via_desk`), default `coordinator_opt_in` for newly created `Personal Desk` (`night_wire`) rooms and `explicit_only` for newly created `Shared` / `General` rooms, `CollapsedThreadSummary` (`default_collapsed: true`, parallel `wall_time_ms`), and `RebriefComparisonSummary` deltas (`D-C1`, `D-C2`, `D003`).
- R007: Implement atomic `APPROVE ONCE` auto-resumption with a bounded `1500ms` wait returning inline `published_contribution_id` when settled quickly or `resumed_run_id` with `published_contribution_id: null` plus follow-up delivery over `approval.resolved` / `disclosure.resolved` / `contribution.created` SSE events (`D-C3`, `D001`).

## Architecture & Technical Constraints

- Follow Rust edition 2024, MSRV 1.85, `#![forbid(unsafe_code)]`, and IPv4 loopback `127.0.0.1` binding.
- Reuse the additive `/api/v1` schemas finalized in `contracts/openapi.yaml` and `contracts/events.yaml` without altering `contracts/v1-baseline.json`.
- Strip pay-per-token provider keys and require explicit `TERMINALQ_LIVE_OPT_IN` before connecting external live endpoints.
- Commit state, revisions, approvals, and durable SSE events atomically before notifying subscribers.

## Edge Cases & Failure Modes

- If a timed-out `BotRun` future does not cooperate immediately, cancellation fencing (`execution_generation`) must drop late writes without corrupting the turn.
- If a `ServiceBinding` is revoked while an approval is pending, approval decision fails closed with HTTP `409` and never resumes the blocked run.
- If FRED returns `"."` for a bank holiday or returns a stale observation, the adapter skips missing points and reports exact observation timestamps and staleness warnings.
- If a plain message contains an unknown `@handle`, preview returns it inside `unknown_mentions` and execution ignores it without failing the message.
- If `EventDispatcher` encounters transient SQLite errors, it backs off exponentially from `250ms` up to a `15s` ceiling, marking the room stream degraded and recording dead-letter telemetry after `10` consecutive failures (`D002`).
- If a mixed-currency live portfolio import references a currency whose read-only FRED FX rate is unsupported or unavailable, ingestion fails closed with HTTP `400` / `503` without fabricating a `1.0` multiplier (`D004`).

## Acceptance Criteria

- When `tq start` launches in synthetic or live mode, then runtime scheduling, cancellation, recovery, temp-room expiry, and purge workers operate end to end with durable SSE delivery (`TQ-104`, `TQ-113`, `TQ-114`).
- When a `ServiceBinding` SQLite check fails or was revoked prior to restart, then access is denied fail-closed after restart (`TQ-117`).
- When `MemoryStore::recall_memories` executes for principal A while principal B owns matching FTS5 content, then zero denied audits or count differences leak principal B's existence (`TQ-127`).
- When `@desk` runs in `#night-wire` or a mandate updates from `v1` to `v2`, then the server returns `CollapsedThreadSummary` (`default_collapsed: true`, parallel `wall_time_ms`) and `RebriefComparisonSummary` rows matching the changed fields (`D-C1`, `D-C2`).
- When the owner submits `APPROVE ONCE`, then the blocked run auto-resumes once and publishes its follow-up `Contribution` to main chat linked by `published_contribution_id` (`D-C3`).

## Risks

- Enabling `PurgeWorker` and expiry sweeps on startup could slow boot if unindexed temporary rooms exist; cap per-tick batch size.
- Auto-resuming `APPROVE ONCE` waits at most `1500ms` inline (`D001`) so synthetic and fast local runs return `published_contribution_id` in HTTP `200`, while slower live runs return `resumed_run_id` with `published_contribution_id: null` and stream the follow-up over SSE without blocking the request handler.
- Mixed-currency FX conversion (`D004`) depends on deterministic synthetic tables in synthetic mode and free read-only FRED FX series in live mode; missing or stale live FX observations must fail closed with explicit warnings or errors rather than defaulting to `1.0`.
- Fractional share precision changes must migrate existing `content_sha256` import dedup safely without breaking historical imports.

## Rollout, Observability & Rollback

- Gate live external adapters behind `TERMINALQ_LIVE_OPT_IN=1` with zero synthetic fallback in live mode.
- Emit structured redacted runtime telemetry (`turn_id`, `run_id`, `execution_generation`, `wall_time_ms`, `backoff_ms`, `revocation_epoch`).
- Revert task-scoped commits independently; maintain additive `/api/v1` compatibility throughout.

## Decisions

- D001: **Bounded 1.5s wait on `APPROVE ONCE`:** Use a bounded wait (up to `1500ms`) so synthetic and fast local runs return `published_contribution_id` inline in HTTP `200`, while longer live runs return `200` with `resumed_run_id` and `published_contribution_id: null` and stream the follow-up contribution via durable SSE.
- D002: **Conservative `EventDispatcher` retry backoff:** Back off exponentially from `250ms` up to a `15s` ceiling, marking the room stream degraded and recording dead-letter telemetry after `10` consecutive failures.
- D003: **Room-profile `reply_policy.mode` defaults:** Enable `coordinator_opt_in` by default for newly created `Personal Desk` (`night_wire`) rooms so solo plain questions still convene the desk, and default newly created `Shared` / `General` multi-human rooms to `explicit_only`.
- D004: **Mixed-currency FX rate conversion in this wave:** `POST /api/v1/portfolio/imports` and `tq portfolio import` accept ISO 4217 non-USD holding currencies and normalize mixed-currency books into the portfolio base `currency` using deterministic FX rates (synthetic table in synthetic mode; free read-only FRED FX series in live mode, failing closed when a required live FX rate is missing or unavailable), recording optional `source_currency`, `source_market_value`, `fx_rate_applied`, and `fx_as_of` provenance on `PortfolioImportedHolding`.

## Features

### F001: Runtime pipeline, lifecycle workers & cancellation wiring

Connect runtime execution, background lifecycle sweeps, and bounded cancellation/timeout handling inside `tq start`.

**Requirements:** R001

### F002: Unified live-mode persistence, SSE, FRED parsing & security fail-closed checks

Eliminate split-brain live persistence, mount durable SSE in live mode, fix FRED parsing, enforce fail-closed revocation, and bound caches/backoffs.

**Requirements:** R002, R003, R004, R005

### F003: Server-side chat-room threads, `@mention`/`@desk` preview, re-brief deltas & approval auto-resume

Compute `CollapsedThreadSummary`, `unknown_mentions`, `RebriefComparisonSummary`, and `APPROVE ONCE` main-chat resumption on the server.

**Requirements:** R006, R007

## Tasks

### T901: Wire runtime scheduler, executor, recovery, expiry and purge workers in `tq start`

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-api/src/server.rs, crates/terminalq-runtime/src/scheduler.rs, crates/terminalq-runtime/src/os_keyring.rs, crates/terminalq-api/tests/runtime_wiring_tdd.rs

Wire `TurnScheduler`, `RunExecutor`, cancel handles, startup recovery, temp-room expiry sweeps, `PurgeWorker`, and idempotency pruning into `tq start`, cancelling timed-out futures and adding keyring lookup timeouts (`TQ-104`, `TQ-113`, `TQ-129`).

**Acceptance criteria:**

- When `tq start` runs in synthetic mode and a turn times out, then the scheduler cancels the future, fences stale writes, and settles the turn deterministically.
- When temporary rooms expire or purges are queued, then background sweeps execute safely without blocking API requests.

**Verification:**

- `cargo test --locked -p terminalq-api --test runtime_wiring_tdd` (covers 1, 2)

### T902: Mount durable SSE in live mode, bound overflow maps and add dispatcher backoff

**Feature:** F002
**Priority:** critical
**Type:** bugfix
**Likely files:** crates/terminalq-api/src/server.rs, crates/terminalq-api/src/sse.rs, crates/terminalq-api/src/live_night_wire.rs, crates/terminalq-store/src/event_dispatcher.rs, crates/terminalq-api/tests/live_sse_bounds_tdd.rs

Mount `crate::sse::router` under `Mode::Live`, bound `LiveNightWireService` and `SseService` overflow maps, and add conservative exponential backoff (`250ms` to `15s` ceiling) with dead-letter telemetry and degraded stream marking after `10` consecutive failures in `EventDispatcher` (`TQ-114`, `TQ-116`, `TQ-128`, `D002`).

**Acceptance criteria:**

- When `Mode::Live` emits room or privacy durable events, then authenticated SSE subscribers receive ordered frames with `Last-Event-ID` replay.
- When `EventDispatcher` hits repeated SQLite failures or slow subscribers exceed queue limits, then backoff scales exponentially from `250ms` to `15s`, marks the stream degraded with dead-letter telemetry after `10` consecutive failures, and bounded queues emit `reset` without unbounded memory growth.

**Verification:**

- `cargo test --locked -p terminalq-api --test live_sse_bounds_tdd` (covers 1, 2)

### T908: Normalize mixed-currency portfolio holdings via FX conversion and preserve fractional shares

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-finance/src/valuation.rs, crates/terminalq-live/src/portfolio_ingest.rs, crates/terminalq-live/src/fx.rs, crates/terminalq-live/tests/portfolio_fx_tdd.rs

Normalize mixed ISO 4217 holding currencies into the portfolio base `currency` using deterministic synthetic FX tables in synthetic mode and free read-only FRED FX series in live mode, record optional `source_currency`, `source_market_value`, `fx_rate_applied`, and `fx_as_of` provenance on `PortfolioImportedHolding`, and preserve fractional shares in `content_sha256` and valuation (`D004`, `TQ-105`).

**Acceptance criteria:**

- When a portfolio import mixes ISO 4217 currencies (e.g., `EUR` and `USD`) with fractional shares, then holdings normalize deterministically into the base currency with `source_currency`, `source_market_value`, `fx_rate_applied`, and `fx_as_of` recorded and fractional shares preserved in `content_sha256` and valuation.
- When a portfolio import supplies an unsupported currency code or a required live FX rate is unavailable, then ingestion fails closed with HTTP `400` or `503` without substituting a `1.0` multiplier.

**Verification:**

- `cargo test --locked -p terminalq-live --test portfolio_fx_tdd` (covers 1, 2)

### T903: Unify live portfolio persistence and opt-in live adapters

**Feature:** F002
**Priority:** critical
**Type:** bugfix
**Likely files:** crates/terminalq-live/src/live_portfolio.rs, crates/terminalq-api/src/live_portfolio.rs, crates/terminalq-api/src/live_night_wire.rs, crates/terminalq-live/tests/portfolio_live_unity_tdd.rs
**Dependencies:** T908

Unify CLI import and live API portfolio storage, standardize loopback/`TERMINALQ_LIVE_OPT_IN` validators, and remove hardcoded `EmptyLiveObservationSource` / `DenyAllDisclosureVerifier` (`TQ-105`, `TQ-106`, `TQ-130`, `TQ-132`).

**Acceptance criteria:**

- When `tq portfolio import` stores normalized fractional-share holdings, then `GET /api/v1/portfolio/imports/latest` and Night Wire read the identical rows after server restart.
- When `TERMINALQ_LIVE_OPT_IN` or loopback checks run across CLI, health, and live portfolio services, then every validator produces identical allow/deny verdicts.

**Verification:**

- `cargo test --locked -p terminalq-live --test portfolio_live_unity_tdd` (covers 1, 2)

### T904: Fail closed on service revocation and fix FRED adapter, conflicts and grounding

**Feature:** F002
**Priority:** high
**Type:** bugfix
**Likely files:** crates/terminalq-live/src/revocation.rs, crates/terminalq-live/src/fred.rs, crates/terminalq-live/src/conflict_ledger.rs, crates/terminalq-live/src/grounding.rs, crates/terminalq-live/tests/adapters_revocation_tdd.rs

Persist and fail closed on `ServiceBinding` revocations across restarts, accept real St. Louis Fed FRED JSON and `"."` bank-holiday rows, and fix conflict rollup counts and grounding suffix binding (`TQ-117`, `TQ-118`, `TQ-131`).

**Acceptance criteria:**

- When a revocation lookup encounters a SQLite error or a binding was revoked before restart, then the call fails closed with zero external access.
- When `FredMacroAdapter` receives real FRED JSON containing `"."` holiday entries, then valid rows parse cleanly and conflict rollup reports the exact pre-rollup conflict count.

**Verification:**

- `cargo test --locked -p terminalq-live --test adapters_revocation_tdd` (covers 1, 2)

### T905: Fix retry token budgets and isolate cross-owner memory recall

**Feature:** F002
**Priority:** high
**Type:** bugfix
**Likely files:** crates/terminalq-runtime/src/retry_budget.rs, crates/terminalq-store/src/memory.rs, crates/terminalq-store/tests/memory_isolation_tdd.rs

Track `effective_budget`, prompt tokens, and failed-request token consumption accurately (`TQ-121`), and scope `MemoryStore::recall_memories` FTS5 queries strictly to the caller before counting audits so zero cross-owner oracles exist (`TQ-127`).

**Acceptance criteria:**

- When a request retries after error, then budget checks deduct prompt tokens and failed-run usage from `effective_budget`.
- When principal A searches memories matching principal B's text, then zero rows, zero denied audit writes on B, and zero `denied_audit_count` differences occur.

**Verification:**

- `cargo test --locked -p terminalq-store --test memory_isolation_tdd` (covers 1, 2)

### T909: Compute `RebriefComparisonSummary` deltas and room-profile `reply_policy` defaults

**Feature:** F003
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-finance/src/scenarios.rs, crates/terminalq-store/src/rooms.rs, crates/terminalq-store/src/messages.rs, crates/terminalq-store/tests/room_policy_rebrief_tdd.rs

Default newly created `Personal Desk` (`night_wire`) rooms to `coordinator_opt_in` and newly created `Shared` / `General` multi-human rooms to `explicit_only` (`D003`), and compute row-aligned `RebriefComparisonSummary` `v(N-1) -> vN` deltas preserving prior briefing artifacts.

**Acceptance criteria:**

- When new `Personal Desk` (`night_wire`) or `Shared` / `General` rooms are created without an explicit override, then `reply_policy.mode` defaults to `coordinator_opt_in` and `explicit_only` respectively, and `RebriefComparisonSummary` rows match changed mandate fields without deleting `v(N-1)`.
- When a `coordinator_opt_in` policy update omits `coordinator_principal_id`, then storage rejects the mutation fail-closed without altering existing room state.

**Verification:**

- `cargo test --locked -p terminalq-store --test room_policy_rebrief_tdd` (covers 1, 2)

### T906: Emit CollapsedThreadSummary, unknown_mentions and RebriefComparisonSummary

**Feature:** F003
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-api/src/rooms_messages.rs, crates/terminalq-api/src/night_wire_mandate.rs, crates/terminalq-api/src/routes.rs, crates/terminalq-api/tests/chat_threads_contract_tdd.rs
**Dependencies:** T909

Populate additive v1 chat-room fields on the server: `@desk` addressing (`desk_convened`, `convened_via_desk`), `unknown_mentions`, `CollapsedThreadSummary` (`default_collapsed: true`, parallel `wall_time_ms`), `ActionMode` on starters, `summary_pill` on pins, and `RebriefComparisonSummary` rows on mandate updates (`D-C1`, `D-C2`).

**Acceptance criteria:**

- When `/messages/preview` receives `@VIGIL @macro_typo`, then `responders` contains only `VIGIL`, `unknown_mentions` contains `["@macro_typo"]`, and `display_filter_ignored` is `true`.
- When `@desk` creates a turn or `PATCH /mandate` advances `v1` to `v2`, then responses carry `thread_summary` with parallel `wall_time_ms` and row-aligned `comparison` deltas preserving `v1`.

**Verification:**

- `cargo test --locked -p terminalq-api --test chat_threads_contract_tdd` (covers 1, 2)

### T907: Auto-resume APPROVE ONCE decisions and publish follow-up in main chat

**Feature:** F003
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-api/src/runtime_approval_routes.rs, crates/terminalq-api/src/services_disclosure_routes.rs, crates/terminalq-runtime/src/approval_resume.rs, crates/terminalq-api/tests/approval_autoresume_tdd.rs

Record single-use grants atomically, auto-resume blocked `BotRun` or disclosure executions with a bounded `1500ms` wait, emit `resumed_run_id` / `published_contribution_id` on REST and SSE events, and publish the bot's follow-up contribution into main chat reply-linked to the approval turn (`D-C3`, `D001`).

**Acceptance criteria:**

- When an owner calls `POST /api/v1/me/approvals/{id}/decision` with `approve`, then the grant is marked consumed once, fast/synthetic runs completing within `1500ms` return `published_contribution_id` inline in HTTP `200`, and slower runs return `resumed_run_id` with `published_contribution_id: null` and deliver the follow-up over durable SSE.
- When a denied, expired, or revoked approval is decided again, then HTTP `409` is returned and no follow-up contribution is published.

**Verification:**

- `cargo test --locked -p terminalq-api --test approval_autoresume_tdd` (covers 1, 2)
