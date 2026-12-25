# 01 — UI Specification

The complete description of the Night Wire front end. The visual system
(tokens, type, rules) is `../../DESIGN.md`; the approved mockup is
`../mockups/night-wire.html`. This spec is the source of truth for what the web
UI must do.

## 1. Product summary

- **What:** a private wire-service desk for one reader. Five specialist AI
  agents (ATLAS, MARA, VIGIL, QUILL, LEDGER) convene on a question, file
  sourced dispatches onto a live rail, and the Chief (ATLAS) writes the lede.
- **Mode:** Operate — a tool the user works in, dense and keyboard-friendly.
- **Primary user:** a personal investor/analyst in an evening desktop session,
  working with their own book, mandate and watchlist.
- **Core promise:** every number has a source and an as-of; configuration
  (mandate) visibly changes the answer; disagreement is visible.

## 2. Shell and layout

```
┌──────────────────────────────────────────────────────────────────────┐
│ Masthead — amber band: TerminalQ · PRIVATE WIRE │ badge · sess · opened │ 46px
├──────────────┬──────────────────────────────────────┬────────────────┤
│ The Desk     │ The Wire                             │ Mandate        │
│  (roster)    │  wire-top: THE WIRE · THREAD · filter │ Book table     │
│              │  question block                      │ Ledger         │
│              │  lede card (verdict, dissent, chips) │                │
│              │  dispatch stack with rail            │                │
│  legend      │  ── ask zone (sticky bottom) ──      │                │
│  session     │                                      │                │
└──────────────┴──────────────────────────────────────┴────────────────┘
```

Grid: `236px | minmax(0,1fr) | 290px` (desk · wire · side).

| Breakpoint | Layout |
|---|---|
| ≥ 1121 px | full shell; lede headline 24px; chips label visible; wire + side scroll independently |
| 881–1120 px | `204 | 1fr | 262`; lede 21px, body 13px, question 17px, verdict values 12px; scenario label hidden; chips stay one row; side fits content |
| ≤ 880 px | single column: **wire → desk → side** (DOM order: desk, wire, side is re-ordered by CSS grid areas); document scrolls; ask zone docks sticky at bottom of viewport; roster becomes 3-column grid; verdict stacks vertically; dispatch inset narrows (52px), rail 23px |
| ≤ 560 px | masthead 40px, wordmark 17px, session id hidden, badge and "opened" clock stay on one line, chips stretch evenly |

Height/scroll rules:

- Desktop: `html, body, .app` fill the viewport; the wire column is the primary
  scroller; the side rail scrolls only if content overflows; the masthead and
  ask zone are fixed.
- The first viewport (1440×900) must show: masthead, roster, question, lede,
  dissent, source chips, the start of the first dispatch, Mandate, Book and
  Ledger header/list. The wire scrolls for the rest.

## 3. Masthead

| Element | Spec |
|---|---|
| Ground | solid amber `#E89842`, ink `#18110A`, bottom rule `#6C4719`, 46px tall (40px ≤560) |
| Wordmark | "TerminalQ" Spectral 600, 21px; `PRIVATE WIRE` mono uppercase 11px, dim ink `#402A10`, letter-spacing .16em (hidden ≤560px) |
| Right group | `SYNTHETIC DEMO` badge (outlined, 11px mono) when `mode=synthetic` — for `mode=live` the badge text is `LIVE` and the outline/ink stay; `SESS {session_id}`; 6px clock mark; `opened {HH:MM} UTC` |
| Source data | `DeskState.session_id`, `opened_at`, `mode` |
| Rules | Badge text is derived from mode; timestamps formatted from UTC to `HH:MM` in the user's local timezone? **No** — keep UTC for consistency with the wire (`opened 22:41 UTC`); the session clock never ticks (it is the open time, not a live clock) |

## 4. The Desk rail (left)

| Element | Spec |
|---|---|
| Header | `THE DESK` left, `{n} AGENTS` right (micro) |
| "All dispatches" row | mark tile with `all` (mono 11px), label `ALL DISPATCHES`, italic subline `the full thread`, status line `{filed} filed`; selected by default when no agent filter is active |
| Agent rows (one per roster agent) | 28px letter-mark square; uppercase callsign; italic role; status dot (6px square) + activity text (11px mono, one line, max 40 chars). Mark tile turns amber (ink) when selected |
| Status colours | ready = green `#59C07F`; reading = amber `#F0A44C` pulsing; dissent = red `#F07A64`; watching = `#7D725F` |
| Legend | `READING THE DOTS` micro label + `ready` / `reading` / `dissent` with their dots (11px mono) |
| Footer (pinned bottom) | `SESSION` micro + `{session_id} · opened {HH:MM} UTC` (12px mono) |
| Selection | Clicking an agent sets the filter to that agent (`aria-pressed=true`); clicking it again or `ALL DISPATCHES` clears the filter. Selection highlights the row (`agent-selected-bg` + amber border) |
| Empty roster | Impossible in v1 (5 agents); if API returns 0 agents, show `No agents available.` and disable ask |

