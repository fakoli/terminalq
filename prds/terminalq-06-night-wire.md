# Project: TerminalQ Standalone — Night Wire Finance Room & Impeccable Visual Parity

**Depends on PRDs:** terminalq-01-foundation

## Summary

Deliver the complete, pixel-faithful **Night Wire** finance room profile on top of TerminalQ's standalone foundation. Night Wire is TerminalQ's first fully realized room preset: a private wire-service desk where five specialist bots (`ATLAS`, `MARA`, `VIGIL`, `QUILL`, `LEDGER`) convene around a question, file sourced dispatches onto a continuous amber dispatch rail, surface explicit dissent, and re-brief deterministically when the user edits the room's mandate.

All financial valuation, single-name concentration cap eligibility, `$50`-rounded move approximations, portfolio drift calculations, conflict-first provenance ledgers, and verdict copy live in a pure, server-owned Rust crate (`crates/terminalq-finance/`). The React browser UI renders server truth verbatim using the exact Impeccable Night Wire design tokens, self-hosted Spectral / Archivo / Azeret Mono typography, three-column editorial layout, responsive breakpoints, keyboard navigation, and Playwright visual-parity regression gates against the real authenticated synthetic backend.

Night Wire is configured as a room profile preset rather than hardcoded global platform identities, and depends only on `terminalq-01-foundation` so it executes in parallel with `terminalq-02-rooms` while keeping every `/api/v1` and SSE extension strictly additive against the frozen `contracts/v1-baseline.json` baseline.

## Problem Statement & Why Now

The standalone foundation (`terminalq-01-foundation`) establishes local loopback serving, cookie authentication, SQLite WAL persistence, atomic event delivery, and a minimal Night Wire shell with one generic demonstration submission. It intentionally defers financial analytics, multi-scenario fixtures, interactive mandate re-briefing, and full visual parity with the approved Impeccable Night Wire mockup (`docs/provenance/frontend/mockups/night-wire.html` and `docs/provenance/DESIGN.md`).

