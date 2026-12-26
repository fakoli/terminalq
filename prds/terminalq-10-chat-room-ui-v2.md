# Project: TerminalQ Standalone — Night Wire v2 Chat-Room UI & Visual Parity Gate

**Depends on PRDs:** terminalq-08-spine-security-contracts, terminalq-09-runtime-live-wiring

## Summary

Implement the verified **Night Wire v2** chat-room design (`tickets/mockups/night-wire-v2.html` and `tickets/UI-DESIGN-SPEC.md`) inside `apps/web/src/`, rebuild the embedded static bundle (`crates/terminalq-api/assets/web/`), consolidate SSE transport, remove off-screen privacy controls, and replace masked self-baselines with unmasked fold-geometry and WCAG 2.2 AA Playwright tests. This PRD closes `TQ-103` (embedded bundle rebuild), `TQ-107`, `TQ-108`, `TQ-124`, `TQ-125`, `TQ-126`, `TQ-134`, and `TQ-135`.

## Problem Statement & Why Now

The frontend audit and mockup-parity comparison at commit `215bd6a` revealed four major UX gaps:

- All multi-room, runtime, tool receipt, handoff, and approval components exist built in isolation with zero imports from `main.tsx` (`TQ-107`), and the embedded `assets/web/` bundle is 22 commits stale (`TQ-103`).
- The Privacy, Memory & Services drawer button is hidden off-screen (`left: -9999px`) with `privacyRoomId = null` (`TQ-108`).
- Server-injected `#terminalq-runtime-status` shifts the `y = 0` masthead down ~28px, the mobile `390×844` sticky composer consumes ~255px (`30%`) covering the Brief, and desktop `1440×900` clips `MARA` and 2 of 3 `LEDGER` rows (`TQ-125`).
- `night-wire-parity.spec.ts` compares masked self-baselines instead of real fold geometry (`TQ-126`), `useRuntimeControls.ts` duplicates an unbounded SSE reconnect loop (`TQ-124`), `ToolReceiptCard` fabricates `(local)` from zero cost (`TQ-134`), and `AskZone` lacks live `@mention` autocomplete/preview and side-by-side mandate re-brief deltas (`TQ-135`).

Now that the interactive chat-room mockup (`tickets/mockups/night-wire-v2.html`) is verified with `0` `axe-core` violations and `/api/v1` contracts are aligned additively (`D-C1`–`D-C4`), implementation can proceed deterministically.

## Target Users & Journeys

- **Desktop Night Wire user (`1440×900`):** Sees the `#E89842` masthead flush at `y = 0` with visible `PRIVACY [N]`, channel header `#night-wire` with `PINNED` jump pill, chronological chat Turns 1–4 (`YOU @desk` + single-line collapsed `4 specialist replies + 1 handoff · VIEW THREAD ▸`, compact `ATLAS` Brief, `YOU @VIGIL`, `VIGIL` direct reply + approval card), single-line mandate summary, and all 3 `SOURCE LEDGER` rows + toggle + disclaimer above `900px`.
- **Multi-room collaborator:** Switches `DESK · 5` ↔ `ROOMS · 4`, creates personal/shared/temporary rooms, invites bots/peers with join-forward history gate, preserves unsent drafts per room, and views multi-human group chat with editable `EDIT ·` starter chips.
- **Privacy owner:** Clicks the visible masthead `PRIVACY [N]` button to manage room-scoped `SERVICES`, `MEMORY` (`"Remember this?"`, `CORRECT`, `EXCLUDE`, `FORGET`), `ROOM PRIVACY`, and `EXPORTS & PURGE` (7-surface status grid).
- **Mobile reader (`390×844` & `320×844`):** Reads the human `@desk` prompt, collapsed thread button, and complete `ATLAS` Brief (`STANCE`, `THE MOVE`, `WINDOW`, `DISSENT`, citation chips) above a compact `<= 108px` (`96px` target) sticky composer with `>= 36px` touch targets and `0px` horizontal overflow.

## Goals

