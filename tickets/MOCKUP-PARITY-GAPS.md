# Night Wire Mockup vs. Built Application — Parity Gap Report

**Audited HEAD:** `215bd6a` · **Primary Session:** `Mockup & Design Parity Auditor` (`ed81714c-d859-4ae8-a7e0-b82ee00df49f`)
**Reference Sources (Read-Only):**
- `docs/provenance/frontend/mockups/night-wire.html`
- `docs/provenance/frontend/mockups/screenshots/night-wire-desktop.png`
- `docs/provenance/frontend/mockups/screenshots/night-wire-mobile.png`
- `docs/provenance/DESIGN.md`
- `docs/provenance/frontend/docs/{01-ui-spec.md,02-components.md,03-states-and-interactions.md,05-accessibility.md}`
- `docs/astra-review/02-room-ux.md`

**Built Surfaces Compared:**
- `apps/web/e2e/night-wire-baselines/{night-wire-1440x900-chromium.png,night-wire-390x844-chromium.png,manifest.json}`
- `apps/web/src/nightwire/*`, `apps/web/src/styles/*`, `apps/web/src/components/*`
- `apps/web/src/{App.tsx,TerminalQApp.tsx,main.tsx}`
- `crates/terminalq-api/src/server.rs`, `crates/terminalq-finance/src/fixtures/scenarios_matrix.json`, `crates/terminalq-store/src/startup.rs`

---

## Executive Verdict

The core **Night Wire aesthetic** is remarkably faithful: warm carbon (`#0E0C09`), amber masthead (`#E89842`), self-hosted Spectral/Archivo/Azeret Mono typography, `0px` radii, flat hairlines, zero shadows/gradients, 3-column `236px | minmax(0,1fr) | 290px` desktop grid, continuous amber dispatch rail, red `DISSENT` callout, green `FILE ↵` button, and full empty/error/scope-sheet states.

However, **four high-impact visual/UX divergences** immediately separate the live app from both the approved mockup and the multi-room product direction:

1. **Unbuilt / unmounted evolution:** The embedded `tq` bundle (`crates/terminalq-api/assets/web/`) is stale across 22 commits, **all multi-room/runtime components are unmounted**, and the **Privacy & Memory drawer toggle is hidden off-screen (`left: -9999px`)** with `privacyRoomId = null`.
2. **Broken `y = 0` masthead & `1440×900` fold density:** Server-injected `#terminalq-runtime-status` pushes the `100vh` shell down by ~28px, and extra lede framing sentences push `MARA`'s dispatch body and 2 of 3 `LEDGER` rows below the first viewport.
3. **Mobile `390×844` composer occlusion:** The sticky `.nightwire-ask-zone` consumes ~255px (~30% of viewport height) and covers `THE MOVE`, `WINDOW`, `DISSENT`, and citations on initial load.
4. **Blind regression suite:** `night-wire-parity.spec.ts` compares *self-captured* masked baselines (opaque `#120F0B` black rectangles over session/thread IDs) rather than mockup parity or unobstructed-fold rects.

---

## Surface-by-Surface Comparison Matrix

