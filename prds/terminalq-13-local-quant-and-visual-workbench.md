# Project: TerminalQ Standalone — Native Rust Quant Analytics, Portfolio Desk & Multi-View Visual Workbench

**Depends on PRDs:** terminalq-06-night-wire, terminalq-07-live-intelligence, terminalq-12-open-financial-data-engines

## Summary

Deliver an institutional-grade, `$0/month`, deterministic quantitative analytics engine (`crates/terminalq-finance/`), an interactive owner-private **Portfolio & Cap Policy Desk**, and a multi-view **Visual Research Workbench** (upgrading the existing single-ticker `Chart` modal)—with all math computed strictly on the server in safe Rust (`#![forbid(unsafe_code)]`, edition 2024, MSRV 1.85), zero paid indicator APIs, zero client-side financial arithmetic, fail-closed owner-private portfolio defaults, and strict flat Night Wire design discipline.

Users and bots gain reproducible technical indicators (SMA/EMA, Wilder RSI, MACD, Bollinger Bands, ATR), risk statistics (realized volatility, beta, Sharpe/Sortino, max drawdown, pairwise correlation matrix), Treasury breakeven inflation (`nominal − TIPS`), normalized base-100 multi-ticker comparisons, interactive CSV/manual portfolio management with cap-breach detection, and server-authored **Pin to Room** snapshot cards—while preserving `04-memory-services` disclosure approval gates before any private holding appears in a shared room.

## Problem Statement & Why Now

After PRD 12 supplies authoritative primary financial data locally, three product gaps remain between raw series and daily desk work:

1. **No server-side quant or comparison engine:** Daily OHLCV bars alone do not supply technical indicators, risk-adjusted returns, drawdown analysis, correlation matrices, Treasury breakevens, or normalized multi-ticker comparisons—and frontend code is forbidden from performing domain arithmetic.
2. **Backend portfolio engine has no interactive UI:** `terminalq-live/src/portfolio_ingest.rs` and `terminalq-finance` already compute valuation, cap eligibility, and drift, yet owners have no browser UI to import CSV holdings, adjust positions/caps, or explicitly toggle per-room bot read access.
3. **Single-ticker chart limits synthesis:** Comparing peers (`$NVDA` vs. `$AMD` vs. `SPY`), inspecting a shifting Treasury curve (`today` vs. `1M` vs. `1Y`), or visualizing book concentration vs. mandate caps requires leaving TerminalQ for external sites.

## Target Users & Journeys

- **Owner managing a private portfolio:** Opens **Portfolio & Caps**, imports a CSV or edits holdings and single-name caps (e.g., `15%`), inspects server-computed weights, drift, and cap-breach bars privately, and explicitly toggles per-room bot read access (off by default)—still gating any shared-room disclosure through `04-memory-services` approval cards.
- **Equity researcher comparing peers:** Opens the upgraded **Chart** workbench → **Compare**, selects 2–5 tickers over `3mo` or `1y`, inspects base-100 normalized returns alongside correlation/volatility/drawdown stats computed in Rust, and clicks **Pin to Room** to post a dated, cited snapshot card into the thread.
- **Macro analyst watching rates:** Opens **Yield Curve & Macro** to compare today's Treasury nominal + TIPS curve against `1M` and `1Y` ago alongside breakeven inflation and recent BLS/FRED prints.
- **Bot specialist grounding a reply:** Invokes `quant_metrics` or `compare_tickers` and cites exact server-computed indicators with formula version, lookback window, missing-session count, and dividend-exclusion disclaimers.

## Goals