## 5. The Wire (centre)

### 5.1 Wire top bar
`THE WIRE` micro + `THREAD {thread_id}` mono dim; right: filter label
`Filter · All agents` by default, `Agent filter · {AGENT}` when filtered.
48px? — actual height ~36px, hairline bottom border.

### 5.2 Question block
- Micro: `THE QUESTION`
- Question text: Spectral italic 500, 18px (17px ≤1120), max 62ch, balanced
  wrapping.
- Meta: `filed {HH:MM:SS} UTC · {agent_count} agents convened · {s} s`
  where `s = convened_ms / 1000` rounded to 1 decimal. While convening:
  `filed {HH:MM:SS} UTC · {agent_count} agents convening…`. While
  re-briefing: `filed … · re-briefed for {risk label} mandate`.
- If the thread is a fallback/scope thread, same format; lede is the scope
  sheet (see 5.3).

### 5.3 Lede card (ATLAS)
Full 1px amber hairline border, card ground `#19140C`, padding 13/16/12.

| Part | Spec |
|---|---|
| Slug row | `Atlas` amber mono uppercase · `desk chief` spectral italic · `the lede` spectral italic · right: `{filed_at HH:MM:SS UTC} · confidence {confidence}` (11px mono); hairline below |
| Headline | Spectral 500, 24px (21 ≤1120), max 31ch, line-height 1.12, balanced; for scope sheet `The desk is on it.` |
| Body | Spectral 400, 13.5px, line-height 1.52, max 68ch |
| Verdict strip | 3 columns between hairlines: `STANCE`, `THE MOVE`, `WINDOW` (micro 11px labels); values Spectral 500 13px; `THE MOVE` value in amber. Values verbatim from `Lede.verdict.{stance,move,window}`; use non-breaking spaces so `$8,650` never splits |
| Dissent line | Rendered only when `Lede.dissent != null`: flat red tint `rgba(240,122,100,.06)`, red-outlined `DISSENT` tag (11px mono), italic 13px dissent-ink `#E8C9BF` text, max 72ch |
| Source chips | One per `Lede.sources[]` — label button (mono 11px, `source-chip`); click toggles an inline detail box below the chip row (blue left rule, 11px mono, detail split on ` · `). `aria-expanded` reflects state |
| Footer | Source chips row followed by `foot_note` (11px mono); note is server copy, rendered verbatim |
| States | Hidden/absent while `lede == null` (convening) — replaced by a filing state (see 03). Re-brief re-enters with a 0.5s fade/blur animation |

### 5.4 Dispatch stack
- Header: `DISPATCHES FILED` left, `{counts.filed} filed · {counts.dissent} dissent` right (micro), hairline below.
- Rail: 1px vertical amber hairline at x=29px down the stack; each dispatch has a 21×21 square node at x=19px aligned to its slug line. Node = agent mark mono 11px. Filed node = amber fill, ink mark; dissent node = red fill; unfiled/pending = outline.
- Dispatch card (order = `Thread.dispatches[]`; hidden if agent filter excludes):
  - padding 14/4/13 with 62px left inset (52px ≤880).
  - Slug: agent id uppercase 11.5px mono; `·`; role italic 12px; optional `DISSENT` red tag (11px mono) when `dissent: true`; right meta `filed {HH:MM:SS} UTC · {latency}s` (latency display = round(latency_ms / 1000) + "s"); wraps to a new line ≤880.
  - Headline: Spectral 500 17px, max 42ch, balanced.
  - Body: Archivo 13.5px, line-height 1.55, max 76ch.
  - Sources row: `SourceRef` chips (same behaviour as lede chips) + `Show query` blue toggle button (only if `query != null`; when null the button is hidden). Query expanded = `<pre class="query-block">` after the row, 11px mono, dark ground.
  - Dissent dispatch: flat red tint `rgba(240,122,100,.045)` background + red node.
  - Hover: `#171209` background (dissent: tint increases).
  - Filing entrance: 0.55s cubic-bezier(.16,1,.3,1), opacity/translateY(7px)/blur(2px) → none; stagger 140ms + 180ms per index on convene, 60ms per index on filter/re-brief.
- Empty stack (convening, before first dispatch): show a subtle filing state (see 03; micro text `The desk is reading…` under the header).

### 5.5 Ask zone (sticky bottom of wire)
- Boundary: 1px amber rule top; ground `#0D0A07`; padding 10/20/16.
- Scenario chips row: micro label `SCENARIO` (hidden ≤1120) + chips from `Starters.starters[]` (label uppercase mono 11px). Active chip = the thread's `starter_id` (or the routed starter); amber fill, ink text. Clicking a chip creates a thread via `POST /threads` with that `starter_id` and its question (not a client-side swap).
- Ask form: input (Archivo 13.5px, ground `#0B0906`, hairline border, 9/11 padding, amber caret) + green `File ↵` submit button. Placeholder: `Ask the desk — or @risk, @macro, @quill`.
- Hint row: `↵ files · @agent addresses a specialist · / focuses this line` left; `authored demo scenarios` right (in live mode: `live desk`).
- Behaviour:
  - Enter submits; empty input is ignored.
  - `/` focuses the input when not already typing.
  - `Escape` clears an active agent filter.
  - Input beginning/containing `@risk`, `@macro`, `@research`, `@quill`, `@ledger`, `@atlas`, `@chief` (case-insensitive) sets `focus_agent` on the request and filters the UI to that agent after filing.
  - While a thread is convening, the submit button stays enabled (new question creates a new thread and switches active).