- Mount the full multi-room, bot-capability, handoff, tool-receipt, approval, and room-scoped Privacy/Memory/Services UI inside the primary `apps/web/src/` entrypoint.
- Render the center pane as a chronological chat room with Slack-style collapsed specialist threads, inline compact Brief cards, live `REPLY` quoting, `@mention` autocomplete/preview (`unknown_mentions`), and row-aligned `v(N-1) → vN` re-brief delta tables.
- Preserve `docs/provenance/DESIGN.md` tokens, `0px` radii, flat hairlines, embedded `Spectral`/`Archivo`/`Azeret Mono` fonts, `>= 11px` type floor, and exact desktop/mobile fold budgets.
- Consolidate SSE transport into one bounded client, eliminate `(local)` cost inference and unmapped `401`/`403` hooks, rebuild embedded `assets/web/`, and verify unmasked fold geometry and WCAG 2.2 AA in Playwright.

## Non-Goals

- Changing `docs/provenance/` or modifying `contracts/v1-baseline.json`.
- Implementing rounded SaaS chat bubbles, drop shadows, glassmorphism, or decorative gradients.
- Performing client-side financial arithmetic or fabricating missing provenance metadata.

## Success Metrics & KPIs

- `0` unmounted core room/runtime/privacy components referenced in `tickets/TQ-107` and `TQ-108`.
- `0px` masthead vertical offset (`y === 0`, `h === 46px`) when `startup_stage === "ready"`.
- Mobile `390×844` sticky composer `<= 108px` (`<= 13%` height) with `chipsBottom <= askTop`, `>= 36px` touch targets, and `0px` overflow at `1440`, `1120`, `390`, and `320`.
- `0` `axe-core` WCAG 2.2 AA violations across default, expanded-thread, shared-room/rebrief, privacy-drawer, and mobile states.
- `100%` byte-fresh parity between `apps/web/dist/` and `crates/terminalq-api/assets/web/`.

## Requirements

- R001: Hide visible `#terminalq-runtime-status` when `startup_stage === "ready"` (keeping `data-mode`/`data-status`), use flex-safe shell heights, and mount the visible masthead `PRIVACY [N]` control bound to live `roomId`/`roomRevision` (`TQ-108`, `TQ-125`).
- R002: Mount `RoomsWorkspaceLayout`, dual-mode left rail (`DESK · 5` / `ROOMS · 4` + `+ NEW`, split `SPEC` trigger from chat filtering, natural wrapping `.agent-act`), room-scoped 4-tab Privacy Drawer (`SERVICES`, `MEMORY`, `ROOM PRIVACY`, `EXPORTS & PURGE`), `BOT SPEC` right inspector with non-clipping capability rows, and consolidate `apps/web/src/styles/rooms.css` into `apps/web/src/nightwire/*.css` anchored on `nightwire/tokens.css` (`TQ-107`, `TQ-108`, `TQ-135`, `D002`).
- R003: Implement the chronological chat-room main pane (`MessageThreadList.tsx`) with Slack-style collapsed `CollapsedThreadSummary` bars that stay collapsed by default during and after `@desk` runs while updating live per-bot progress inline and preserving manual expand toggles (`D001`), indented amber-rail expanded specialist threads (`HANDOFF · DEPTH 1/1` + receipts), inline compact `ATLAS` Brief cards + `PINNED` header jump pill, live `REPLY` context, and auto-resumed `APPROVE ONCE` follow-ups that auto-scroll only within `<= 120px` of the bottom (otherwise showing a `"↓ New reply"` jump pill) (`TQ-107`, `TQ-125`, `D004`).
- R004: Implement `@mention` keyboard-navigable autocomplete, pre-send `RESPONDERS:` preview (`unknown_mentions` amber warning, `FILTER UNCHANGED`), editable-first shared-room starters (`action_mode: "populate_draft"`), and row-aligned `RebriefComparisonSummary` `v(N-1) → vN` delta tables (`TQ-135`).
- R005: Tighten desktop `1440×900` Mandate/Book/Ledger spacing (1-line mandate, 3 ledger rows + toggle + disclaimer `<= 900px`) and compact mobile `<= 880px` sticky composer (`<= 108px`, single-row chips, hidden keyboard hints, `>= 36px` touch targets, `overflow-wrap: anywhere` on long tool action IDs) (`TQ-125`, `TQ-135`).
- R006: Replace duplicated unbounded SSE logic in `useRuntimeControls.ts` with the canonical bounded SSE client, clear hook state cleanly on `401`/`403`, fix `useLastRoom` error phrasing, and remove `(local)` inference from `ToolReceiptCard.tsx` (`TQ-124`, `TQ-134`).
- R007: Replace masked self-baselines in `night-wire-parity.spec.ts` with unmasked fold-geometry, collapsed-thread, live-send, touch-target, `320px` reflow, and `axe-core` WCAG 2.2 AA assertions plus committed fresh unmasked 5-state PNG baselines under `apps/web/e2e/night-wire-baselines/`, and rebuild `crates/terminalq-api/assets/web/` (`TQ-103`, `TQ-126`, `D003`).

