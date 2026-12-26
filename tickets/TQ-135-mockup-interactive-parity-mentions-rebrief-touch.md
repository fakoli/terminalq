# TQ-135: Night Wire Interactive & Mobile Parity — `@mention` Preview, Re-Brief Delta, Touch Targets & CSS Systems

- **Severity:** `Medium`
- **Category:** `UX` / `Responsive` / `A11y`
- **Status:** `Open`
- **Area:** `apps/web/src/nightwire`, `apps/web/src/styles`
- **Discovered By:** `Mockup & Design Parity Auditor` (`ed81714c-d859-4ae8-a7e0-b82ee00df49f`)
- **Related:** [MOCKUP-PARITY-GAPS.md](MOCKUP-PARITY-GAPS.md), `docs/astra-review/02-room-ux.md`, `docs/provenance/frontend/docs/{03-states-and-interactions.md,05-accessibility.md}`

## 1. Bottom Line

Beyond layout/fold defects (`TQ-125`), four interaction and ergonomic gaps separate Night Wire from the design specs:
1. **No `@mention` autocomplete or pre-send responder preview in `AskZone`:** Users type `@risk` blind and only see resolution after submit (even though `mentions.ts` is already pure and `RoomComposer.tsx` + `useAddressingPreview.ts` exist unused).
2. **Stacked prior-snapshot re-brief compare:** `BriefingHistoryBar` dumps the old lede above the new lede with no mandate-change delta label, rather than a structured row-aligned `v1 → v2` comparison (`Stance`, `The move`, `Window`, cap delta) like the unused `RebriefComparison.tsx`.
3. **Mobile touch targets (`24–30px`) & rail label clipping:** `.nightwire-book-row-btn` (`24px`), `.nightwire-ledger-toggle` (`28px`), `.nightwire-field-select` (`30px`), and `.nightwire-src-chip` (~`24px`) are cramped on phones, and `.nightwire-agent-act-text` truncates with ellipsis instead of wrapping gracefully.
4. **Shared-room starter behavior & 3 overlapping CSS systems:** Scenario chips immediately submit (`01-ui-spec.md` §5.5) rather than populating an editable draft for shared rooms (`02-room-ux.md`), and `styles/global.css` (`.nw-*`), `styles/rooms.css`, and `nightwire/*.css` define three overlapping token/component stylesheets.

## 2. Verified Evidence

- `apps/web/src/nightwire/AskZone.tsx:131-141, 321-331` & `mentions.ts:363-416`.
- `apps/web/src/nightwire/NightWireWorkspace.tsx:918-938`, `BriefingHistoryBar.tsx:167-218`, `LedeCard.tsx:457-536` (bypassed version picker).
- `apps/web/src/nightwire/side-rail.css:108, 175, 298, 433`, `wire.css:359-370`, `desk-rail.css:138-140`.

## 3. Where to Adjust Code

- `apps/web/src/nightwire/AskZone.tsx` -> reuse `resolveMentionedParticipants` from `mentions.ts` to render live responder preview chips (with amber warning chip for unknown `@mentions`) and a keyboard-navigable `@` autocomplete popover (`ArrowUp`/`ArrowDown`/`Enter`/`Escape`); support editable draft insertion via Shift+Click or shared-room mode.
- `apps/web/src/nightwire/BriefingHistoryBar.tsx` -> render a compact row-aligned `prior → current` delta table (`STANCE`, `THE MOVE`, `WINDOW`, changed mandate field) and clean up bypassed `LedeCard` version markup.
- `apps/web/src/nightwire/layout.css` (`@media (max-width: 880px)` / `(pointer: coarse)`) -> raise mobile interactive control heights to `36–44px` without bloating desktop `1440×900` density; allow `.nightwire-agent-act-text` natural wrapping in `desk-rail.css`.
- Gradually converge `.nw-*`, `.tq-*`, and `.nightwire-*` onto one canonical stylesheet once `TQ-107` lands.

## 4. Acceptance Criteria & Verification

- [ ] Typing `@` in `AskZone` opens autocomplete, selecting `@risk` displays `VIGIL` responder chip without changing `DeskRail` filter.
- [ ] Mandate change `Balanced → Conservative` shows explicit side-by-side `v1 → v2` delta rows.
- [ ] Mobile `390×844` interactive tap targets measure `>= 36px` (target `44px`) with `0px` overflow at `320px`.