Closing these gaps requires resolving three concrete specification defects identified during design review (`docs/astra-review/01-ticket-review.md` Gaps #4, #5, and #7):

1. **Incomplete and conflicting fixtures (Gap #4):** Only one balanced-band AAPL fixture existed previously, and the conservative AAPL stance conflicted between `CAP NOW` (mockup and domain spec) and `CAP, THEN REBALANCE` (which belongs to conservative Portfolio Drift).
2. **Ambiguous single-name cap eligibility (Gap #5):** Flagging the largest holding unconditionally would flag diversified ETF `VTI` (42.4%) instead of single-issuer equity `AAPL` (22.1%). Single-name cap eligibility must be an explicit server-owned security attribute (`cap_eligible`), and every claim in dispatches and the lede must link to structured provenance rather than unverified display strings.
3. **Destructive re-briefing and contract omissions (Gap #7):** Re-briefing on a mandate change must preserve prior briefings alongside the new version rather than overwriting history, no-op mandate saves must create neither versions nor work, and the Night Wire UI contract fields (verdict 3-column strip, mandate dropdown vocabulary, book quote/cap/target fields, provenance conflict ledger, live participant activity, contribution latency/dissent/query, and scenario starters) must be added strictly additively under `/api/v1` without breaking `contracts/v1-baseline.json`.

Building the complete synthetic Night Wire experience now proves the flagship finance profile end to end before live market adapters and model orchestration arrive in `terminalq-07-live-intelligence`.

## Target Users & Journeys

- **Personal investor inspecting earnings exposure:** Opens the Night Wire room at `1440×900`, sees the amber masthead, five-agent desk rail, question, amber-framed `ATLAS` lede card with its three-column Verdict Strip (`HOLD & TRIM` / `−7.1 pts to 15% · ≈ $8,650` / `into strength, before 06 Jan`), inline red `VIGIL` dissent, expandable blue-ruled source chips, and right-rail Mandate, Book, and conflict-first Ledger without scrolling.
- **Mandate-driven analyst testing risk bands:** Switches `RISK BAND` from `Balanced` (15% cap) to `Conservative` (10% cap) or `Active` (22% cap) in the right rail; watches the live summary flash amber, the server persist a new mandate version and linked re-briefing over SSE, the verdict (`CAP NOW` / `HOLD THROUGH`), book cap flag, and dispatches update deterministically, and compares the new briefing against the preserved prior version without rewriting history.
- **Keyboard-first wire reader:** Presses `/` to focus the ask bar, clicks a Book row or presses Enter/Space on `NVDA` to prefill `Brief the desk on NVDA.` without auto-submitting, uses `@risk` or `@quill` to address a specialist independently of display filtering, clicks a roster row to filter dispatches presentation-only, presses `Escape` to clear the filter, and expands `Show query` and `SHOW FULL LEDGER` with full focus preservation.
- **Design and accessibility reviewer:** Runs Playwright visual-parity and `@axe-core/playwright` checks against the real authenticated synthetic backend across `1440×900`, `1120×800`, `960×720`, `390×844`, and `320px` reflow under normal and `prefers-reduced-motion: reduce` modes.

## Goals

- Extend `/api/v1` and `contracts/events.yaml` strictly additively for every Night Wire visual and interactive capability while preserving 100% `contracts/v1-baseline.json` compatibility.
- Own all financial calculations—portfolio weights, single-name cap eligibility, `$50`-rounded move approximations, portfolio drift, target mix, conflict-first provenance ledgers, and verdict copy—inside pure Rust (`crates/terminalq-finance/`).
- Deliver the complete deterministic 3-scenario × 3-risk-band synthetic matrix (`AAPL · EARNINGS`, `PORTFOLIO DRIFT`, `NVDA · THE PRINT` × Conservative / Balanced / Active), honest scope-sheet handling, missing-quote degradation, and versioned mandate re-briefing that preserves prior briefings.
- Achieve pixel-faithful visual, typographic, layout, motion, keyboard, and WCAG 2.2 AA parity with the approved Impeccable Night Wire mockup across desktop, intermediate, mobile, and `320px` reflow viewports.

## Non-Goals

- Connecting live market-data providers, FRED, SEC EDGAR, CSV/JSON portfolio ingestion, or live LLM orchestration (owned by `terminalq-07-live-intelligence`).
- General multi-room creation, invitations, arbitrary bot-to-bot handoff scheduling, room search, or temporary rooms (owned by `terminalq-02-rooms`).
- User-scoped memory storage, OS credential brokering, or disclosure consent policies (owned by `terminalq-04-memory-services`).
- Brokerage connectivity, order execution, tax-lot trading, or client-side financial arithmetic in browser TypeScript.
- Modifying `contracts/v1-baseline.json`, widening frozen v1 enums, or importing legacy code/CSS/fixtures from the retired TerminalQ plugin.

## Success Metrics & KPIs

Measure during clean synthetic qualification runs against the real local Rust server:

- **Contract compatibility:** 100% pass rate on `./scripts/validate-contracts` with `contracts/v1-baseline.json` and `BASELINE_DIGEST` untouched, plus 0 typegen drift in `apps/web/src/api/schema.d.ts`.
- **Financial accuracy:** 100% exact match on portfolio weight sum (`100.0 ± 0.1`), single-name cap eligibility (`AAPL` flagged over 15% and 10% caps; `VTI`/`VXUS`/`BND`/`CASH` excluded), `$50`-rounded move strings (`≈\u00A0$8,650`, `≈\u00A0$14,750`, `≈\u00A0$11,200`), drift (`93.2% − 84.0% = +9.2 pts`), and all 9 scenario × risk-band cells.
- **Re-briefing integrity:** 0 overwritten historical briefings on effective mandate edits; 0 spurious versions or events on no-op mandate saves; 100% rejection of stale `expected_revision` and conflicting `idempotency_key` writes with HTTP `409`.
- **Visual & accessibility parity:** ≤0.5% perceptual pixel diff against reviewed Night Wire baselines at `1440×900`, `1120×800`, `960×720`, and `390×844`; 0 px horizontal overflow at `320px` reflow (outside `<pre>` query blocks); 0 WCAG 2.2 AA axe violations; all foreground/background token pairs ≥4.5:1 contrast.
- **Responsiveness:** p95 synthetic API response ≤150 ms on `127.0.0.1`, mandate `PATCH` acknowledgement ≤500 ms, and SSE delivery ≤250 ms after SQLite commit.

## Requirements

- R001: Extend `contracts/openapi.yaml` strictly additively under `/api/v1` without altering `contracts/v1-baseline.json`, baseline `required` arrays, baseline enums, `Artifact.oneOf` branches, existing property descriptions, or locked schemas (`Problem`, `ProblemFieldError`, `BootstrapRequest`, `Principal`, `Session`). Add optional Night Wire fields to `VerdictArtifact` (`stance_label`, `move_summary`, `window_label`, `foot_note`), `MandateArtifact` (`horizon`, `coverage`, `summary`, `options`), `Position` (`last_price`, `last_display`, `change_pct`, `change_display`, `cap_eligible`, `flags`), `BookArtifact` (`cap_status`, `target_mix_display`), `LedgerArtifact` (`source_count`, `conflict_count`, `provenance_entries`, `note`), `Participant` (`callsign`, `mark`, `activity`, `activity_status`), `Contribution` (`latency_ms`, `latency_display`, `dissent`, `query`), `RoomSnapshot` (`starters`), `FilingProgress` (`starter_id`, `convened_ms`), and `SubmissionRequest` (`starter_id`, `addressed_principal_ids`).
- R002: Add `PATCH /api/v1/rooms/{room_id}/mandate` (`operationId: roomMandateUpdate`) under `cookieAuth` with `Cache-Control: no-store`, accepting closed `MandateUpdateRequest` (`risk_band?`, `horizon?`, `coverage?`, `expected_revision?`, `idempotency_key?`) and returning inline `200` `MandateUpdateResult` (`mandate`, `room_revision`, `changed`, `rebrief_status`, optional `superseded_artifact_id`, optional `briefing_artifact_id`), HTTP `400` `ValidationProblem` (never `422`), and HTTP `409` `MandateConflictProblem` registered in `contracts/validate.py` (`PROBLEM_SCHEMA_SPECS`, `PROBLEM_SAFE_*`, `OPERATION_CONFLICT_VARIANTS`). All new object schemas set `additionalProperties: false` and all new regex patterns are RE2/Rust-`regex`-portable.
- R003: Add durable SSE event `mandate.updated` to `contracts/events.yaml` with `durable: true`, closed `payload_schema`, and matching `entity_bindings.mandate.updated`, leaving all baseline SSE normatives and existing events intact. Register new golden examples (`contracts/examples/mandate-update.json`, `contracts/examples/night-wire-snapshot.json`) in `EXAMPLE_SCHEMA_MAP` and regenerate `apps/web/src/api/schema.d.ts` atomically.
- R004: Implement a pure Rust financial analytics crate (`crates/terminalq-finance/`, `#![forbid(unsafe_code)]`, zero HTTP/store/browser dependencies) computing position weights summing to `100.0 ± 0.1` across holdings (cash included), currency formatting (`$121,890.05`), and `$50`-rounded move approximations with non-breaking space `\u00A0` (`≈\u00A0$8,650`, `≈\u00A0$14,750`, `≈\u00A0$11,200`).
- R005: Enforce explicit single-name cap eligibility (`cap_eligible: true` for single-issuer equities such as `AAPL`, `MSFT`, `NVDA`; `cap_eligible: false` for diversified broad-market/fixed-income ETFs such as `VTI`, `VXUS`, `BND` and `CASH`). Evaluate single-name cap breaches exclusively across `cap_eligible: true` holdings so `AAPL` (22.1%) is flagged over the 15% and 10% caps rather than `VTI` (42.4%). When multiple eligible holdings breach the cap (for example `AAPL` 22.1% and `MSFT` 14.9% under Conservative 10%), flag the largest breach in `BookArtifact.cap_status`, tag every breaching eligible holding with `flags: ["cap"]`, and record secondary breaches in the Provenance & Conflict Ledger.
- R006: Compute portfolio asset-mix drift (`equity_pct = equity_value / total_value * 100` rounded to 1 dp; `drift_pts = equity_pct - target_mix.equity_pct`; demo `93.2% − 84.0% = +9.2 pts → ≈\u00A0$11,200`), `target_mix_display` (`Target 84% eq · 15% FI · 1% cash`), megacap cluster weights (`AAPL 22.1% + MSFT 14.9% + NVDA 8.0% = 45.0%`), mandate vocabulary options (`Conservative 10%`, `Balanced 15%`, `Active 22%`; `5y`/`10y`/`20y`; `us`/`usdm`/`global`), and verbatim mandate summaries (`Balanced · 15% cap · 10Y · US+DM`) on the server.
- R007: Configure the five Night Wire specialists (`ATLAS` desk chief `A`, `MARA` macro strategist `M`, `VIGIL` risk officer `V`, `QUILL` research analyst `Q`, `LEDGER` data steward `L`) as a room profile preset rather than global platform identities. Author the complete deterministic 3-scenario × 3-risk-band synthetic matrix (`str_aapl_earnings`, `str_portfolio_drift`, `str_nvda_print` × `conservative`, `balanced`, `active`) plus `horizon`/`coverage` framing, honest unmatched-prompt scope explanation (preserving frozen `SubmissionResult` `status: unsupported` invariants), missing-quote (`null` → `—`) fixtures, and conflict-first `LedgerArtifact` (`entries: []` preserving baseline `LedgerEntry` compatibility while `provenance_entries` places every `status: "flag"` row in the first 3 rows and `conflict_count` matches flagged rows exactly).
- R008: Implement atomic versioned mandate updates and re-briefings over `terminalq-store`'s serialized transactional `AtomicMutationStore`. Enforce `expected_revision` optimistic concurrency and principal-scoped `idempotency_key` conflict detection (`409 MandateConflictProblem`). Ensure no-op mandate saves (`risk_band`, `horizon`, `coverage` unchanged) create no new mandate version, no new briefing version, and no re-brief work (`changed: false`, `rebrief_status: "unchanged"`).
- R009: On an effective mandate change, atomically commit a new `MandateArtifact` (`version + 1`), mark the prior mandate `superseded`, recompute `BookArtifact` (`cap_status`, `flags`), publish a linked new `BriefingArtifact` (`version + 1`, `supersedes: <prior_briefing_id>`), updated `VerdictArtifact`, updated `LedgerArtifact`, and re-filed dispatches while preserving all prior briefing versions and contributions for side-by-side historical inspection. Emit ordered durable SSE events (`mandate.updated`, `artifact.published`, `contribution.created`) only after commit.
- R010: Separate execution addressing (`SubmissionRequest.addressed_principal_ids` populated from explicit `@agent` mentions) from client-side display filtering (`DeskRail` selection). Filtering changes presentation only and never alters server execution, counts, or stored state; unsupported prompts in synthetic mode return `status: unsupported` with an honest scope explanation naming the three authored scenarios and five specialist remits without fabricating analysis.
- R011: Bundle self-hosted `.woff2` fonts (`Spectral` 400/500/600 normal & italic, `Archivo` 400/500, `Azeret Mono` 400/500) verified by a local asset manifest with zero external font requests. Implement the exact `DESIGN.md` visual token system (`#0E0C09` carbon, `#120F0B` rail, `#161208` panel, `#19140C` card, `#E89842` solid amber masthead with `#18110A` ink, `#F0A44C` amber, `#E9DECB` bone, `#59C07F` green, `#F07A64` dissent red, `#8FB2D6` system blue, `0px` radii, flat hairlines, zero shadows/gradients/glass) and verify every text pair meets ≥4.5:1 contrast.
- R012: Implement the three-column Night Wire shell (`236px | minmax(0,1fr) | 290px`, 46px solid amber Masthead with `TerminalQ`, `PRIVATE WIRE`, `SYNTHETIC DEMO`/`LIVE` badge, `SESS {id}`, static `opened HH:MM UTC`), intermediate breakpoint (`≤1120px`: `204px | 1fr | 262px`, 21px lede, 17px question, scenario label hidden), mobile stack (`≤880px`: `wire → desk → side`, sticky ask zone, 3-column roster, stacked verdict, 52px dispatch inset / 23px rail), narrow masthead (`≤560px`: 40px height, session id and subtitle hidden, single line), and `320px` reflow with zero horizontal page scroll.
- R013: Implement the Left Desk Rail (`THE DESK` / `{n} AGENTS`, `ALL DISPATCHES` row, five agent rows with `28×28` letter marks, callsigns, italic roles, `6×6` status dots paired with text and screen-reader status labels, `aria-pressed` presentation-only filtering, `READING THE DOTS` legend, pinned `SESSION` footer).
- R014: Implement the Center Wire: top bar (`THE WIRE`, `THREAD {id}`, filter label), `THE QUESTION` block, amber-framed `LedeCard` (slug, Spectral headline, serif body, three-column `VerdictStrip` with non-breaking spaces and amber `THE MOVE`, inline red `DISSENT` bar, expandable blue-ruled `SourceChips`, verbatim `foot_note`, briefing version selector comparing preserved prior briefings), `DispatchStack` (continuous vertical amber dispatch rail + `21×21` square letter detents amber/red/outline, `≤3px` blur-in filing animation disabled under `prefers-reduced-motion`, dissent tint and `DISSENT` tag, latency display, expandable source chips, `Show query` mono `<pre>` blocks hidden when `query == null`), and sticky `AskZone` (scenario chips with active amber fill, standard ask input, green `FILE ↵` button, `/` focus, `Escape` clear filter, `@agent` addressing, inline RFC 9457 Problem errors preserving pending drafts).
- R015: Implement the Right Rail panels strictly from server props with zero client-side arithmetic: interactive `MandatePanel` (server-driven `RISK BAND`/`HORIZON`/`COVERAGE` selects from `MandateArtifact.options`, 0.7s amber flash on live summary, disabled during in-flight `PATCH`, revert + inline Problem + preserved focus on error), clickable `BookPanel` (`THE BOOK` tabular mono table with focusable `role="button"` rows that populate the ask input with `Brief the desk on {SYMBOL}.` and focus without auto-submitting, amber/green `book-flag` from `BookArtifact.cap_status`, verbatim `target_mix_display`), and `LedgerPanel` (`{source_count} SOURCES · {conflict_count} CONFLICT(S)`, conflict-first top 3 rows with green `ok`/red `flag`/amber `warn` tags, `SHOW FULL LEDGER` / `COLLAPSE LEDGER` toggle, verbatim `note` footer).
- R016: Assemble the complete Night Wire workspace in `apps/web/` over hooks-owned authenticated REST/SSE transport (`useNightWireDesk`, monotonic watermark, polling fallback, zero `fetch`/`EventSource` inside components) with distinct first-paint skeleton, idle desk, convening (`THE DESK IS READING…`), re-briefing, honest scope-sheet, failed-thread, and panel-isolated retry states plus `aria-live="polite"` announcements without stealing focus.
- R017: Qualify Night Wire with a dedicated Playwright visual-parity, interaction, keyboard, reduced-motion, reflow, and `@axe-core/playwright` regression suite running against the real authenticated synthetic Rust backend (zero MSW, zero route interception) at `1440×900`, `1120×800`, `960×720`, `390×844`, and `320px`.

## Architecture & Technical Constraints

Follow the repository's Rust edition 2024, MSRV 1.85, resolver 3, and `#![forbid(unsafe_code)]` standards. Keep `crates/terminalq-finance/` pure—depending only on already-locked workspace crates (`serde`, `serde_json`, `thiserror`) with zero HTTP, SQLx, Axum, Tokio, or browser dependencies—so every valuation, cap-eligibility, rounding, drift, and scenario invariant is unit- and property-testable in milliseconds.

Persist Night Wire versioned mandates, books, ledgers, briefings, and re-briefings inside `crates/terminalq-runtime/src/night_wire_mandate.rs` and `night_wire_desk.rs` on top of `terminalq-store`'s existing transactional `AtomicMutationStore` (`resource_states`, `durable_events`, `idempotency_records`). This avoids colliding with `terminalq-02-rooms` SQLite schema migrations (`0004_rooms_multi_bot.sql`) and `crates/terminalq-store/src/lib.rs`, allowing `06-night-wire` and `02-rooms` to execute in parallel after `01-foundation`. Mount `PATCH /api/v1/rooms/{room_id}/mandate` inside `crates/terminalq-api/src/submission.rs` (`submission::router`), keeping `crates/terminalq-api/src/server.rs` untouched by `06-night-wire`.

Honor every additive `/api/v1` constraint in `contracts/validate.py`:
- Leave `contracts/v1-baseline.json` and `BASELINE_DIGEST` untouched.
- Never widen baseline enums (`Artifact.oneOf`, `artifact.published.artifact_kind`, `Participant.role`, `Contribution.kind`, `EvidenceItem.source_kind`, `MandateCap.cap_status`, `FilingProgress.status`, `cause.kind`) or edit baseline `required`, `type`, `pattern`, or `description` fields.
- Never add properties to the five locked schemas (`Problem`, `ProblemFieldError`, `BootstrapRequest`, `Principal`, `Session`).
- Keep `LedgerArtifact.entries: LedgerEntry[]` required/unchanged (`[]` when no accounting reserve rows apply; never fabricate `amount: 0` on provenance rows) and carry Night Wire provenance rows in optional `LedgerArtifact.provenance_entries: ProvenanceLedgerEntry[]`.
- Use HTTP `400` `ValidationProblem` (never `422`), register `MandateConflictProblem` (HTTP `409`) in `contracts/validate.py` (`PROBLEM_SCHEMA_SPECS`, `PROBLEM_SAFE_*`, `OPERATION_CONFLICT_VARIANTS`), register new golden examples in `EXAMPLE_SCHEMA_MAP`, and keep all new regex patterns strictly RE2/Rust-`regex`-portable.
- Serialize `T601` with other PRDs' contract tasks (`01-foundation:T106`, `05-qualification:T518`, `02-rooms:T201`) so `contracts/openapi.yaml`, `contracts/events.yaml`, `contracts/validate.py`, and `apps/web/src/api/schema.d.ts` evolve cleanly without merge conflicts.

Isolate all Night Wire frontend modules under `apps/web/src/nightwire/` and tests under `apps/web/tests/nightwire/` with a dedicated Playwright config (`apps/web/e2e/night-wire.playwright.config.ts`) so `06-night-wire` has zero file collisions with `01-foundation`, `02-rooms`, `03-runtime`, `04-memory-services`, or `05-qualification`. Components accept typed props only; hooks own all HTTP and fetch-based SSE transport. All loopback URLs bind strictly to IPv4 loopback `127.0.0.1`.

## Features

### F001: Strictly additive `/api/v1` Night Wire contract extensions & mandate conflict schema

Define the complete Night Wire API, mandate update endpoint, durable `mandate.updated` event, conflict problem schema, golden examples, and regenerated TypeScript types without breaking `contracts/v1-baseline.json`.

**Requirements:** R001, R002, R003

### F002: Server-owned Night Wire financial analytics engine & deterministic 3×3 scenario matrix

Compute portfolio valuation, explicit single-name cap eligibility, `$50`-rounded move approximations, portfolio drift, conflict-first provenance ledgers, the five-agent room preset, and all nine scenario × risk-band fixtures in pure Rust.

**Requirements:** R004, R005, R006, R007

### F003: Versioned mandate re-briefing persistence, synthetic desk runtime & REST/SSE endpoints

Persist versioned mandates and linked re-briefings atomically with optimistic concurrency, idempotency, no-op short-circuiting, prior-briefing preservation, separated `@agent` addressing, and authenticated REST/SSE delivery.

**Requirements:** R008, R009, R010

### F004: Impeccable Night Wire design tokens, self-hosted fonts, Desk Rail, Center Wire & Right Rail

Rebuild the approved Impeccable Night Wire visual system, three-column editorial layout, continuous amber dispatch rail, verdict strip, dissent line, expandable provenance/queries, sticky ask zone, and interactive Mandate/Book/Ledger panels.

**Requirements:** R011, R012, R013, R014, R015

### F005: Night Wire workspace integration & Playwright visual-parity qualification

Assemble the full Night Wire room workspace with live SSE re-briefing, historical briefing comparison, and panel-isolated recovery states, then verify visual, interaction, keyboard, reduced-motion, contrast, axe, and `320px` reflow parity against the real synthetic backend.

**Requirements:** R016, R017

## Tasks

### T601: Add strictly additive Night Wire v1 contract extensions, mandate endpoint and conflict schema

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** contracts/openapi.yaml, contracts/events.yaml, contracts/validate.py, contracts/examples/mandate-update.json, contracts/examples/night-wire-snapshot.json, apps/web/src/api/schema.d.ts

Extend the v1 OpenAPI and SSE contracts strictly additively for all Night Wire visual, mandate, book, ledger, participant, contribution, starter, and addressing fields, update `contracts/validate.py` registries, add golden examples, and regenerate `apps/web/src/api/schema.d.ts` atomically. Runs in the serialized contract wave after `01-foundation:T106` and `05-qualification:T518`.

**Acceptance criteria:**

- When `contracts/openapi.yaml` and `contracts/events.yaml` add the optional Night Wire fields on `VerdictArtifact`, `MandateArtifact`, `Position`, `BookArtifact`, `LedgerArtifact` (`source_count`, `conflict_count`, `provenance_entries`, `note` preserving baseline `LedgerEntry` compatibility), `Participant`, `Contribution`, `RoomSnapshot`, `FilingProgress`, and `SubmissionRequest`, plus `PATCH /api/v1/rooms/{room_id}/mandate` (`roomMandateUpdate`, `400` `ValidationProblem`, `409` `MandateConflictProblem`, `cookieAuth`, `Cache-Control: no-store`) and durable event `mandate.updated` with `entity_bindings`, then `./scripts/validate-contracts` passes with `contracts/v1-baseline.json` and `BASELINE_DIGEST` untouched.
- When every new schema and regex pattern is inspected, then all new object schemas set `additionalProperties: false`, zero credential-shaped field names appear, all new patterns are RE2/Rust-`regex`-portable, and `contracts/examples/mandate-update.json` and `contracts/examples/night-wire-snapshot.json` validate via `EXAMPLE_SCHEMA_MAP`.
- When browser types are regenerated into `apps/web/src/api/schema.d.ts`, then `npm --prefix apps/web run typecheck` passes with zero contract drift.

**Verification:**

- `./scripts/validate-contracts` (covers 1, 2)
- `npm --prefix apps/web run typecheck` (covers 3)

### T602: Create `terminalq-finance` crate with portfolio valuation, cap eligibility and drift analytics

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-finance/Cargo.toml, crates/terminalq-finance/src/lib.rs, crates/terminalq-finance/src/valuation.rs, crates/terminalq-finance/src/cap_policy.rs, crates/terminalq-finance/src/drift.rs, crates/terminalq-finance/tests/analytics_tdd.rs

Establish the pure, `#![forbid(unsafe_code)]` Rust analytics crate using only workspace-locked dependencies (`serde`, `serde_json`, `thiserror`; refresh `Cargo.lock` for the new workspace member before locked verification) to own portfolio weights, explicit single-name cap eligibility, `$50`-rounded move approximations, portfolio drift, and mandate vocabulary.

**Acceptance criteria:**

- When the demo book (`AAPL`, `MSFT`, `VTI`, `NVDA`, `VXUS`, `BND`, `CASH` totaling `$121,890.05`) is valued, then position `weight_pct` values sum to `100.0 ± 0.1`, totals format verbatim as `$121,890.05`, and `null` quotes/changes (`CASH` or missing prices) render `—` without client arithmetic.
- When single-name cap eligibility is evaluated across `Conservative` (10%), `Balanced` (15%), and `Active` (22%) mandates, then only `cap_eligible: true` single-issuer equities (`AAPL`, `MSFT`, `NVDA`) are eligible while broad ETFs (`VTI`, `VXUS`, `BND`) and `CASH` have `cap_eligible: false`; `AAPL` (22.1%) is flagged as the primary breach (`+7.1 pts → ≈\u00A0$8,650` at 15%, `+12.1 pts → ≈\u00A0$14,750` at 10%), multiple breaches under Conservative 10% tag both `AAPL` and `MSFT` with `flags: ["cap"]` while reporting secondary breaches for the ledger, and `VTI` (42.4%) is never flagged as a single-name breach.
- When portfolio drift and megacap cluster metrics are computed against the `84 / 15 / 1` target mix, then equity weight (`93.2%`) minus target (`84.0%`) produces `+9.2 pts` and `$50`-rounded transfer `≈\u00A0$11,200`, megacap cluster sums `AAPL 22.1% + MSFT 14.9% + NVDA 8.0% = 45.0%`, and `MandateArtifact.summary` / `options` derive strictly from the server vocabulary.

**Verification:**

- `cargo test --locked -p terminalq-finance --test analytics_tdd` (covers 1, 2, 3)

### T603: Author Night Wire 5-agent preset, 3×3 scenario matrix, provenance ledger and scope fallback

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-finance/src/preset.rs, crates/terminalq-finance/src/scenarios.rs, crates/terminalq-finance/src/ledger.rs, crates/terminalq-finance/src/fixtures/scenarios_matrix.json, crates/terminalq-finance/src/lib.rs, crates/terminalq-finance/tests/scenarios_matrix_tdd.rs
**Dependencies:** T601, T602

Define the five-agent Night Wire room preset, all nine deterministic scenario × risk-band cells (resolving Astra Gap #4), horizon/coverage framing, conflict-first Provenance & Conflict Ledger construction, honest scope-sheet explanations, and missing-quote/failure fixtures inside `crates/terminalq-finance/`.

**Acceptance criteria:**

- When the Night Wire preset is instantiated for a room, then `ATLAS` (`A`), `MARA` (`M`), `VIGIL` (`V`), `QUILL` (`Q`), and `LEDGER` (`L`) are returned as room-profile participants with callsigns, marks, specialties, and ≤40-char activity strings without hardcoding them as global platform invariants.
- When all nine cells of `{str_aapl_earnings, str_portfolio_drift, str_nvda_print} × {conservative, balanced, active}` are resolved, then every cell produces five attributed dispatches, a synthesized lede with 3-column verdict strip matching the settled stances (Conservative AAPL = `CAP NOW`, Balanced AAPL = `HOLD & TRIM`, Active AAPL = `HOLD THROUGH`; Conservative Drift = `CAP, THEN REBALANCE`, Balanced Drift = `REBALANCE`, Active Drift = `TOLERATE DRIFT`; Conservative NVDA = `HOLD · NO ADD`, Balanced NVDA = `HOLD THROUGH PRINT`, Active NVDA = `HOLD · ADD AFTER`), linked `VIGIL` dissent, server-computed numbers matching `T602`, and non-empty `SourceRef` provenance on every lede and dispatch.
- When the Provenance & Conflict Ledger or unmatched/degraded fixtures are constructed, then `LedgerArtifact.entries` remains `[]` (preserving baseline `LedgerEntry` compatibility), `provenance_entries` places every `status: "flag"` conflict row within the first 3 rows with `conflict_count` matching flagged entries exactly, unmatched prompts produce an honest scope explanation naming the three scenarios and five remits without fabricated claims, and missing-quote fixtures emit `null` numeric fields with `—` displays.

**Verification:**

- `cargo test --locked -p terminalq-finance --test scenarios_matrix_tdd` (covers 1, 2, 3)

### T604: Implement atomic versioned mandate persistence and re-briefing coordinator

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/Cargo.toml, crates/terminalq-runtime/src/night_wire_mandate.rs, crates/terminalq-runtime/src/lib.rs, crates/terminalq-runtime/tests/mandate_rebrief_tdd.rs
**Dependencies:** T601, T602

Persist Night Wire versioned mandates and linked re-briefings atomically via `terminalq-store`'s `AtomicMutationStore` (zero edits to `crates/terminalq-store/`), enforcing optimistic concurrency, idempotency, no-op short-circuiting, and non-destructive historical briefing preservation.

**Acceptance criteria:**

- When an effective mandate change (`risk_band`, `horizon`, or `coverage`) is committed with a matching `expected_revision`, then the store atomically persists a new `MandateArtifact` (`version + 1`, `status: "current"`), marks the prior mandate `superseded`, publishes a linked `BriefingArtifact` (`version + 1`, `supersedes: <prior_id>`) alongside recomputed `BookArtifact`, `VerdictArtifact`, `LedgerArtifact`, and dispatches, preserves every prior briefing version intact, and emits ordered `mandate.updated` and `artifact.published` durable events in the same SQLite transaction.
- When a mandate save specifies identical `risk_band`, `horizon`, and `coverage` values to the current active mandate, then no new mandate version, no new briefing version, and no re-brief work or durable events are created, and the result reports `changed: false` and `rebrief_status: "unchanged"`.
- When a mandate update carries a stale `expected_revision` or reuses an `idempotency_key` with a different request payload, then the mutation fails closed with a conflict error without altering committed state; replaying an identical `idempotency_key` + payload returns the original result without duplicate versions.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test mandate_rebrief_tdd` (covers 1, 2, 3)

### T605: Wire Night Wire 5-agent synthetic desk runtime, starter routing and snapshot enrichment

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/night_wire_desk.rs, crates/terminalq-runtime/src/night_wire.rs, crates/terminalq-runtime/src/submission.rs, crates/terminalq-runtime/src/lib.rs, crates/terminalq-runtime/tests/night_wire_desk_tdd.rs
**Dependencies:** T603, T604

Connect the `terminalq-finance` 5-agent preset, 3×3 scenario matrix, and versioned mandate coordinator into `terminalq-runtime` so synthetic Night Wire submissions, starter routing, separated `@agent` addressing, and snapshot enrichment run deterministically offline through SQLite.

**Acceptance criteria:**

- When a reader opens or submits to a synthetic Night Wire room with `starter_id` (`str_aapl_earnings`, `str_portfolio_drift`, or `str_nvda_print`) or a matching prompt under any risk band, then the runtime deterministically persists five attributed dispatches (`MARA`, `VIGIL`, `QUILL`, `LEDGER`, `ATLAS`), an `ATLAS` synthesis, enriched `VerdictArtifact`, `MandateArtifact`, `BookArtifact`, `LedgerArtifact`, `Participant` live fields, and `RoomSnapshot.starters[]` with zero external network requests.
- When `SubmissionRequest.addressed_principal_ids` names specific specialists, then execution records and respects addressing independently of client display filtering; when an unsupported synthetic prompt is submitted, then `SubmissionResult` returns `status: "unsupported"` with an honest scope explanation, `lede: null`, `dispatches: []`, and `artifact_ids: []` satisfying the frozen `SubmissionResult` contract.
- When the process restarts after a committed submission or mandate re-briefing, then reopening the room reproduces identical snapshots, preserved prior briefing versions, and monotonic event watermarks.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test night_wire_desk_tdd` (covers 1, 2, 3)

### T606: Expose `PATCH /api/v1/rooms/{room_id}/mandate` and enriched Night Wire REST/SSE routes

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-api/Cargo.toml, crates/terminalq-api/src/night_wire_mandate.rs, crates/terminalq-api/src/submission.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-api/tests/mandate_api_tdd.rs, crates/terminalq-api/tests/night_wire_snapshot_api_tdd.rs
**Dependencies:** T605

Expose `PATCH /api/v1/rooms/{room_id}/mandate` inside `submission::router(...)` (avoiding `server.rs` contention with `02-rooms`), enrich `GET /api/v1/rooms/{room_id}/snapshot` and `POST /api/v1/rooms/{room_id}/submissions` with the additive Night Wire fields, and deliver ordered `mandate.updated` SSE frames.

**Acceptance criteria:**

- When an authenticated room owner calls `PATCH /api/v1/rooms/{room_id}/mandate` with valid changes, then the API returns HTTP `200` with `Cache-Control: no-store` and `MandateUpdateResult`, streams ordered `mandate.updated` and `artifact.published` frames over `/api/v1/rooms/{room_id}/events`, and subsequent `GET /api/v1/rooms/{room_id}/snapshot` returns both the current and preserved superseded briefing versions plus updated book cap status.
- When an unauthenticated caller, disallowed host/origin, unauthorized principal, invalid field/unknown property, or stale revision / conflicting idempotency key calls `PATCH /api/v1/rooms/{room_id}/mandate`, then the server fails closed with RFC 9457 `401`, `403`, `400 ValidationProblem` (never `422`), or `409 MandateConflictProblem` without echoing sensitive input or mutating committed state.
- When `POST /api/v1/rooms/{room_id}/submissions` receives `starter_id` and `addressed_principal_ids`, then the server validates identifiers, executes the corresponding scenario or honest unsupported scope response, and `GET /api/v1/rooms/{room_id}/snapshot` returns every additive Night Wire field conforming to `contracts/openapi.yaml`.

**Verification:**

- `cargo test --locked -p terminalq-api --test mandate_api_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-api --test night_wire_snapshot_api_tdd` (covers 1, 3)

### T607: Bundle self-hosted Night Wire typography, Impeccable tokens, shell grid and Masthead

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/nightwire/tokens.css, apps/web/src/nightwire/fonts.css, apps/web/src/nightwire/layout.css, apps/web/src/nightwire/Masthead.tsx, apps/web/public/fonts/nightwire/manifest.json, apps/web/tests/nightwire/tokens-and-masthead.test.tsx

Bundle self-hosted Spectral (400/500/600 normal & italic), Archivo (400/500), and Azeret Mono (400/500) `.woff2` assets under `apps/web/public/fonts/nightwire/` (tracked by `manifest.json`), codify exact `DESIGN.md` tokens, zero-radius flat hairlines, responsive 3-column grid breakpoints, and the solid amber `Masthead`.

**Acceptance criteria:**

- When `fonts.css` and `apps/web/public/fonts/nightwire/manifest.json` are verified, then every Spectral, Archivo, and Azeret Mono `.woff2` face resolves locally with matching SHA-256 digests and zero remote font URLs exist.
- When `tokens.css` and `layout.css` are inspected, then exact `DESIGN.md` colors (`#0E0C09`, `#120F0B`, `#161208`, `#19140C`, `#E89842`, `#18110A`, `#F0A44C`, `#E9DECB`, `#59C07F`, `#F07A64`, `#8FB2D6`), `border-radius: 0`, flat hairlines, zero shadows/gradients, and breakpoints (`236px | minmax(0,1fr) | 290px`, `≤1120px`, `≤880px` wire→desk→side, `≤560px`, `prefers-reduced-motion: reduce`) are declared verbatim.
- When `Masthead` renders for synthetic and live modes, then it displays `TerminalQ`, `PRIVATE WIRE`, `SYNTHETIC DEMO` (or `LIVE`), `SESS {id}`, and static `opened HH:MM UTC` from typed props without client clock ticking or network calls.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2, 3)
- `npm --prefix apps/web test -- tests/nightwire/tokens-and-masthead.test.tsx` (covers 1, 2, 3)

### T608: Build Night Wire API hooks, Desk Rail roster filter and session footer

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/nightwire/api.ts, apps/web/src/nightwire/useNightWireDesk.ts, apps/web/src/nightwire/DeskRail.tsx, apps/web/src/nightwire/desk-rail.css, apps/web/tests/nightwire/desk-rail.test.tsx
**Dependencies:** T601, T607

Create the typed hooks owning authenticated Night Wire REST/SSE transport (including `PATCH /api/v1/rooms/{room_id}/mandate`, monotonic watermark application, and polling fallback) and the prop-driven Left Desk Rail component.

**Acceptance criteria:**

- When `useNightWireDesk` connects to snapshot, submission, mandate PATCH, and SSE endpoints using types from `apps/web/src/api/schema.d.ts`, then components make zero direct `fetch`/`EventSource` calls, stale revisions are ignored monotonically, and `mandate.updated` / `artifact.published` events converge cleanly on the authoritative snapshot.
- When `DeskRail` renders a Night Wire participant list, then it displays `THE DESK` / `{n} AGENTS`, the `ALL DISPATCHES` row (`all` mark, *the full thread*, `{filed} filed`), five agent rows (`28×28` letter mark, uppercase callsign, Spectral italic role, `6×6` status dot paired with visible activity text and screen-reader status wording), the `READING THE DOTS` legend, and the pinned `SESSION` footer (`{session_id} · opened HH:MM UTC`).
- When a reader clicks an agent row, clicks it again, or clicks `ALL DISPATCHES`, then `aria-pressed` and selection styling update presentation-only filtering without mutating server state or altering thread counts.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2, 3)
- `npm --prefix apps/web test -- tests/nightwire/desk-rail.test.tsx` (covers 1, 2, 3)

### T609: Build Center Wire: Question, amber Lede Card, 3-col Verdict Strip, Dispatch Rail and Ask Zone

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/nightwire/LedeCard.tsx, apps/web/src/nightwire/DispatchStack.tsx, apps/web/src/nightwire/AskZone.tsx, apps/web/src/nightwire/wire.css, apps/web/src/nightwire/mentions.ts, apps/web/tests/nightwire/wire-components.test.tsx
**Dependencies:** T601, T607

Build the prop-driven Center Wire components reproducing the Impeccable mockup's editorial hierarchy, continuous amber dispatch rail with square letter detents, inline dissent, expandable blue-ruled provenance chips, mono query blocks, and sticky Ask Zone.

**Acceptance criteria:**

- When `LedeCard` renders server-provided briefing and verdict artifacts, then it displays the amber-framed card (`#19140C`), slug row, Spectral headline and serif body, 3-column Verdict Strip (`STANCE`, amber `THE MOVE` preserving non-breaking spaces, `WINDOW`), inline red-tinted `DISSENT` bar (only when dissent exists), expandable blue-ruled source chips (`aria-expanded`), and verbatim `foot_note`.
- When `DispatchStack` renders dispatches with an optional presentation filter, then it draws the continuous vertical amber rail and `21×21` square letter detents (amber filed, red dissent, outline pending), applies the `≤3px` blur-in filing motion disabled under `prefers-reduced-motion`, shows `DISSENT` tags and red ground tint on dissenting dispatches, toggles expandable blue-ruled source chips, and renders `Show query`/`Hide query` mono `<pre>` blocks only when `query != null`.
- When `AskZone` renders scenario chips, the standard ask input, green `FILE ↵` submit button, and hint line, then `/` focuses the input when not typing, `Escape` clears an active agent filter without wiping text, clicking a scenario chip invokes submission with `starter_id`, `@risk`/`@macro`/`@quill`/`@ledger`/`@atlas` parses into `addressed_principal_ids` separately from filtering, and server RFC 9457 errors render inline while preserving the pending draft.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2, 3)
- `npm --prefix apps/web test -- tests/nightwire/wire-components.test.tsx` (covers 1, 2, 3)

### T610: Build interactive Right Rail panels: Mandate selects, clickable Book table and conflict-first Ledger

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/nightwire/MandatePanel.tsx, apps/web/src/nightwire/BookPanel.tsx, apps/web/src/nightwire/LedgerPanel.tsx, apps/web/src/nightwire/side-rail.css, apps/web/tests/nightwire/right-rail.test.tsx
**Dependencies:** T601, T607

Implement the prop-driven Right Rail panels rendering server-authoritative Mandate dropdowns, clickable Book table with cap flag and target mix, and conflict-first Provenance & Conflict Ledger with zero frontend financial arithmetic.

**Acceptance criteria:**

- When `MandatePanel` renders from `MandateArtifact`, then `RISK BAND`, `HORIZON`, and `COVERAGE` options and labels come exclusively from `MandateArtifact.options`, changing a select triggers `onUpdateMandate` while disabling selects in flight, a successful update flashes the verbatim `summary` amber (`prefers-reduced-motion` safe), and an error reverts the select, displays the inline RFC 9457 Problem, and keeps keyboard focus on the select.
- When `BookPanel` renders from `BookArtifact`, then it displays the tabular mono `SYMBOL / WEIGHT / LAST / CHG` table verbatim (green positive, red negative, `—` for null values), makes every row a focusable `role="button"` whose click/Enter/Space prefills the ask input with `Brief the desk on {SYMBOL}.` and focuses it without auto-submitting, and renders verbatim `cap_status.text` (amber `over` / green `inside`) and `target_mix_display`.
- When `LedgerPanel` renders from `LedgerArtifact`, then the header displays `{source_count} SOURCES · {conflict_count} CONFLICT(S)` with proper pluralization, the first 3 rows always include every `status: "flag"` conflict entry using green/red/amber tag borders, `SHOW FULL LEDGER` / `COLLAPSE LEDGER` toggles remaining rows with `aria-expanded`, and `LedgerArtifact.note` closes the rail verbatim.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2, 3)
- `npm --prefix apps/web test -- tests/nightwire/right-rail.test.tsx` (covers 1, 2, 3)

### T611: Assemble Night Wire workspace with live SSE re-briefing, version history and recovery states

**Feature:** F005
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/nightwire/NightWireWorkspace.tsx, apps/web/src/nightwire/BriefingHistoryBar.tsx, apps/web/src/nightwire/states.tsx, apps/web/src/TerminalQApp.tsx, apps/web/tests/nightwire/workspace-integration.test.tsx
**Dependencies:** T608, T609, T610

Compose all Night Wire components into `NightWireWorkspace`, mount it in `TerminalQApp` for `night_wire` profile rooms, expose preserved prior briefing comparison after mandate re-briefs, and wire all loading, idle, convening, re-briefing, honest scope-sheet, and panel-isolated error states.

**Acceptance criteria:**

- When a `night_wire` room loads in `TerminalQApp`, then `NightWireWorkspace` renders `Masthead`, `DeskRail`, Center Wire (`LedeCard`, `DispatchStack`, `AskZone`), and Right Rail (`MandatePanel`, `BookPanel`, `LedgerPanel`) wired end to end through `useNightWireDesk` with book-row prefill, scenario chips, `@agent` addressing, and presentation-only roster filtering.
- When a mandate change triggers a re-briefing, then the wire transitions cleanly through re-briefing into the updated version while `BriefingHistoryBar` lets the reader inspect preserved prior briefing versions without losing historical verdicts, dispatches, or evidence.
- When first-paint loading, idle desk, convening (`THE DESK IS READING…`), honest unmatched-prompt scope explanation, thread failure, or an isolated panel error occurs, then each state renders distinctly with panel-scoped retry actions and batched `aria-live="polite"` announcements that never steal focus.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2, 3)
- `npm --prefix apps/web test -- tests/nightwire/workspace-integration.test.tsx` (covers 1, 2, 3)