## Architecture & Technical Constraints

- Follow `docs/provenance/DESIGN.md` verbatim: `#0E0C09` carbon, `#E89842` masthead, `0px` radii, flat hairlines, square avatar sigils, embedded `Spectral`/`Archivo`/`Azeret Mono` woff2 fonts, `>= 11px` type floor, `opacity: 1` on action buttons (`REPLY`) for `>= 4.5:1` contrast.
- All frontend API contracts consume generated types from `apps/web/src/api/schema.d.ts` only — zero hand-rolled duplicate response types or client-side financial math.
- Keep components presentational; hooks own all REST and bounded SSE transport.
- Use `role="tablist"` strictly around `role="tab"` elements (keeping `+ NEW` outside `tablist`) and `role="listitem"` inside `role="list"`.

## Edge Cases & Failure Modes

- Long unbroken tool IDs (e.g., `connector.brokerage_lots.read_tax_basis`) must wrap cleanly via `overflow-wrap: anywhere` inside `320px` viewports and stacked `BOT SPEC` capability rows.
- Switching rooms must preserve unsent composer drafts and clear active `replyTarget` without losing scroll position.
- Auth loss (`401`/`403`) on memory, privacy, or SSE requests must clear cached room/privacy state immediately without retrying.
- Degraded runtime banner (`hidden` when ready) must push flex height down cleanly when visible without clipping bottom controls.
- Toast notifications anchor at `top: 56px; right: 18px` so they never overlap the `SEND ↵` submit button.

## Acceptance Criteria

- When the app opens at `1440×900` in synthetic ready state, then `masthead.y === 0`, `PRIVACY [N]` is visible, Turns 1–4 (collapsed thread bar + Brief + follow-up + `VIGIL` reply) sit above `askTop`, mandate status renders on 1 line, and all 3 Ledger rows + toggle + disclaimer fit within `900px` (`TQ-125`).
- When a user clicks `VIEW THREAD ▸`, then the indented amber-rail specialist thread expands inline displaying dispatches, `HANDOFF · DEPTH 1/1`, and expandable tool receipts without `(local)` cost inference (`TQ-107`, `TQ-134`).
- When the app opens at `390×844` or resizes to `320×844`, then `.ask-zone` height is `<= 108px`, Brief citation chips end above `askTop`, tap targets are `>= 36px`, and `scrollWidth <= viewport` with `0` `axe-core` WCAG 2.2 AA violations (`TQ-125`, `TQ-126`, `TQ-135`).
- When `apps/web` builds, then `crates/terminalq-api/assets/web/` matches `apps/web/dist/` byte for byte (`TQ-103`).

## Risks

