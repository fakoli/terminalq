# TerminalQ Browser Accessibility Release Checklist (WCAG 2.2 AA)

The automated accessibility checks are required for each release (`R012`,
`R014`, `R015`). The VoiceOver and Orca walkthroughs are optional. Use
them to assess spoken output, landmark announcements and focus behavior.
Automated results alone cannot establish screen-reader behavior or full
WCAG conformance.

## 1. Required automated checks

Run both commands against a freshly built web bundle (`npm --prefix apps/web run build`):

```bash
TERMINALQ_ENFORCE_RELEASE_SIGNOFF=1 npm --prefix apps/web test
./scripts/test-e2e
```

Confirm every automated check passes:

- [ ] `apps/web/tests/action-labels.test.ts` scans JSX for internal run and turn IDs in accessible names. Check visible labels and spoken updates for the same issue when reviewing the screen.
- [ ] `apps/web/e2e/native-accounts.spec.ts` exercises room filters, draft and audience preservation, keyboard and touch replies, formatted preview, read-only access and thread order after reload.
- [ ] `apps/web/tests/accessibility.test.tsx` — skip link, roster keyboard navigation, `Escape` / `/` shortcuts, `DispatchCard` provenance `aria-controls` and `Escape` collapse, focus preservation across live snapshot updates and item removals, reduced-motion CSS, and reflow rules.
- [ ] `apps/web/e2e/accessibility.spec.ts` — `@axe-core/playwright` zero WCAG 2.2 AA violations at `1440×900` (unfiltered and filtered) and `390×844`, keyboard focus visibility (`>= 2px` cobalt outline), `prefers-reduced-motion: reduce` (`animationName: none`, `transitionDuration: 0s`), and computed WCAG 2.2 AA color contrast ratios (`>= 4.5:1` normal text, `>= 3.0:1` large text).
- [ ] `apps/web/e2e/responsive-visual.spec.ts` — visual baselines within `0.5%` perceptual diff at `1440×900`, `960×800`, and `390×844`, plus `320px` CSS width reflow (`WCAG 1.4.10`) with zero horizontal overflow.

## 2. Keyboard Navigation & Focus Preservation (`WCAG 2.1.1`, `2.4.1`, `2.4.7`, `2.4.11`)

Test without a mouse or trackpad in the target browser:

- [ ] **Skip link:** First `Tab` reveals `Skip to the wire` with a visible `2px` cobalt focus outline; activating `Enter` moves keyboard focus to `<main id="night-wire-main">`.
- [ ] **Desk roster:** `Tab` traverses `All dispatches` and every participant button; `ArrowDown`, `ArrowUp`, `ArrowRight`, `ArrowLeft`, `Home`, and `End` move focus across roster buttons; `Enter` or `Space` toggles the participant filter (`aria-pressed`) without moving focus away.
- [ ] **Dispatch sources:** `Tab` reaches each `.nw-source-chip`; `Enter` or `Space` toggles inline provenance (`aria-expanded`, `aria-controls`); `Escape` collapses the expanded provenance box and returns focus to the source chip without clearing an active participant filter.
- [ ] **Global shortcuts:** `Escape` clears an active participant filter while preserving focus on the current control; `/` from non-input controls focuses `#night-wire-ask-input` without inserting `/`; typing `/` inside `#night-wire-ask-input` enters `/` normally.
- [ ] **Composer submission.** Tab from the field to Send. Enter submits in the active desk. A draft-only saved view explains why Send is unavailable and keeps the draft. Ctrl+Enter submits in room chat.
- [ ] **Mobile research.** Use Read full analysis. Verify the state change is announced, focus stays on the disclosure and the complete text is reachable. Open specialist replies and check that the first reply is in view.
- [ ] **Dialogs.** Use the keyboard to open Privacy and bot settings on desktop and from the phone menu. Tab stays inside. Arrow keys move among tabs. Each plugin and server checkbox has its own name. Escape returns focus to a visible trigger.
- [ ] **Focus preservation during live updates:** Trigger a live room update (new revision, new dispatch, or removed participant/source) while focused on:
  - [ ] a roster participant button (focus stays on the button, or moves to the adjacent button / `All dispatches` if removed);
  - [ ] an expanded source chip (focus and provenance state remain intact, or move to a remaining chip / card if removed);
  - [ ] `#night-wire-ask-input` with typed draft text (focus and draft text remain intact).
- [ ] **Focus not obscured:** At `390×844` and `320×640`, tabbing down the page never hides the focused control behind the sticky composer dock (`.nw-ask-dock`).

### Account, conversation and chart checks

- [ ] Try passkey sign-in with the keyboard. Cancel the device prompt and
  use the password form. Check the passkey name, site and removal warning.
  In the local email journey, check the focus order, code paste, retry and
  status messages at 320px and desktop. Confirm that recovery is reachable
  from a second browser. Keep all credentials out of evidence.
- [ ] In separate browser profiles, read sign-in labels, password guidance,
  errors and the first-use password change. Check **People**, invitation
  role, history scope, consent, role changes, withdrawal and sign-out.
  Ensure a read-only user hears the restriction in place of the composer.
