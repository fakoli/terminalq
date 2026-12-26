# TerminalQ — Night Wire v2 UI Design & Implementation Spec

**Status:** Chat-Room + Slack-Style Collapsed Thread Prototype Verified (`0` console errors, `0` WCAG 2.2 AA `axe-core` violations across 5 states)
**Interactive Mockup:** [`mockups/night-wire-v2.html`](mockups/night-wire-v2.html) (self-contained, offline woff2 fonts, live message posting)
**Verified Captures:** `mockups/screenshots/` (`desktop-1440x900`, `thread-expanded-1440x900`, `rooms-rebrief-1440x900`, `privacy-mentions-1440x900`, `mobile-390x844`)
**Companion Backlog:** [`MOCKUP-PARITY-GAPS.md`](MOCKUP-PARITY-GAPS.md) · [`README.md`](README.md)
**Governing Briefs (Read-Only):** `docs/provenance/DESIGN.md` · `docs/astra-review/02-room-ux.md`

---

## 1. Main-Pane Architecture: Chronological Chat Room + Slack-Style Collapsed Threads

The center pane (`.wire`) uses a **chronological chat-room stream** rather than a static single-question report:

- **Main stream shows:** Human messages (`YOU`, `MAYA CHEN`, `ALEX RIVERA`), direct 1-on-1 `@bot` replies (`↳ replying to …`), inline exact-action Approval Cards (`APPROVE ONCE` / `DENY`), and compact `ATLAS` **Brief Artifact Cards**.
- **Specialist fan-outs tuck into Slack-style collapsed threads:** Multi-agent `@desk` runs (`MARA`, `VIGIL`, `QUILL`, `LEDGER`, plus `QUILL → VIGIL` `HANDOFF · DEPTH 1/1` cards and expandable `TOOL RECEIPT` strips) collapse behind a single horizontal summary bar (`[M][V][Q][L] 4 specialist replies + 1 handoff · Convened in 0.9s · 1 DISSENT · VIEW THREAD ▸`). Expanding reveals the indented solid `1px var(--amber-rule)` specialist dispatch rail.
- **Channel Header (`.wire-head`):** Shows active room channel (`#night-wire`, `#nvda-print-war-room`, `#macro-scratchpad`, `#q3-rebalance-postmortem`), member/policy metadata (`1 human · 5 bots · @desk or @mention`), a 1-line `PINNED · Trim 40 AAPL (v1)` jump pill that scrolls to and highlights the Brief card, active filter chip (`ALL MESSAGES`), and `COMPARE v1 → v2` button.
- **Live Chat Composer (`.ask-zone`):** Supports `↳ Replying to <Author> [×]`, keyboard-navigable `@mention` popover, live `RESPONDERS:` preview (with unknown `@handle` warning chips and `FILTER UNCHANGED`), single-row quick chips (editable-first `EDIT ·` starters in shared rooms), and real live message appending (`SEND ↵` posts human messages + simulated `@bot` replies or collapsed `@desk` threads; clicking `APPROVE ONCE` logs the receipt, decrements masthead `PRIVACY [0]`, and posts `VIGIL`'s tax-lot follow-up directly into the chat stream).

---

## 2. Gap-to-Design Resolution Matrix

| Gap / Ticket | Current Defect (`HEAD 215bd6a`) | Night Wire v2 Design Resolution | Primary Code Targets |
| --- | --- | --- | --- |
| **[TQ-107](TQ-107-multi-room-and-runtime-ui-unmounted.md)** | Multi-room shell, handoffs, bot specs, tool receipts & approvals exist unmounted | Dual-mode left rail (`DESK · 5` / `ROOMS · 4` + `+ NEW`), collapsed specialist threads with inline `HANDOFF · DEPTH 1/1`, expandable `TOOL RECEIPT`, owner-only `APPROVE ONCE` / `DENY` card, `BOT SPEC` tab | `apps/web/src/App.tsx`, `TerminalQApp.tsx`, `RoomsWorkspaceLayout.tsx`, `MessageThreadList.tsx`, `TurnActivityBar.tsx` |
| **[TQ-108](TQ-108-privacy-drawer-hidden-offscreen-and-null-room.md)** | Privacy drawer button hidden at `left: -9999px` with `privacyRoomId = null` | Visible masthead `PRIVACY [N]` control with live approval badge, opening room-scoped 4-tab drawer (`SCOPED TO: <Room> (ROOM <id> · REV <n>)`) | `apps/web/src/App.tsx`, `AppPrivacyController.tsx`, `Masthead.tsx` |
| **[TQ-125](TQ-125-mockup-runtime-banner-mobile-askzone-fold-parity.md)** | `#terminalq-runtime-status` shifts masthead off `y = 0`; mobile ask zone `~255px` (`30%`); ledger rows pushed below fold | Degraded-only runtime banner (`hidden` when `ready`), concise Brief card, single-line mandate status, 3 ledger rows + toggle + disclaimer above `900px`, mobile composer `96px` (`11.4%`) | `crates/terminalq-api/src/server.rs`, `apps/web/src/nightwire/layout.css`, `side-rail.css`, `scenarios_matrix.json` |
| **[TQ-126](TQ-126-parity-spec-blind-spot-masked-self-baselines.md)** | Parity spec compares masked self-baselines; misses fold-rect assertions | Unmasked geometric checks (`masthead.y === 0`, collapsed thread + Brief + follow-up visible above `askTop`, `ledgerBottom <= 900`, `chipsBottom <= askTop`, `mandateLines === 1`, `axe-core` WCAG 2.2 AA) | `apps/web/e2e/night-wire-parity.spec.ts`, `night-wire-baselines/manifest.json` |
| **[TQ-134](TQ-134-frontend-auth-loss-error-mapping-and-derived-truth.md)** | `ToolReceiptCard` infers `(local)` from `cost_usd == 0`; auth-loss errors unmapped | Receipts display exact reported cost (`0.00 USD`) and separate `Isolation` metadata (`worker-sbx-04 · read-only`); zero `(local)` inference | `apps/web/src/components/ToolReceiptCard.tsx`, memory/privacy hooks |
| **[TQ-135](TQ-135-mockup-interactive-parity-mentions-rebrief-touch.md)** | Ellipsis-truncated desk status; no `@mention` preview; stacked re-brief; small mobile targets | Natural wrapping `.agent-act`, `@` popover + live responder preview + unknown handle warning, row-aligned `v1 → v2` delta table inside Brief, shared-room editable starters, `>= 36px` mobile tap targets | `apps/web/src/nightwire/desk-rail.css`, `AskZone.tsx`, `mentions.ts`, `BriefingHistoryBar.tsx` |
| **[TQ-103](TQ-103-stale-embedded-web-bundle-and-ci-gate.md)** | Embedded `crates/terminalq-api/assets/web/` lags behind `apps/web/src/` | Rebuild embedded bundle and add CI freshness assertion once `apps/web` changes land | `crates/terminalq-api/assets/web/`, `.github/workflows/ci.yml` |

---

## 3. Frozen Visual Tokens & Craft Invariants (`docs/provenance/DESIGN.md`)

- **Ground & Surface Hierarchy:** `--carbon: #0E0C09`, `--rail-bg: #120F0B`, `--panel-bg: #161208`, `--card-bg: #19140C`, `--selected-bg: #221B11`.
- **Masthead & Accents:** `--band: #E89842` (`#18110A` ink, `#2E1D0C` secondary, `#4F3313` rule), `--amber: #F0A44C`, `--amber-dim: #B98647`, `--blue: #8FB2D6` (mentions/handoffs/provenance), `--green: #59C07F` / `#0C1F14` ink (commit actions), `--red: #F07A64` / `#E8C9BF` ink (ALWAYS paired with `DISSENT`).
- **Bone Text & Muted Floors:** `--bone: #E9DECB`, `--bone-2: #D2C6B2`, `--dim: #B6A790`, `--micro: #B3A288`, `--muted: #9E8F78`. All action buttons (including `REPLY`) render at `opacity: 1` with `color: var(--dim)` so contrast stays well above `4.5:1`.
- **Flat Geometry Rules:** `border-radius: 0` across all avatars, controls, badges, thread bars, Brief cards, and drawers (zero rounded chat bubbles, zero `box-shadow`, zero `backdrop-filter`, zero decorative gradients). Square `28×28` / `20×20` participant sigils (`[Y]`, `[A]`, `[M]`, `[V]`, `[Q]`, `[L]`, `[MC]`, `[AR]`).
- **Typography Ramp:** Self-hosted `Spectral` (Brief artifacts, italic roles, dissent), `Archivo` (`14px` conversational chat prose), and `Azeret Mono` (handles, timestamps, thread counters, receipts, tabular numerals). Fixed steps `21 / 19.5 / 14 / 13.5 / 13 / 12.5 / 12 / 11.5 / 11px` — **zero text below `11px`**.

---

## 4. Verified Viewport & First-Fold Geometry

All checks passed via headless Chromium + `@axe-core/playwright` (`wcag2a`, `wcag2aa`, `wcag21aa`, `wcag22aa`) against `tickets/mockups/night-wire-v2.html`:

| Viewport / Check | Verified Measurement | Contract Budget | Status |
| --- | --- | --- | --- |
| Desktop `1440×900` masthead | `y = 0`, `h = 46px` | `y === 0`, `h === 46px` | Pass |
| Desktop `1440×900` `PRIVACY` button | `x = 1024px`, `w = 101px`, `h = 30px` | Visible in masthead | Pass |
| Desktop `1440×900` default chat turns | Turns 1–4 (`YOU @desk` + collapsed bar, `ATLAS` Brief, `YOU @VIGIL`, `VIGIL` reply `700.8px`) above `askTop = 794.5px` | ≥ 3 turns + `VIGIL` reply text visible | Pass (`+93.7px` spare) |
| Desktop `1440×900` thread bar | Single-line `VIEW THREAD ▸` (`aria-expanded="false"` default) | Collapsed by default; 5 items when expanded | Pass |
| Desktop `1440×900` Mandate status | `1 line`, `h = 22.3px` | Single line (`1` rect) | Pass |
| Desktop `1440×900` Source Ledger (3 rows) | Row 3 ends `675px`; toggle `712px`; disclaimer `764.5px` | All `<= 900px` | Pass (`+135.5px` spare) |
| Live send & `APPROVE ONCE` | `SEND ↵` with `@VIGIL`: `4 → 6` messages; `APPROVE ONCE`: `4 → 5` messages, badge `1 → 0` | Live append + badge decrement | Pass |
| Mobile `390×844` AskZone height | `96px` (`11.4%` of `844px`, down from `~255px`) | `<= 108px` (`<= 13%`) | Pass |
| Mobile `390×844` visible first fold | Human `@desk` + collapsed thread pill + `ATLAS` Brief chips (`726.2px`) above `askTop = 748px` | `chipsBottom <= askTop` | Pass (`+21.8px` spare) |
| Mobile `390×844` touch targets | Chips `36px`, Privacy `36px`, Nav `36px`, Input `40px`, Submit `40px`, Thread bar `97.5px` | `>= 36px` | Pass |
| Reflow & Overflow | `1440`, `1120`, `390`, `320` all `scrollWidth === viewport` (`overflow-wrap: anywhere` on `.rc-scope dd`) | `0px` horizontal overflow | Pass |
| Accessibility (`axe-core` WCAG 2.2 AA) | `0` violations across all 5 states; min font `>= 11px` | `0` violations | Pass |

---

## 5. File-by-File Engineering Wiring Checklist

1. **`crates/terminalq-api/src/server.rs`** — Omit visible `#terminalq-runtime-status` when `status == "ready"`; keep `data-mode`/`data-status` metadata.
2. **`crates/terminalq-finance/src/fixtures/scenarios_matrix.json`** — Trim verbose framing sentences; restore Ledger order (`LOCAL`, `FINNHUB quotes`, `FINNHUB EPS diff` 3rd); expose parallel wall-clock `convened_ms`.
3. **`apps/web/src/nightwire/layout.css`, `desk-rail.css`, `side-rail.css`** — Flex-safe shell height; natural wrapping `.agent-act`; tightened Mandate/Book/Ledger spacing; `<= 880px` single-row chips + `96px` composer + `>= 36px` tap targets + `overflow-wrap: anywhere` on long tool action strings.
4. **`apps/web/src/components/MessageThreadList.tsx`, `TurnActivityBar.tsx`, `RoomsWorkspaceLayout.tsx`** — Default `@desk` specialist fan-outs collapsed behind the Slack-style thread summary bar; render `ATLAS` Brief artifacts inline in the stream with a 1-line `PINNED` channel-header jump pill.
5. **`apps/web/src/nightwire/AskZone.tsx`, `mentions.ts`, `BriefingHistoryBar.tsx`** — Wire `↳ Replying to` preview, `@mention` listbox + live responder preview + shared-room editable starters, and row-aligned `v(N-1) → vN` delta table inside the Brief card.
6. **`apps/web/src/App.tsx`, `TerminalQApp.tsx`, `ToolReceiptCard.tsx`** — Remove `TOGGLE_HIDDEN_STYLE`, bind real `roomId`/`roomRevision` into `AppPrivacyController`, mount `RoomsWorkspaceLayout` + `HandoffCard` + `ToolApprovalCard` + `BotCapabilityBadge`, and remove `(local)` cost inference.
7. **`apps/web/e2e/night-wire-parity.spec.ts`** — Add unmasked fold-geometry, collapsed-thread, live-send, touch-target, `320px` reflow, and `axe-core` WCAG 2.2 AA assertions matching Section 4.
8. **`crates/terminalq-api/assets/web/`** — Rebuild embedded static bundle (`TQ-103`) before releasing.

---

## 6. Aligned Contracts, Draft PRDs & Open PRD Decisions (Queued for Interactive Q&A)

### Resolved Contract Decisions (`D-C1`–`D-C4`)

- **`D-C1` (Additive `/api/v1`):** Preserved `contracts/v1-baseline.json` (`breaking_count: 0`, `compatible-additive`); added `CollapsedThreadSummary`, `ThreadParticipantMark`, `RebriefDeltaRow`, `RebriefComparisonSummary`, `ModeStatus`, optional `X-Content-Type-Options: nosniff`, authenticated `diagnosticsGet`/`modeGet`, and optional chat/thread/approval fields across `Contribution`, `RoomTurn`, `RoomSnapshot`, `BriefingArtifact`, `StarterPrompt`, `RoomPin`, `MandateUpdateResult`, `RoomRebriefResult`, `ApprovalRequestSummary`, `ApprovalDecisionResult`, `DisclosureProposal`, and `Health` (plus `contracts/events.yaml`). Regenerated `apps/web/src/api/schema.d.ts`.
- **`D-C2` (Unified `@mention` + `@desk`):** `@BOT` routes 1-on-1 in main chat; `@desk` convenes a collapsed `RoomTurn` specialist thread + inline Brief; plain messages stay human-only unless `reply_policy.mode == "coordinator_opt_in"`.
- **`D-C3` (`APPROVE ONCE` Auto-Resume):** Atomically consumes the one-time grant, resumes blocked `BotRun`/disclosure execution, and publishes the follow-up `Contribution` to main chat (`published_contribution_id`).
- **`D-C4` (PRDs Aligned & Approved):** Authored, resolved (`12/12` decisions via `ask_question`), approved, and wave-planned `prds/terminalq-08-spine-security-contracts.md` (`T801`–`T809`), `prds/terminalq-09-runtime-live-wiring.md` (`T901`–`T909`), and `prds/terminalq-10-chat-room-ui-v2.md` (`T1001`–`T1008`) in `anvil-rs`.

### Resolved PRD Decisions (`12/12` complete)

- **`PRD-08` (`D001`–`D004`):** Dedicated MSRV `1.85` `cargo check` CI job alongside stable Rust test/clippy/fmt; `Health.status` strictly `ok | degraded | unconfigured` with `tq diagnose` verifying `status == "ok"` + `mode` + `instance_id` + local disk; `/api/v1/diagnostics` & `/api/v1/mode` strictly cookie-authenticated (`401` unauthenticated); CI runs `npm --prefix apps/web run build` + `git diff --exit-code crates/terminalq-api/assets/web/`.
- **`PRD-09` (`D001`–`D004`):** Bounded `1500ms` wait on `APPROVE ONCE` (inline `published_contribution_id` or `null` + SSE); conservative `EventDispatcher` backoff (`250ms` → `15s` ceiling, degraded + dead-letter after `10` failures); `coordinator_opt_in` default for new `Personal Desk` (`night_wire`) rooms and `explicit_only` for new `Shared` / `General` rooms; mixed-currency ISO 4217 FX normalization in this wave with additive optional `source_currency`, `source_market_value`, `fx_rate_applied`, and `fx_as_of` on `PortfolioImportedHolding`.
- **`PRD-10` (`D001`–`D004`):** `@desk` threads stay collapsed during and after runs with live inline per-bot progress preserving manual expand toggle; consolidate `styles/rooms.css` into `nightwire/*.css` anchored on `nightwire/tokens.css`; enforce unmasked geometry/reflow/`axe-core` assertions AND commit fresh unmasked 5-state PNG baselines under `apps/web/e2e/night-wire-baselines/`; auto-scroll on `APPROVE ONCE` follow-ups only within `<= 120px` of bottom (else `"↓ New reply"` jump pill).