- Migrating from `NightWireWorkspace.tsx` to the unified chat-room `RoomsWorkspaceLayout.tsx` touches existing E2E selectors; update tests in the same wave to prevent broken baselines.
- Rebuilding `crates/terminalq-api/assets/web/` produces large minified diffs; keep bundle rebuild in its own isolated final task.
- Overlapping CSS rules across `styles/global.css`, `styles/rooms.css`, and `nightwire/*.css` risk specificity clashes; consolidating `styles/rooms.css` into `nightwire/*.css` anchored on `nightwire/tokens.css` (`D002`) removes competing tokens before parity capture.

## Rollout, Observability & Rollback

- Verify all 5 Playwright states + `axe-core` WCAG 2.2 AA against the live synthetic Rust binary before updating `crates/terminalq-api/assets/web/`.
- Track SSE reconnect/backoff counts and `401`/`403` clear events via non-sensitive console/debug hooks in tests.
- Roll back UI bundle cleanly by reverting the isolated `assets/web/` rebuild commit and corresponding frontend commit.

## Decisions

- D001: **Collapsed-by-default live thread progress:** Keep `@desk` specialist threads collapsed by default during and after execution, updating live per-bot progress inline in the thread bar (e.g., `"2/5 filed · VIGIL awaiting approval"`) while preserving any manual expand toggle.
- D002: **Consolidate `styles/rooms.css` into `nightwire/*.css`:** Consolidate `apps/web/src/styles/rooms.css` into the canonical `apps/web/src/nightwire/*.css` stylesheet architecture anchored on `nightwire/tokens.css` during this PRD so zero competing tokens or specificity clashes remain.
- D003: **Dual parity gate with unmasked PNG baselines:** Enforce unmasked fold-geometry, computed-style, reflow, and `axe-core` WCAG 2.2 AA assertions AND commit fresh unmasked 5-state PNG baselines under `apps/web/e2e/night-wire-baselines/`.
- D004: **Near-bottom conditional auto-scroll:** Auto-scroll on `APPROVE ONCE` follow-up replies only when the user is near the bottom of the chat stream (`<= 120px` threshold); otherwise preserve scroll position and surface a `"↓ New reply"` jump pill.

## Features

### F001: Mounted multi-room shell, visible room-scoped Privacy Drawer & CSS fold fixes

Expose the masthead `PRIVACY [N]` control, hide ready-state runtime banners, mount `RoomsWorkspaceLayout`, and hit exact desktop/mobile fold budgets.

**Requirements:** R001, R002, R005

### F002: Chat-room main pane, collapsed specialist threads, `@mention` composer & re-brief deltas

Implement Slack-style collapsed `@desk` threads, inline Brief cards, `REPLY` quoting, live `@mention` preview, editable shared starters, and `v(N-1) → vN` delta tables.

**Requirements:** R003, R004

### F003: Single bounded SSE client, auth-loss hygiene & honest tool receipts

Consolidate SSE transport, handle `401`/`403` clearing cleanly, and remove `(local)` cost inference from tool receipts.

**Requirements:** R006

### F004: Unmasked Playwright/axe parity suite & embedded `assets/web/` rebuild

Verify all 5 chat-room states visually and geometrically against the live synthetic server and sync `crates/terminalq-api/assets/web/`.

**Requirements:** R007

## Tasks

### T1008: Hide `#terminalq-runtime-status` banner in HTML shell when `startup_stage == "ready"`

**Feature:** F001
**Priority:** critical
**Type:** bugfix
**Likely files:** crates/terminalq-api/src/server.rs, crates/terminalq-api/tests/shell_ready_banner_tdd.rs

Omit visible `#terminalq-runtime-status` output in the served HTML shell when `startup_stage == "ready"` while preserving `data-mode` and `data-status` attributes so the masthead stays flush at `y = 0` (`TQ-125`).

**Acceptance criteria:**

- When `startup_stage == "ready"`, then `#terminalq-runtime-status` renders with `hidden` while preserving `data-mode` and `data-status` so `masthead.y === 0`.
- When the server is degraded or unconfigured, then `#terminalq-runtime-status` remains visible with accessible status text.

**Verification:**

- `cargo test --locked -p terminalq-api --test shell_ready_banner_tdd` (covers 1, 2)