- Create pure-Rust technical indicator, risk statistic, Treasury breakeven, and shared-session comparison calculators in `crates/terminalq-finance/` with zero paid APIs and zero frontend arithmetic.
- Expose strictly additive, owner-scoped `/api/v1` endpoints for peer comparison, yield curves, and portfolio position/cap CRUD enforcing `member_access.rs` denial for non-owners and `Cache-Control: no-store`.
- Display a flat, WCAG 2.2 AA, RTL- and mobile-safe **Portfolio & Caps** desk keeping portfolio access off by default per room and requiring explicit disclosure approval before any private holding posts to a shared room.
- Upgrade `MarketChart` into a tabbed flat **Visual Workbench** (`Price & Technicals`, `Compare`, `Yield Curve & Macro`, `Book vs. Caps`) with server-authored **Pin to Room** snapshot cards.

## Non-Goals

- Executing trades, connecting brokerage OAuth credentials, or offering investment advice.
- Paid technical-indicator APIs or client-side financial formulas.
- Real-time tick streaming, OPRA-licensed options/IV surfaces, or automatic posting of private holdings into shared rooms.
- Breaking changes to `/api/v1` or modifying `contracts/v1-baseline.json`.

## Success Metrics & KPIs

- **Numerical determinism:** 100% reproducible outputs matching reference formulas within `1e-9` relative tolerance (`0.01 bps` display rounding) across synthetic and recorded fixtures; 0 NaN/Infinity values serialized.
- **Security & privacy:** 100% `403`/denial for non-owner access to `/api/v1/portfolio/*` and owner-private `Book vs. Caps` views; portfolio read toggle defaults off per room; 0 private holdings posted to shared rooms without disclosure approval.
- **UI & accessibility quality:** `0` `axe-core` WCAG 2.2 AA violations, `0px` horizontal overflow across `1440px`, `960px`, `390px`, `320px`, and `200%` zoom, and `0` `unslop-anything` findings.

## Requirements

- R001: Implement pure-Rust, deterministic technical indicators (SMA, EMA, Wilder RSI, MACD, Bollinger Bands, ATR) and portfolio/return risk metrics (realized annualized volatility, beta vs. benchmark, Sharpe/Sortino with explicit risk-free input, maximum drawdown, pairwise Pearson correlation matrix) in `crates/terminalq-finance/`. Validate finite inputs, require minimum window lengths (emitting `insufficient_data` rather than fabricated numbers), and record formula parameters, window dates, currency, and price-return disclaimers verbatim.
- R002: Implement pure-Rust multi-ticker normalized comparison (2–5 symbols aligned strictly on intersecting trading sessions, indexed to `100.0` at session zero with explicit omitted-session counts) and Treasury breakeven inflation calculations (`nominal_par − tips_real` per matching tenor). Expose live bot tools `quant_metrics` and `compare_tickers` returning verifiable `EvidenceEnvelope` outputs.
- R003: Extend `contracts/openapi.yaml` strictly additively with `GET /api/v1/market/compare` and `GET /api/v1/macro/yield-curve` under `cookieAuth` with `Cache-Control: no-store`, RFC 9457 `400 ValidationProblem` on invalid symbols/ranges, golden examples, and regenerated `apps/web/src/api/schema.d.ts`.
- R004: Extend `contracts/openapi.yaml` strictly additively with owner-only `GET /api/v1/portfolio/positions` and `PUT /api/v1/portfolio/positions` (requiring `expected_revision` optimistic concurrency and returning a registered HTTP `409` conflict problem variant on stale writes; reusing `POST /api/v1/portfolio/imports` for CSV uploads) backed by `terminalq-live`'s isolated live SQLite store and `terminalq-finance` cap/drift engines. Enforce explicit owner-only checks in handlers and `crates/terminalq-api/src/member_access.rs`.
- R005: Build an owner-only **Portfolio & Caps** drawer/modal in `apps/web/` featuring CSV drag-and-drop import (displaying field-level server validation errors verbatim), manual position/target-mix/cap-limit editing (e.g., `15%` single-name cap), and live server-rendered weight/drift/cap-breach bars with zero frontend math.
- R006: Add an explicit per-room **Allow bots to read portfolio** toggle inside Portfolio & Caps (defaulting **off** for every room, fail-closed) wired to `04-memory-services` `ServiceBinding` grants, preserving separate invocation-bound disclosure approval before any private holding figure enters a shared room message.
- R007: Upgrade the existing `MarketChart` modal into a flat, tabbed **Visual Workbench** with four views: **Price & Technicals** (candles/line + optional SMA/EMA/Bollinger/RSI/MACD overlays), **Compare** (2–5 tickers base-100 overlay + risk/correlation summary table), **Yield Curve & Macro** (`today` vs. `1M` vs. `1Y` nominal + TIPS + breakeven + recent macro prints), and **Book vs. Caps** (owner-only). Maintain strict `DESIGN.md` flatness, full keyboard navigation, `320px`/`200%` zoom reflow, and RTL mirroring.
- R008: Add a **Pin to Room** action on Visual Workbench views that posts a dated, server-authored cited snapshot card (`chart_snapshot`) referencing exact provider IDs, timestamps, formulas, and license/price-return disclaimers—blocking unapproved owner-private `Book vs. Caps` pins in shared rooms until disclosure approval is granted.

