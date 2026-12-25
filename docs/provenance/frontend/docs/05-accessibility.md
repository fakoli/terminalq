# 05 — Accessibility

Target: WCAG 2.2 AA where it applies to a desktop-biased dense tool; keyboard
parity for every mouse action, reduced-motion support, no colour-only signals,
and announced state changes.

## 1. Colour and contrast

Tokens are in `../../DESIGN.md`. Measured pairs (WCAG relative luminance):

| Foreground | Background | Ratio | Use |
|---|---|---|---|
| bone `#E9DECB` | carbon `#0E0C09` | 14.7:1 | body/app text |
| bone-2 `#D2C6B2` | card `#19140C` | 10.5:1 | secondary body |
| micro `#B3A288` | rail `#120F0B` | ~7.0:1 | micro labels/meta |
| dim `#B6A790` | panel `#161208` | ~7.2:1 | italic notes, chips |
| dim `#B6A790` | input `#0B0906` | ~7.4:1 | placeholder-adjacent |
| placeholder `#8B7C64` | input `#0B0906` | 4.9:1 | input placeholder |
| amber `#F0A44C` | card `#19140C` | ~9.0:1 | signal text |
| masthead ink `#18110A` | amber `#E89842` | 8.0:1 | masthead text |
| mast dim ink `#402A10` | amber `#E89842` | 5.8:1 | masthead secondary |
| dissent ink `#E8C9BF` | card tint `#241914` (approx.) | > 8:1 | dissent text on tint |
| action ink `#0C1F14` | green `#59C07F` | ~6.9:1 | `File` button text |

Rules:

- No text below 11px functional floor; body copy ≥ 13.5px; legal/synthetic note
  ≥ 11px; labels are 11px mono with `.09em` tracking.
- Colour never carries meaning alone: dissent has the word `DISSENT` + tag;
  status dots sit next to text labels; positive/negative values carry `+`/`−`
  signs; cap flag is text.
- Focus ring: 2px solid amber `#F0A44C`, 2px offset, visible on every
  interactive element, never removed.
- Selection: amber text/background; text selection amber on ink.
- Do not rely on the reading dot's pulse to indicate "reading": activity text
  also changes (`reading …`).

## 2. Keyboard

Every control is a native button/input/select or a focusable element with an
appropriate role (`book` rows: `role="button"`, `tabindex=0`, Enter/Space).
No click-only handlers.

| Key | Action | Scope |
|---|---|---|
| `Tab` / `Shift+Tab` | move focus in visual order | whole app |
| `Enter` | submit ask form | ask input |
| `Enter` / `Space` | activate focused button/agent/chip/book row | all controls |
| `/` | focus ask input (when not typing) | page |
| `Escape` | clear agent filter; close an expanded query/source? (v1: clears filter; expansion toggles by button/Space) | page/input |
| Arrow keys | native select behaviour | mandate selects |

Focus order: skip-link `Skip to the wire` (visually hidden until focused) →
masthead (no interactive) → desk rail (All dispatches, agents, legend) → wire
(top bar, question, lede chips/toggles, dispatch chips/toggles) → ask zone
(scenario chips, input, File) → side rail (mandate selects, book rows, ledger
toggle). After a `PATCH /mandate`, focus stays on the select. After creating a
thread, focus stays in the ask input (or returns to the body if submit came via
chip) and a live region announces the change.

## 3. Semantics and ARIA

- Landmarks: `<header>` masthead; `<aside aria-label="The desk">`;
  `<main aria-label="The wire">`; `<aside aria-label="Mandate, book and ledger">`;
  `<form>` for ask and each field labelled via `<label>`.
- Headings: `<h1>` visually hidden `TerminalQ — Private Wire` (wordmark
  visual); wire question as `<h2>`? The question is not a heading; lede headline
  `<h2>`, dispatch headlines `<h3>`, ledger/book/mandate panel titles as
  `<h2>`/`<h3>` with micro visual style. Keep one clear tree.
- Lists: roster as list of buttons; book as `<table>` with `th scope="col"`
  and caption (visually hidden "The book"); ledger as list.
- Status dots: `aria-hidden="true"`; status conveyed via adjacent text (activity
  + status word in DOM, can be visually hidden if copy demands — mockup shows
  `dissent` only in legend; for screen readers add visually hidden status text
  e.g. `Vigil, risk officer, status: dissent, over cap 7.1`).