### T1001: Wire visible masthead Privacy control and mount Rooms shell

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** apps/web/src/App.tsx, apps/web/src/TerminalQApp.tsx, apps/web/src/AppPrivacyController.tsx, apps/web/tests/privacy_mount.test.tsx
**Dependencies:** T1008

Remove `TOGGLE_HIDDEN_STYLE`, bind real `roomId`/`roomRevision` into `AppPrivacyController`, and mount `RoomsWorkspaceLayout` from the main entrypoint (`TQ-107`, `TQ-108`, `TQ-125`).

**Acceptance criteria:**

- When the app renders in `ready` mode, then the amber masthead sits at `y = 0` (`46px`) with a visible `PRIVACY [N]` button scoped to the active room.
- When `PRIVACY` opens and closes with `Escape`, then focus returns to the masthead trigger and all 4 tabs (`SERVICES`, `MEMORY`, `ROOM PRIVACY`, `EXPORTS & PURGE`) render cleanly.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T1002: Consolidate `rooms.css` and apply Night Wire v2 fold, mobile 96px composer and ARIA polish

**Feature:** F001
**Priority:** high
**Type:** bugfix
**Likely files:** apps/web/src/nightwire/layout.css, apps/web/src/nightwire/desk-rail.css, apps/web/src/nightwire/side-rail.css, apps/web/src/styles/rooms.css, apps/web/tests/layout_aria.test.tsx

Consolidate `apps/web/src/styles/rooms.css` into `apps/web/src/nightwire/*.css` anchored on `nightwire/tokens.css` (`D002`), wrap `.agent-act` naturally, fit single-line mandate + 3 ledger rows within `1440×900`, compact mobile `<= 880px` sticky composer (`<= 108px`), ensure `>= 36px` touch targets, apply `overflow-wrap: anywhere` on long tool IDs, fix `tablist`/`list` ARIA nesting, and anchor toasts at `top: 56px` (`TQ-125`, `TQ-135`).

**Acceptance criteria:**

- When rendered at `390×844` and `320×844`, then `scrollWidth <= viewport`, touch targets are `>= 36px`, sticky composer height is `<= 108px`, and zero competing token definitions remain in `rooms.css`.
- When audited with `axe-core` WCAG 2.2 AA, then `aria-required-children` and `color-contrast` violations are zero across desktop and mobile.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T1003: Build chronological chat stream with Slack-style collapsed specialist threads

**Feature:** F002
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/components/MessageThreadList.tsx, apps/web/src/components/TurnActivityBar.tsx, apps/web/src/components/RoomsWorkspaceLayout.tsx, apps/web/src/components/HandoffCard.tsx, apps/web/tests/chat_threads.test.tsx

Render human messages, direct `@bot` replies, inline `ATLAS` Brief cards (with channel-header `PINNED` jump pill), and Slack-style collapsed `CollapsedThreadSummary` bars that stay collapsed during and after `@desk` runs with live inline per-bot progress while preserving manual expand toggles (`D001`), plus near-bottom (`<= 120px`) conditional auto-scroll with a `"↓ New reply"` jump pill on `APPROVE ONCE` follow-ups (`D004`, `TQ-107`, `TQ-125`).

**Acceptance criteria:**

- When a `@desk` turn runs or completes, then its specialist dispatches stay collapsed behind a single-line summary bar (`aria-expanded="false"`) showing live progress or final counts while preserving any manual expand toggle.
- When an `APPROVE ONCE` follow-up lands while scrolled above the `120px` bottom threshold, then scroll position is preserved and a `"↓ New reply"` jump pill appears; clicking `PINNED` or `VIEW THREAD ▸` navigates or expands cleanly.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T1004: Add Reply banner, `@mention` preview, editable starters and re-brief delta table

**Feature:** F002
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/nightwire/AskZone.tsx, apps/web/src/nightwire/mentions.ts, apps/web/src/nightwire/BriefingHistoryBar.tsx, apps/web/src/components/RebriefComparison.tsx, apps/web/tests/composer_rebrief.test.tsx