## Architecture & Technical Constraints

- Keep `crates/terminalq-finance/` pure (zero HTTP, zero SQLite, zero framework dependencies, `#![forbid(unsafe_code)]`, MSRV 1.85).
- Browser components render server-provided strings, formatted numbers, series points, and breach labels verbatim; hooks own all REST fetching.
- Preserve flat Night Wire CSS rules (no `box-shadow`, `text-shadow`, `drop-shadow`, or gradients), logical CSS properties, and `overflow-x: clip` / `0px` horizontal overflow.
- Never allow synthetic demo holdings to bleed into live portfolio views or live `compare`/`yield-curve` routes to execute during synthetic mode (synthetic mode serves deterministic fixture series).

## Edge Cases & Failure Modes

- Series shorter than indicator lookback windows (e.g., 10 bars for RSI-14 or SMA-50) must return explicit `insufficient_data` instead of zero-padding or NaN.
- Comparing tickers with different listing dates or market holidays must align strictly on intersecting sessions and display omitted-session counts explicitly.
- Missing TIPS or nominal Treasury tenors must report breakeven `unavailable` without linear interpolation.
- Non-owner members or viewers hitting `/api/v1/portfolio/positions` or attempting to pin owner-private `Book vs. Caps` snapshots into shared rooms must fail closed with HTTP `403`.
- Invalid CSV rows, mixed currencies, negative weights, or target sums outside `100.0 ± 0.1` must fail closed with HTTP `400 ValidationProblem` without partial persistence.

## Acceptance Criteria

- When technical indicators and risk metrics run against reference textbook test vectors, then every output matches within `1e-9` relative tolerance with zero NaN/Infinity values and explicit `insufficient_data` for short windows.
- When 2–5 tickers with mismatched session dates are compared, then output aligns strictly on intersecting sessions indexed to `100.0` with exact omitted-session counts.
- When non-owner accounts call `/api/v1/portfolio/positions` (GET or PUT), then `member_access.rs` and handlers deny access closed.
- When synthetic mode handles `compare` or `yield-curve`, then zero outbound HTTP requests occur and deterministic fixtures return identically across runs.
- When Portfolio & Caps renders for a new room, then the **Allow bots to read portfolio** toggle defaults off and requires explicit owner action; member/viewer accounts never see portfolio controls or fire portfolio requests.
- When the tabbed Visual Workbench renders at `1440px`, `960px`, `390px`, `320px`, `200%` zoom, and `dir="rtl"`, then `overflow=0`, `axe=0`, and zero `box-shadow` or gradient rules are introduced.
- When pinning `Book vs. Caps` into a shared room without disclosure approval, then the server refuses publication until approved.

## Risks