### T612: Add Playwright visual-parity, interaction, axe and reflow suite against the real synthetic backend

**Feature:** F005
**Priority:** critical
**Type:** feature
**Likely files:** apps/web/e2e/night-wire.playwright.config.ts, apps/web/e2e/night-wire-parity.spec.ts, apps/web/e2e/night-wire-interactions.spec.ts, apps/web/e2e/night-wire-baselines/manifest.json, apps/web/tests/nightwire/contrast-tokens.test.ts, docs/night-wire-parity.md
**Dependencies:** T606, T611

Verify full Impeccable visual parity, interactive journeys, WCAG 2.2 AA accessibility, contrast ratios, reduced motion, and `320px` reflow using Playwright against the real authenticated synthetic Rust backend (zero MSW, zero route interception; runs after `05-qualification:T512`/`T513` provision `@playwright/test` and `@axe-core/playwright` in `apps/web/package.json`, keeping Night Wire's config isolated in `apps/web/e2e/night-wire.playwright.config.ts` so it never collides with `apps/web/playwright.config.ts`).

**Acceptance criteria:**

- When Playwright renders the real authenticated synthetic Night Wire room at `1440×900`, `1120×800`, `960×720`, and `390×844`, then computed tokens (`#0E0C09`, `#E89842`, `0px` radii, zero box-shadows, loaded local Spectral/Archivo/Azeret Mono faces), first-viewport visibility at `1440×900`, and baseline screenshots pass within ≤0.5% perceptual diff, and `contrast-tokens.test.ts` proves every `DESIGN.md` foreground/background pair is ≥4.5:1.
- When interactive E2E journeys execute against the live synthetic Rust server without MSW, then all three scenarios (`AAPL · EARNINGS`, `PORTFOLIO DRIFT`, `NVDA · THE PRINT`) × three risk bands (`Conservative`, `Balanced`, `Active`) re-brief cleanly while preserving prior briefing versions, no-op mandate saves emit no new version, book rows prefill the ask bar, roster clicks + `Escape` filter presentation-only, `/` focuses the input, `@agent` addresses specialists, source chips + `Show query` + `SHOW FULL LEDGER` toggle cleanly, and an unmatched prompt renders an honest scope explanation.
- When `@axe-core/playwright`, `prefers-reduced-motion: reduce`, keyboard-only tab walkthrough, and `320px` reflow assertions run across every state, then 0 WCAG 2.2 AA violations occur, animations are suppressed under reduced motion, focus is preserved across live updates, and `scrollWidth <= clientWidth` holds at `320px` outside `<pre>` query blocks.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2, 3)
- `npm --prefix apps/web test -- tests/nightwire/contrast-tokens.test.ts` (covers 1)
- `npx --prefix apps/web playwright test -c e2e/night-wire.playwright.config.ts e2e/night-wire-parity.spec.ts e2e/night-wire-interactions.spec.ts` (covers 1, 2, 3)