Wire `↳ Replying to` preview, keyboard-navigable `@mention` popover, live `RESPONDERS:` preview (`unknown_mentions` amber warning, `FILTER UNCHANGED`), editable-first shared-room starters (`action_mode: "populate_draft"`), and row-aligned `RebriefComparisonSummary` delta tables (`TQ-135`).

**Acceptance criteria:**

- When a user types `@VIGIL @macro_typo`, then the preview displays `@VIGIL` as a responder and `@macro_typo` as ignored without changing display filtering.
- When a mandate updates from `v1` to `v2`, then the inline Brief renders the preserved `v1`, new `v2`, and row-aligned `Δ` table without stacking raw old prose.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T1005: Consolidate bounded SSE transport, auth-loss clearing and honest ToolReceiptCard

**Feature:** F003
**Priority:** high
**Type:** bugfix
**Likely files:** apps/web/src/hooks/useRuntimeControls.ts, apps/web/src/hooks/useLastRoom.ts, apps/web/src/components/ToolReceiptCard.tsx, apps/web/src/hooks/useMemory.ts, apps/web/tests/runtime_transport.test.tsx

Route runtime controls through the single bounded SSE client, clear hook state cleanly on `401`/`403`, fix misleading `"unavailable"` copy in `useLastRoom`, and remove `(local)` cost inference from `ToolReceiptCard` (`TQ-124`, `TQ-134`).

**Acceptance criteria:**

- When SSE reconnects fail repeatedly, then backoff is bounded with zero infinite `50ms`/`250ms` loops and `401`/`403` clears local memory/privacy state immediately.
- When a `ToolCallReceipt` reports `0.00 USD`, then the card displays `0.00 USD` and separate `Isolation` metadata without inferring `(local)`.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T1006: Replace masked self-baselines with unmasked fold, thread, PNG and axe E2E checks

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** apps/web/e2e/night-wire-parity.spec.ts, apps/web/e2e/night-wire-interactions.spec.ts, apps/web/e2e/night-wire-baselines/manifest.json, scripts/test-e2e

Add unmasked Playwright assertions for `masthead.y === 0`, default collapsed threads, Turn 1–4 visibility above `askTop`, 1-line mandate, 3 ledger rows `<= 900px`, live send, `APPROVE ONCE` follow-up, mobile `<= 108px` composer, `320px` reflow, and `0` `axe-core` WCAG 2.2 AA violations, and commit fresh unmasked 5-state PNG baselines under `apps/web/e2e/night-wire-baselines/` (`TQ-126`, `D003`).

**Acceptance criteria:**

- When the Playwright parity suite runs against the real authenticated synthetic backend, then every fold-geometry, interaction, touch-target, reflow, unmasked 5-state PNG baseline, and WCAG 2.2 AA assertion passes with zero masked IDs.
- When a runtime banner or oversized composer regresses first paint, then the E2E suite fails loudly with exact pixel coordinates and visual-diff mismatch diagnostics.

**Verification:**

- `./scripts/test-e2e` (covers 1, 2)

### T1007: Rebuild embedded `crates/terminalq-api/assets/web/` bundle

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-api/assets/web/index.html, crates/terminalq-api/assets/web/assets/app.js, crates/terminalq-api/assets/web/assets/index.css, crates/terminalq-api/tests/auth_bootstrap_tdd.rs
**Dependencies:** T1001, T1002, T1003, T1004, T1005, T1006, T1008

Rebuild `apps/web/dist/` and sync the embedded web assets served by the `tq` binary (`TQ-103`).

**Acceptance criteria:**

- When `tq start --mode synthetic` serves `/`, `/assets/app.js`, and `/assets/index.css`, then the embedded bundle matches `apps/web/dist/` byte for byte.
- When `auth_bootstrap_tdd` serves the rebuilt bundle, then zero stale asset errors occur and `/`, `/assets/app.js`, and `/assets/index.css` return HTTP `200`.

**Verification:**

- `cargo test --locked -p terminalq-api --test auth_bootstrap_tdd` (covers 1, 2)