- Subtle formula discrepancies (e.g., Wilder vs. simple RSI smoothing or population vs. sample variance) can erode analyst trust; mitigate with documented formula IDs and reference unit tests.
- Dense multi-line SVG charts can become illegible on `320px` viewports or screen readers; mitigate with responsive viewBox scaling, keyboard scrubbing, and collapsible tabular data fallbacks.
- Portfolio editing could accidentally overwrite an imported book if revision concurrency is unchecked; mitigate with optimistic revision/idempotency validation on `PUT /api/v1/portfolio/positions`.

## Rollout, Observability & Rollback

- Keep `crates/terminalq-finance/` additions purely additive and verified offline before wiring REST handlers or UI views.
- Keep `MarketChart` upgrades strictly backwards-compatible (defaulting to the existing `Price & Technicals` tab on open) and rebuild embedded `crates/terminalq-api/assets/web/` in sync with `apps/web/src/**`.
- Roll back any visual or portfolio task independently via commit revert without affecting underlying live store tables or synthetic fixtures.

## Decisions

- D001: **Pure-Rust math, zero indicator APIs:** All technicals, risk statistics, breakevens, and normalizations run locally in `crates/terminalq-finance/` from cached open primary series.
- D002: **Shared-session alignment only:** Multi-ticker comparisons align strictly on dates present for all selected symbols (reporting omitted-session counts explicitly) rather than forward-filling silently.
- D003: **Fail-closed owner-private portfolio by default:** Portfolio holdings and `Book vs. Caps` stay owner-only, the per-room bot read toggle defaults **off**, and shared-room posting requires separate disclosure approval (`04-memory-services`).
- D004: **Server-authored snapshot cards:** **Pin to Room** sends parameters to the server to snapshot verified figures and timestamps rather than trusting client-posted series values.
- D005: **Flat SVG visual grammar:** Render charts and gauges as crisp inline SVG matching Night Wire tokens (zero shadows/gradients) with keyboard scrubbing and tabular data-table fallbacks.

## Features

### F001: Deterministic Quant, Risk & Multi-Ticker Comparison Engine

Pure-Rust technical indicators, risk statistics, Treasury breakeven math, base-100 multi-ticker alignment, and live bot tools `quant_metrics` / `compare_tickers`.

**Requirements:** R001, R002

### F002: Additive Visual & Owner-Only Portfolio `/api/v1` Contracts

Contract-first REST endpoints for peer comparison, yield curves, and owner-scoped portfolio position/cap CRUD with member-surface denial and regenerated TypeScript declarations.

**Requirements:** R003, R004

### F003: Interactive Owner-Only Portfolio & Cap Policy Desk UI

Browser UI for drag-and-drop CSV import, manual holdings/cap editing, server-rendered cap-breach bars, and fail-closed per-room bot read toggles respecting disclosure approvals.

**Requirements:** R005, R006

### F004: Multi-View Visual Research Workbench & Pin-to-Room Snapshots

Flat, accessible tabbed upgrade to `MarketChart` (`Price & Technicals`, `Compare`, `Yield Curve & Macro`, `Book vs. Caps`) with keyboard scrubbing, data-table fallbacks, and cited **Pin to Room** cards.

**Requirements:** R007, R008

## Tasks

### T1301: Implement pure-Rust technical indicators and risk statistics in terminalq-finance

**Feature:** F001
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-finance/src/technicals.rs, crates/terminalq-finance/src/risk.rs, crates/terminalq-finance/src/lib.rs

Implement SMA, EMA, Wilder RSI, MACD, Bollinger Bands, ATR, annualized realized volatility, beta, Sharpe/Sortino, max drawdown, and pairwise correlation matrix with explicit `insufficient_data` statuses and finite-number guards.

**Acceptance criteria:**

- When evaluated against reference textbook test vectors, then every indicator and risk metric matches within `1e-9` relative tolerance with zero NaN/Infinity outputs.
- When input bars are shorter than the requested lookback window, then functions return explicit `insufficient_data` metadata rather than zero-padding or panicking.

**Verification:**

- `cargo test --locked -p terminalq-finance technicals` (covers 1, 2)
- `cargo test --locked -p terminalq-finance risk` (covers 1, 2)