- Buttons: `aria-pressed` on agent/All rows and chips; `aria-expanded` on
  source chips, query toggles, ledger toggle; `aria-controls` linking toggles
  to their target panel ids.
- Ask input: `aria-label="Ask the desk"`; inline error `aria-describedby` to
  the error line; submit disabled only while submitting (with `aria-busy`).
- Problem cards: `role="alert"` when they appear after an action; first-paint
  errors `role="status"`; never auto-focus a panel error.
- Live regions:
  - `aria-live="polite"` region announcing: "Desk convened for {question}",
    "{n} dispatches filed", "Vigil dissents", "Ledger updated: {s} sources,
    {c} conflict", "Mandate changed; desk re-briefing", "Thread ready".
  - Avoid announcing every visual animation; announce state transitions from
    SSE/status once per change; include counts.
- Lists and keys: dispatch `article` with `aria-labelledby` pointing at its
  headline id; agent name/role in the slug.
- Skip link: `Skip to the wire` visible on focus.
- Language: `<html lang="en">`; time values in UTC strings (readable by screen
  readers; `<time datetime="...">` where practical).
- Tables: tabular numerals enabled in mono.

## 4. Motion

- All motion from `03-states-and-interactions.md` §5 is disabled under
  `prefers-reduced-motion: reduce` (no entrance animations, no pulse, no flash).
- No auto-playing moving content beyond the reading pulse; no parallax.
- Re-brief flash conveys state also via text (`re-briefing…` in meta and a
  live-region announcement).

## 5. Responsive, zoom, text spacing

- Layout holds at 200% zoom (browser) on desktop: grids collapse at 880px;
  reflow to single column; no horizontal scrolling at 320 CSS px with 400%
  zoom (WCAG 1.4.10) — verify at 320 px width; horizontal scrolling only inside
  `<pre>` blocks (allowed).
- Text spacing: no fixed-height containers that clip text; labels wrap instead
  of overflowing; text can be resized 200% without loss (except the masthead
  brand at ≤560px; verify).
- Touch targets: controls are ≥ 24px high (WCAG 2.2 AA minimum) — inputs 42px,
  selects 30px, buttons 28–34px, agent rows ~52px. Book rows ~31px high; ensure
  ≥ 24px.
- Avoid content reflow media (no animation flashes); no auto-refresh shuffling
  of layout (data updates replace in place; scroll position preserved).

## 6. Forms and errors

- Labels visible (`RISK BAND`, `HORIZON`, `COVERAGE`), inputs associated.
- Errors announced and described: inline message with icon/text, programmatic
  association via `aria-describedby`, focus not stolen, value preserved.
- Required fields: only the ask input is required; empty submit does nothing
  (no error); validation message appears only for >500 chars or server 422.
- Selects disabled during PATCH; disabled state explained by an adjacent
  `aria-live` "Updating mandate…" (or button busy state on the select).

## 7. Verification plan

- Static: axe-core via `@axe-core/playwright` in E2E for every state (default,
  convening, re-briefing, failed, empty desk, filter, expanded query/ledger,
  mobile, error).
- Manual keyboard walkthrough script: `frontend/docs/testing` (add when UI
  built): tab order, all controls reachable, `/` and `Escape`, focus visible,
  no keyboard traps.
- Contrast: token pairs table above re-computed in a test using the values in
  `DESIGN.md` (fail CI if a pair drops below 4.5/3.0).
- Reduced motion: Playwright emulation `reducedMotion: 'reduce'` — animations
  absent, content reachable.
- Zoom: Playwright viewport 320×640, 200% zoom (device scale) with no horizontal
  overflow except `<pre>`.
- Screen reader smoke: VoiceOver/NVDA manual pass on the default + convening
  states (checklist recorded in the test plan).

## 8. Known constraints / exceptions

- The design is intentionally dense and dark (brand + use scene). This is not
  an accessibility exception: contrast is high, type floors set, and a
  high-contrast/light theme is not in v1.
- The amber masthead band uses dark ink at 8:1; the `PRIVATE WIRE` text at
  5.8:1 meets large-text requirements only — it is 11px, so **it must be
  adjusted to ≥ 4.5:1** (currently passes 4.5). Verified above: 5.8 ≥ 4.5 OK.
- Animations are disabled with reduced motion.
- No touch-only gestures; mobile layout is supported but the product is
  desktop-first.