## Edge Cases & Failure Modes

- **No-op mandate edit:** Submitting `PATCH /api/v1/rooms/{room_id}/mandate` with unchanged `risk_band`, `horizon`, and `coverage` returns `200` with `changed: false` and `rebrief_status: "unchanged"`, creates zero new mandate/briefing versions, and avoids re-brief animations.
- **Competing mandate edit or key mismatch:** A stale `expected_revision` or reused `idempotency_key` with different parameters fails closed with HTTP `409 MandateConflictProblem`; the UI reverts the select to its server-authoritative value, preserves focus, and shows an inline problem message.
- **Multiple eligible cap breaches:** Under `Conservative` (10% cap), both `AAPL` (22.1%) and `MSFT` (14.9%) exceed the cap while `VTI` (42.4%, `cap_eligible: false`) is excluded. The server flags `AAPL` as the primary `BookArtifact.cap_status` breach, sets `flags: ["cap"]` on both `AAPL` and `MSFT`, and logs the secondary `MSFT` breach in `LedgerArtifact.provenance_entries`.
- **Missing quotes or cash positions:** Holdings with `last_price: null` or `change_pct: null` (such as `CASH` or a missing quote fixture) render `—` with neutral color styling and never invent `0.00` prices or `0.00%` changes.
- **Unmatched synthetic question:** Submitting an unsupported free-form prompt returns `SubmissionResult.status = "unsupported"` with a non-empty honest `scope_explanation`, `lede: null`, and `dispatches: []` (honoring frozen baseline schema invariants), while the UI displays an honest scope-sheet notice rather than fabricated analysis.
- **Failed optional panel or SSE interruption:** A panel failure renders a panel-scoped `ProblemCard` with retry while keeping the wire readable; SSE gaps or `reset` trigger monotonic snapshot recovery and polling fallback without duplicating visible dispatches.