### T1302: Implement normalized comparison and Treasury breakeven math in terminalq-finance

**Feature:** F001
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-finance/src/compare.rs, crates/terminalq-finance/src/lib.rs

Add shared-session base-100 multi-ticker comparison (2–5 symbols with omitted-session counts) and matching-tenor Treasury breakeven inflation (`nominal_par − tips_real`).

**Acceptance criteria:**

- When tickers have mismatched holiday/session dates, then comparison aligns strictly on intersecting sessions and reports exact omitted-session counts.
- When a TIPS tenor lacks a matching nominal tenor, then breakeven reports `unavailable` for that tenor without interpolation.

**Verification:**

- `cargo test --locked -p terminalq-finance compare` (covers 1, 2)

### T1303: Expose quant_metrics and compare_tickers live bot tools

**Feature:** F001
**Priority:** high
**Type:** feature
**Dependencies:** T1301, T1302
**Likely files:** crates/terminalq-api/src/bot_tools_live.rs, crates/terminalq-api/src/bot_extensions_store.rs

Wire `quant_metrics` and `compare_tickers` into the live bot tool planner/executor and built-in catalog returning grounded `EvidenceEnvelope` outputs citing exact formula IDs, lookback windows, and disclaimers.

**Acceptance criteria:**

- When authorized bots invoke `quant_metrics` or `compare_tickers`, then server-computed figures include formula ID, window dates, and price-return disclaimers.
- When invalid symbols or insufficient bars are supplied, then tools return structured error/degraded outcomes without inventing values.

**Verification:**

- `cargo test --locked -p terminalq-api bot_tools_live` (covers 1, 2)

### T1304: Add additive OpenAPI contracts, golden examples, and regenerated web types

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** contracts/openapi.yaml, contracts/validate.py, contracts/examples/market-compare.json, contracts/examples/yield-curve.json, contracts/examples/portfolio-positions.json, contracts/examples/chart-snapshot.json, apps/web/src/api/schema.d.ts

Declare `GET /api/v1/market/compare`, `GET /api/v1/macro/yield-curve`, `GET /api/v1/portfolio/positions`, `PUT /api/v1/portfolio/positions` (with `expected_revision` optimistic concurrency and registered HTTP `409` conflict problem variant in `contracts/validate.py`), and `POST /api/v1/rooms/{room_id}/chart-snapshots` (with `chart_snapshot` payload/message-card schema) strictly additively with `Cache-Control: no-store`, RFC 9457 error shapes, golden examples, and regenerated `schema.d.ts`.

**Acceptance criteria:**

- When contract validators and compatibility checks run, then all checks pass with `contracts/v1-baseline.json` unchanged, including the registered `409` conflict variant and `chart_snapshot` schema.
- When `check:types` runs, then generated declarations match `contracts/openapi.yaml` byte-for-byte.

**Verification:**

- `./scripts/validate-contracts` (covers 1)
- `./scripts/check-contract-compat` (covers 1)
- `npm --prefix apps/web run check:types` (covers 2)

### T1305: Enforce member denial and implement API handlers for compare, yield curve, and portfolio positions

**Feature:** F002
**Priority:** critical
**Type:** feature
**Dependencies:** T1302, T1304
**Likely files:** crates/terminalq-api/src/member_access.rs, crates/terminalq-api/src/market_compare.rs, crates/terminalq-api/src/portfolio_positions.rs, crates/terminalq-api/src/lib.rs

Wire REST handlers combining PRD 12 archival engines with `terminalq-finance` calculators, returning deterministic synthetic fixtures in synthetic mode and isolated live records in live mode while enforcing `expected_revision` optimistic concurrency (HTTP `409` on stale write) and denying non-owner access to `/api/v1/portfolio/positions`.

**Acceptance criteria:**