- [ ] Return from a person or bot filter to the whole room by activating its
  title. Create another room in an owner window and verify that the original
  selection, focus and draft survive. Use the keyboard to reply to a person
  and a bot, read each reply in context and close Markdown preview.
- [ ] Read each bot’s availability before expanding it. Check that only
  the owner can pause eligible bots. Check the explanation for the desk
  chief, coordinator and last responder. Distinguish an immediate Internet
  change from pending site, tool or plugin edits. Confirm a dialog returns
  focus on close.
- [ ] With separate permission for a live chart, check the provider
  disclosure, keyboard date selection, OHLC values, volume, omissions and
  **Candles** / **Line** controls at 320px and desktop. Keep private market
  selections out of the evidence. When no live call is authorized, mark
  that check untested. A fixture cannot prove live access.

If you perform an optional walkthrough, include the relevant account and
room checks above. Distinguish untested combinations from observed results.

## 3. Optional VoiceOver walkthrough on macOS

Verify in **macOS Chromium and Firefox** with **VoiceOver** enabled (`Cmd + F5`):

- [ ] **Landmarks rotor (`VO + U` -> Landmarks):** Announces banner (`header.nw-masthead`), complementary (`The desk`), main (`The wire`), complementary (`Mandate, portfolio, watchlist and ledger`), and form (`Desk composer`).
- [ ] **Headings outline (`VO + U` -> Headings):** Single `<h1>` (`TerminalQ`), logical `<h2>`–`<h4>` hierarchy with no missing section names.
- [ ] **Roster announcements:** Each button reads participant name, role/specialty, status word (`ready`, `reading`, `removed`), and pressed toggle state (`selected` / `not selected`).
- [ ] **Polite filter updates:** Toggling a participant filter announces `"Showing contributions from <Participant>."`; clearing back to all participants announces `"Showing contributions from all participants."`.
- [ ] **Dissent & status cues:** Dissent cards and verdict dissent rows announce explicit text (`DISSENT`, `challenge` / `objection`, `challenges`) rather than relying on color alone.
- [ ] **Composer and evidence.** Verify that the field announces “Ask the desk” with its keyboard help or draft-only explanation, the icon announces “Send” and source controls announce their state.
- [ ] **Degraded & recovery states:** Loading (`aria-busy="true"`), empty, interrupted, unavailable, unauthorized, and partial-panel error states announce clear titles, status messages, and panel-specific retry controls (`Retry Portfolio`, `Retry Ledger`, etc.).

## 4. Optional Orca walkthrough on Linux

Verify in **Linux Chromium and Firefox** with **Orca** enabled:

- [ ] **Landmark navigation (`M` / `Shift + M` in browse mode):** Reaches `The desk`, `The wire`, `Mandate, portfolio, watchlist and ledger`, and `Desk composer` cleanly.
- [ ] **Heading navigation (`H` / `Shift + H`):** Walks `TerminalQ`, `Desk`, room title, `Saved briefing`, `Dispatches filed`, `Evidence`, `Mandate`, `Portfolio`, `Watchlist`, and `Ledger`.
- [ ] **Interactive controls:** Roster toggle buttons (`aria-pressed`), source chips (`aria-expanded` + `aria-controls`), and Evidence provenance toggles announce state changes immediately on `Enter`/`Space`.
- [ ] **Live region updates:** Polite filter change announcements speak without interrupting current speech abruptly; `ErrorState` and `PartialLoadNotice` status regions read clearly.
- [ ] **Table semantics (`Portfolio`):** Column headers (`Symbol`, `Weight`, `Value`, `Status`) associate accurately with data cells via table navigation (`Alt + Shift + Arrows`).

## 5. Reduced Motion, Zoom & Responsive Reflow (`WCAG 1.4.4`, `1.4.10`, `2.3.3`)

- [ ] **Reduced motion:** Enable macOS *Reduce motion* / Linux *Enable animations: off* (`prefers-reduced-motion: reduce`). Confirm reading-dot pulse, dispatch card entrance animation, and hover transitions are completely suppressed (`animation: none`, `transition: none`).
- [ ] **Desktop fit.** Check the header, three columns, Session details and composer at 1440×900 and 960×800. Check the desktop research fold at 1120×800 as well.
- [ ] **Mobile reflow.** At 390×844 and 320×844 the active desk shows the decision, dissent, sources and thread above the composer. Open Rooms, Inspector and Privacy with the menu. Check the saved briefing separately.
- [ ] **Reflow at `320px` and `200%` browser zoom:** Zero horizontal scrolling (`scrollWidth <= clientWidth`), all text wraps without clipping, and every control remains operable.

## 6. Record the results

Include the candidate commit, date, platforms and automated results with
the release evidence. Keep the [visual approval log](qualification-signoff.md)
up to date. Record a manual result only when a reviewer has performed the
walkthrough and identified the browser and screen reader. Leave untested
combinations unverified.

For each optional walkthrough, record the following details.

| Candidate commit | Date (UTC) | Reviewer | OS and screen reader | Browser | Result and issues |
| --- | --- | --- | --- | --- | --- |