## 6. Side rail (right)

### 6.1 Mandate panel
- Header: `MANDATE` left, `{Risk label} · {cap}%` right (mono 11px).
- Note (italic 12px): `Changing it re-briefs the whole desk.`
- Three labelled selects, options from `Mandate.options`:
  - `RISK BAND`: Conservative / Balanced / Active
  - `HORIZON`: 5 years / 10 years / 15+ years
  - `COVERAGE`: US only / US + developed / Global
- Summary (12px mono, hairline above): `{Label} · {cap}% cap · {horizon.short} · {coverage.short}`; flashes amber briefly on change.
- On change: `PATCH /mandate` with the changed field(s); field controls are disabled while the request is in flight; on success update summary/option values from response; trigger re-brief state from `thread.status`/`lede.filed` events (or polling). On error: revert select to previous value, show a `Problem` line under the summary (title/detail), re-enable.

### 6.2 Book panel
- Header: `THE BOOK` left; right `{as_of formatted "22 Dec"} · ${total_value with thousands}`. Format: `22 Dec · $121,890.05`.
- Table columns: `SYMBOL`, `WEIGHT`, `LAST`, `CHG` (mono 11.5px, tabular numerals; weight `22.1%`, last 2dp, change `+0.84%` green / `−0.42%` red; null values show `—`). Rows are focusable (`role="button"`, tabindex 0) and activate (click/Enter/Space) by filling the ask input with `Brief the desk on {SYMBOL}.` and focusing it — no auto-submit.
- Cap flag line below table: `CapStatus.text` verbatim, amber when `status=over`, green when `inside`; hairline above; 11px mono.
- Target line below: `TargetMix.text` verbatim, micro 11px.
- Hover row: `#171209`; selected/focus ring amber.

### 6.3 Ledger panel
- Header: `LEDGER` left; right `{source_count} sources · {conflicts} conflict` (pluralize `conflict`/`conflicts`).
- Entries: display first 3 by default; each row = status tag (mono 11px bordered: ok = green border, flag = red border, warn = amber? use amber-dim) + text (11px mono, wraps). Flagged entries appear in the first three by contract.
- Toggle button: `Show full ledger` / `Collapse ledger` (`aria-expanded`).
- `Ledger.note` rendered as a small note at the bottom (`synthetic demo · not advice` in synthetic mode; disclaimer/live note otherwise).
- If `ledger == null` (convening): show `Ledger pending…` placeholder.

## 7. Copy and formatting rules

- Labels uppercase mono micro; body sentence case (per mockup); no exclamation
  marks; no hype adjectives.
- Times shown as UTC `HH:MM` or `HH:MM:SS UTC`; dates `DD Mon` or `DD Mon YYYY`;
  never client-localized in v1 (consistency with the wire).
- Money `$121,890.05` with thousands separators; approximate amounts server
  text `≈ $8,650`.
- Latency: `Math.round(latency_ms / 1000) + "s"`.
- Counts: `{n} filed · {d} dissent`; pluralize `1 dissent` / `2 dissents` (v1
  mockup always says `1 dissent`; rule applies).
- Problem display: use `title` as headline, `detail` as body; `code` only for
  diagnostics.

## 8. Empty, loading, and error states

See `03-states-and-interactions.md` §4 for each panel's states and exact
copy. Summary:

- First paint: shell renders immediately with skeleton bars for question/lede/
  dispatch/book/ledger/mandate; fetch in parallel; failures render a
  `ProblemCard` in that panel without blanking the page.
- No active thread: wire shows a welcome block (`THE DESK IS IDLE` + a line
  `Ask the desk a question, or pick a scenario below.`) and the ask input is
  focused.
- Convening: lede skeleton (`THE DESK IS READING…` + animated detents) and
  dispatch stack shows arriving dispatches; agent dots `reading`.
- Failed thread: lede replaced by error card with `error.title`/`detail` and
  a `Ask again` hint; ask bar stays usable.
- Re-briefing: lede and affected dispatches dim/refile with animation; mandate
  controls busy until `ready`.

## 9. What the UI must NOT do

- Compute weights, cap status, move dollar amounts, summaries, or verdict text.
- Hardcode mandate options/caps/labels.
- Invent or rewrite source chips, foot notes, disclaimers or ledger entries.
- Show `reference`/example portfolio data when the API reports no book.
- Reinvent the visual language: tokens come from `DESIGN.md` (amber-on-carbon,
  Spectral/Archivo/Azeret Mono, flat borders, square corners, no shadows).
- Add a fake command-line function-key bar or terminal costume; the ask input
  and selects are standard controls.