## Acceptance Criteria

- When `./scripts/validate-contracts` runs after adding all Night Wire contract extensions, `PATCH /api/v1/rooms/{room_id}/mandate`, `MandateConflictProblem`, and durable event `mandate.updated`, then validation succeeds with `contracts/v1-baseline.json` untouched and zero TypeScript codegen drift.
- When `crates/terminalq-finance` evaluates the demo book across all three risk bands, then `AAPL` (22.1%) is flagged as the single-name breach (`+7.1 pts → ≈\u00A0$8,650` Balanced, `+12.1 pts → ≈\u00A0$14,750` Conservative), `VTI` (42.4%) is excluded via `cap_eligible: false`, and portfolio drift computes `93.2% − 84.0% = +9.2 pts → ≈\u00A0$11,200`.
- When all nine scenario × risk-band combinations run in synthetic mode, then each produces deterministic five-agent dispatches, settled stance copy, linked `VIGIL` dissent, and a conflict-first provenance ledger with `conflict_count` matching `status: "flag"` entries placed in the top 3 rows.
- When a reader edits the mandate in the right rail and saves an effective change, then `PATCH /api/v1/rooms/{room_id}/mandate` commits a new mandate version and linked re-briefing atomically over SSE, updates the verdict strip, book cap flag, and dispatches, and keeps prior briefing versions inspectable.
- When a reader saves an unchanged mandate or submits a stale `expected_revision`, then no-op saves emit no version or work and stale saves return `409` and revert the select cleanly.
- When Playwright exercises the real authenticated synthetic Night Wire room at `1440×900`, `1120×800`, `960×720`, `390×844`, and `320px`, then visual baselines pass within ≤0.5% diff, self-hosted fonts render with zero external requests, every interaction and keyboard shortcut works, `@axe-core/playwright` reports 0 WCAG 2.2 AA violations, and `320px` reflow has zero page horizontal overflow.