| Surface | Mockup / Spec | Built App (`HEAD 215bd6a`) | Gap Severity | Ticket |
| --- | --- | --- | --- | --- |
| **Multi-Room & Orchestration Shell** | `02-room-ux.md`: room rail, invites, handoffs, bot capabilities, tool receipts & approvals | Built as isolated components; **0 imports** from `main.tsx` / `App.tsx` / `TerminalQApp.tsx` | Critical | [TQ-107](TQ-107-multi-room-and-runtime-ui-unmounted.md) |
| **Privacy, Services & Deletions Drawer** | Discoverable UI control scoped to active room | `TOGGLE_HIDDEN_STYLE` at `left: -9999px` (keyboard-only) + `privacyRoomId = null` + absent from stale `app.js` | Critical | [TQ-108](TQ-108-privacy-drawer-hidden-offscreen-and-null-room.md), [TQ-103](TQ-103-stale-embedded-web-bundle-and-ci-gate.md) |
| **Top Chrome / Masthead Geometry** | Amber masthead flush at `y = 0`, 46px height, full-height 3-col grid | Raw `#terminalq-runtime-status` bar (`Mode: synthetic Status: ready`) sits above masthead, pushing `100vh` `.nightwire-app` down | High | [TQ-125](TQ-125-mockup-runtime-banner-mobile-askzone-fold-parity.md) |
| **Masthead Right & Wire Header IDs** | `SESS 04-C7A · opened 22:41 UTC` and `THREAD 04-C7A` visible; `ALL AGENTS` label | Baselines mask `.nightwire-session`, `.nightwire-thread-id`, `.nightwire-session-meta` as solid `#120F0B` rectangles; `FILTER · ALL AGENTS`; `opened 09:00 UTC` | High | [TQ-126](TQ-126-parity-spec-blind-spot-masked-self-baselines.md), [TQ-125](TQ-125-mockup-runtime-banner-mobile-askzone-fold-parity.md) |
| **Lede Card & First Dispatch (`1440×900`)** | Concise 3-line lede + `MARA` headline & 3 body lines visible above ask zone; `0.9s` wall time; `confidence high` | Extra framing sentences make lede ~8 lines; `MARA` clipped against `.nightwire-ask-zone` (0 body lines); `69.0s` (sum vs wall time); `High confidence` | High | [TQ-125](TQ-125-mockup-runtime-banner-mobile-askzone-fold-parity.md) |
| **Right Rail: Mandate, Book & Ledger (`1440×900`)** | Single-line `Balanced · 15% cap · 10Y · US+DM`; 3 ledger rows (`LOCAL` → `FINNHUB quotes` → `FINNHUB EPS differs $0.04`) + `SHOW FULL LEDGER` + disclaimer visible | Mandate status wraps `US+DM` to line 2; only 1 ledger row visible; `FINNHUB EPS differs $0.04` moved to 1st; disclaimer pushed below fold | High | [TQ-125](TQ-125-mockup-runtime-banner-mobile-askzone-fold-parity.md) |
| **Mobile `390×844` Ask Zone** | Full Lede (`STANCE`, `THE MOVE`, `WINDOW`, `DISSENT`, source chips) visible cleanly | Sticky `.nightwire-ask-zone` (~255px, ~30% of viewport) covers `THE MOVE`, `WINDOW`, `DISSENT`, and citations | High | [TQ-125](TQ-125-mockup-runtime-banner-mobile-askzone-fold-parity.md) |
| **Desk Rail Status Text** | Natural wrapping (`line-height: 1.35`); `over cap 7.1` | `white-space: nowrap; text-overflow: ellipsis;` truncates text; `over cap +7.1 pts` | Medium | [TQ-135](TQ-135-mockup-interactive-parity-mentions-rebrief-touch.md) |
| **Ask Zone `@mention` UX** | `02-room-ux.md`: autocomplete & live pre-send responder preview independent of filter | Plain `<input type="text">`; parses `@mentions` only on submit with zero live preview or autocomplete (`RoomComposer` unused) | Medium | [TQ-135](TQ-135-mockup-interactive-parity-mentions-rebrief-touch.md) |
| **Mandate Re-Brief Comparison** | `02-room-ux.md`: preserve original Brief and show structured diff of what changed | `BriefingHistoryBar` renders stacked prior-only snapshot above new lede; `LedeCard`'s built-in picker bypassed; `RebriefComparison` unused | Medium | [TQ-135](TQ-135-mockup-interactive-parity-mentions-rebrief-touch.md) |
| **Mobile Touch Targets** | Comfortable mobile tapping (`36–44px`) | `.nightwire-book-row-btn` `24px`, `.nightwire-ledger-toggle` `28px`, `.nightwire-field-select` `30px`, `.nightwire-src-chip` ~`24px` | Medium | [TQ-135](TQ-135-mockup-interactive-parity-mentions-rebrief-touch.md) |
| **Starter Chips & CSS Consolidation** | `02-room-ux.md`: editable starters in shared rooms; one design system | Immediate submit on click; 3 overlapping CSS systems (`styles/global.css` `.nw-*`, `styles/rooms.css`, `nightwire/*.css`) | Low | [TQ-135](TQ-135-mockup-interactive-parity-mentions-rebrief-touch.md) |
| **Intentional Improvements (Keep)** | Flat `DESIGN.md` rules, multi-chip inspect, recovery states | Solid flat amber dispatch rail (no gradient), multi-chip simultaneous expansion, full `states.tsx` recovery/scope-sheet matrix | Keep | — |

---

## Direct Code Adjustment Map (Quick Reference for Next Session)

- **`crates/terminalq-api/src/server.rs` (`web_index`, lines 533–544):** Hide visible `#terminalq-runtime-status` when `status == "ready"` (keep `data-mode`/`data-status` metadata or render visibly only for unconfigured/degraded states).
- **`apps/web/src/nightwire/layout.css` (`.nightwire-app`, `@media (max-width: 880px)` / `560px`):** Replace `height: 100vh` with `height: 100%` / `flex: 1 1 auto; min-height: 0;`; compact or unstick `.nightwire-ask-zone` on mobile (single-row scrollable starter chips, hide desktop keyboard hints, reduce padding); raise mobile touch targets to `>= 36–44px` inside coarse/mobile media query only.
- **`crates/terminalq-finance/src/fixtures/scenarios_matrix.json`:** Move verbose `horizon_framing`/`coverage_framing` sentences out of the lede body (or into mandate tooltip/detail), restore `LOCAL positions` → `FINNHUB quotes` → `FINNHUB EPS differs $0.04` ordering, and review `convened_ms` (`69000` sum vs parallel wall time).
- **`apps/web/src/nightwire/side-rail.css` (`.nightwire-mandate-status`, `.nightwire-ledger-row`):** Tighten vertical rhythm slightly so mandate status fits on 1 line and all 3 ledger rows + toggle fit at `1440×900`.
- **`apps/web/src/nightwire/desk-rail.css` (`.nightwire-agent-act-text`):** Allow natural wrapping rather than ellipsis clipping.
- **`apps/web/src/nightwire/AskZone.tsx` + `mentions.ts`:** Add live `@mention` autocomplete popover and resolved responder preview chips (plus optional Shift+Click / shared-room edit-before-send).
- **`apps/web/src/nightwire/BriefingHistoryBar.tsx` + `LedeCard.tsx`:** Replace stacked prior-snapshot card with a structured row-aligned `v(N-1) → vN` delta view for `STANCE`, `THE MOVE`, `WINDOW`, and mandate parameters.
- **`apps/web/src/App.tsx` + `TerminalQApp.tsx` + `NightWireWorkspace.tsx`:** Replace off-screen `TOGGLE_HIDDEN_STYLE` with a visible masthead/rail control, pass live `roomId`/`roomRevision`/`activeCitations` into `AppPrivacyController`, and wire `RoomsWorkspaceLayout`, `ToolReceiptCard`, `ToolApprovalCard`, `HandoffCard`, and `BotCapabilityBadge`.
- **`apps/web/e2e/night-wire-parity.spec.ts` + `night-wire-baselines/manifest.json`:** Add explicit unobstructed-fold assertions against `.nightwire-ask-zone.top`, verify `header.nightwire-masthead.top === 0`, verify all 3 ledger rows at `1440×900`, and keep unmasked review captures separate from masked diff artifacts.