- When `member_route_allowed` evaluates `/api/v1/portfolio/positions` for a non-owner member, then GET and PUT are denied.
- When synthetic mode handles `compare` or `yield-curve`, then zero outbound HTTP requests occur and identical responses return deterministically.
- When a live portfolio PUT contains invalid currencies, negative weights, conflicting target sums, or a stale `expected_revision`, then it fails closed with HTTP `400 ValidationProblem` or HTTP `409` conflict without partial writes.

**Verification:**

- `sh scripts/check-member-access` (covers 1)
- `cargo test --locked -p terminalq-api market_compare` (covers 2)
- `cargo test --locked -p terminalq-api portfolio_positions` (covers 3)

### T1306: Build owner-only Portfolio & Caps desk UI with fail-closed room toggle

**Feature:** F003
**Priority:** high
**Type:** feature
**Dependencies:** T1305
**Likely files:** apps/web/src/components/PortfolioCapsDrawer.tsx, apps/web/src/hooks/usePortfolioDesk.ts, apps/web/src/nightwire/dialogs.css, apps/web/tests/portfolio-caps.test.tsx

Implement owner-only CSV drag-and-drop import, manual position/cap editing, server-rendered cap-breach bars, and an explicit per-room **Allow bots to read portfolio** toggle defaulting **off** and respecting `04-memory-services` disclosure approvals.

**Acceptance criteria:**

- When rendered for a workspace member or viewer, then Portfolio & Caps controls are absent and zero portfolio hooks fire.
- When editing or importing invalid CSV rows, then field-level server validation messages render verbatim without client-side weight/cap math and the bot read toggle defaults off.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)
- `npm --prefix apps/web run typecheck` (covers 1, 2)

### T1307: Upgrade MarketChart into tabbed flat Visual Workbench

**Feature:** F004
**Priority:** high
**Type:** feature
**Dependencies:** T1305
**Likely files:** apps/web/src/components/MarketChart.tsx, apps/web/src/components/VisualWorkbench.tsx, apps/web/src/hooks/useMarketCompare.ts, apps/web/src/hooks/useYieldCurve.ts, apps/web/src/nightwire/dialogs.css, apps/web/tests/visual-workbench.test.tsx

Add `Price & Technicals`, `Compare`, `Yield Curve & Macro`, and owner-only `Book vs. Caps` tabs using accessible flat inline SVG plots, keyboard scrubbing, and screen-reader data-table fallbacks.

**Acceptance criteria:**

- When switching tabs via keyboard (`ArrowLeft`/`ArrowRight`/`Home`/`End`), then ARIA tabpanel focus and chart scrubbing work fully without mouse input.
- When rendered with flat CSS rules across `1440px`, `390px`, `320px`, and RTL layouts, then zero `box-shadow` or gradient rules and zero horizontal overflow are introduced.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)
- `npm --prefix apps/web run build` (covers 2)

### T1308: Implement server-authored Pin to Room snapshot endpoint and card

**Feature:** F004
**Priority:** medium
**Type:** feature
**Dependencies:** T1304, T1305, T1307
**Likely files:** crates/terminalq-api/src/chart_snapshot.rs, crates/terminalq-api/src/member_access.rs, crates/terminalq-api/src/lib.rs, apps/web/src/components/ChartSnapshotCard.tsx, apps/web/src/components/MessageBody.tsx, apps/web/tests/chart-snapshot.test.tsx

Add **Pin to Room** calling a server endpoint that computes and attaches exact dated snapshot figures, formulas, source licenses, and disclaimers—blocking unapproved owner-private `Book vs. Caps` pins in shared rooms.

**Acceptance criteria:**

- When pinning a `Compare` or `Yield Curve` view into a room, then the resulting card renders server-stored figures and source attributions verbatim across reloads.
- When attempting to pin `Book vs. Caps` into a shared room without disclosure approval, then the server refuses publication until approved.

**Verification:**

- `cargo test --locked -p terminalq-api chart_snapshot` (covers 1, 2)
- `npm --prefix apps/web test` (covers 1, 2)