## Risks

- **Visual drift away from Impeccable Night Wire:** Enforced by exact `DESIGN.md` token tests, computed CSS assertions (0px radius, zero shadows, exact hex values), contrast verification, and ≤0.5% Playwright baseline diffs at four reference viewports.
- **Accidental v1 contract breakage:** Prevented by keeping all new fields optional, preserving `LedgerArtifact.entries: LedgerEntry[]` unchanged, avoiding baseline enum widening, and gating `T601` on `./scripts/validate-contracts` with `v1-baseline.json` untouched.
- **Parallel merge contention with `02-rooms`:** Minimized by placing Night Wire analytics in dedicated `crates/terminalq-finance/`, mandate persistence over existing `AtomicMutationStore` (zero edits to `crates/terminalq-store/`), route mounting inside `submission::router` (zero edits to `server.rs`), and UI under `apps/web/src/nightwire/`; only the serialized contract wave (`T601` vs `T201`) and additive `pub mod` lines in `crates/terminalq-runtime/src/lib.rs` require merge sequencing.
- **Client-side financial arithmetic creeping into React:** Prevented by passing pre-formatted server display strings verbatim (`move_summary`, `last_display`, `change_display`, `cap_status.text`, `target_mix_display`, `summary`) and verifying prop-driven rendering in component tests.

## Rollout, Observability & Rollback

Roll out Night Wire behind the default synthetic mode after `terminalq-01-foundation` completes, in parallel with `terminalq-02-rooms` (serializing only the contract wave `T601` / `T201`). Run `cargo test --locked -p terminalq-finance`, `cargo test --locked -p terminalq-runtime`, `cargo test --locked -p terminalq-api`, `./scripts/validate-contracts`, Vitest unit/component tests, and the Playwright visual-parity suite against the real synthetic backend before promoting Night Wire as the default profile experience.

Emit redacted, structured local diagnostics for mandate PATCH latency, no-op vs effective re-brief counts, conflict/stale-revision rejection counts, and SSE delivery lag—excluding holdings, prompt text, and credentials.

If a regression occurs in visual parity, financial analytics, or mandate re-briefing, revert the affected Night Wire module or fall back to the prior reviewed release without downgrading SQLite schemas or mutating preserved historical briefings.

## Decisions

- D001: **Astra Gap #4 stance resolution:** Authoritative conservative stances are `CAP NOW` for `str_aapl_earnings` (`−12.1 pts to 10% · ≈\u00A0$14,750`), `CAP, THEN REBALANCE` for `str_portfolio_drift` (`≈\u00A0$11,200 to BND + cap at 10%`), and `HOLD · NO ADD` for `str_nvda_print` (`no change · 8.0% weight`).
- D002: **Astra Gap #5 single-name cap eligibility:** Every holding carries an explicit server-owned `cap_eligible: boolean` derived from its asset classification (`SingleNameEquity` → `true`; `BroadMarketEtf`, `FixedIncomeEtf`, `Cash` → `false`). Single-name cap evaluation runs strictly over `cap_eligible == true` holdings (`AAPL`, `MSFT`, `NVDA`), flagging the largest breach in `BookArtifact.cap_status`, tagging every breaching eligible holding with `flags: ["cap"]`, and recording secondary breaches in `LedgerArtifact.provenance_entries`.
- D003: **Astra Gap #5 megacap cluster math:** Correct the legacy mockup text typo (`MSFT 22.0%`) by computing megacap cluster concentration directly from authoritative book weights (`AAPL 22.1% + MSFT 14.9% + NVDA 8.0% = 45.0%`).
- D004: **Astra Gap #7 non-destructive re-briefing:** Effective mandate updates always create a new `MandateArtifact` (`version + 1`) and linked `BriefingArtifact` (`version + 1`, `supersedes: <prior_id>`), marking prior artifacts `superseded` while preserving them intact for historical inspection. No-op mandate saves emit no version, event, or re-brief work.
- D005: **Strictly additive Provenance & Conflict Ledger design:** Preserve baseline `LedgerArtifact.entries: LedgerEntry[]` unchanged (`[]` when no accounting reserve entries apply; never fabricate `amount: 0`) and deliver Night Wire provenance and conflict rows via optional `source_count`, `conflict_count`, `provenance_entries: ProvenanceLedgerEntry[]` (all `status: "flag"` entries placed in the first 3 rows), and `note`.
- D006: **HTTP status and conflict codes:** Use HTTP `400 ValidationProblem` for all validation failures (replacing legacy `422`) and HTTP `409 MandateConflictProblem` (registered in `contracts/validate.py` `PROBLEM_SCHEMA_SPECS` and `OPERATION_CONFLICT_VARIANTS`) for stale `expected_revision` or conflicting `idempotency_key` updates on `PATCH /api/v1/rooms/{room_id}/mandate`.
- D007: **Unmatched synthetic prompt contract alignment:** Unmatched free-form synthetic prompts return `SubmissionResult.status = "unsupported"` with `lede: null`, `dispatches: []`, `artifact_ids: []`, and a structured honest `scope_explanation` naming the three authored scenarios and five specialist remits, honoring the frozen `SubmissionResult` `allOf` invariant while displaying an honest scope-sheet card in the UI.
- D008: **Active-band AAPL tolerance rule:** Under `Active` (22% cap), `AAPL` at 22.1% (`+0.1 pts`, within the ≤0.5 pt forced-trim tolerance band) reports `BookArtifact.cap_status.status = "over"` (`AAPL 22.1% — 0.1 pts over the 22% single-name cap`) while `VerdictArtifact` recommends `HOLD THROUGH` / `no forced trim · cap 22%` / `re-check 07 Jan`.
- D009: **Self-hosted typography & flat design contract:** Bundle Spectral, Archivo, and Azeret Mono `.woff2` assets locally under `apps/web/public/fonts/nightwire/` with zero runtime Google Fonts requests; preserve `0px` corner radii, flat hairlines, zero box-shadows/gradients, and `≤3px` blur-in filing motion disabled under `prefers-reduced-motion: reduce`.
- D010: **Separated addressing vs filtering:** `DeskRail` selection is strictly presentation-only display filtering; `@agent` mentions in `AskZone` populate `SubmissionRequest.addressed_principal_ids` independently of the active visual filter.
