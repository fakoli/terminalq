---
name: TerminalQ — Night Wire
description: Private wire-service desk for one reader — amber ink on carbon, serif dispatches, mono apparatus.
colors:
  carbon: "#0E0C09"
  rail-bg: "#120F0B"
  panel-bg: "#161208"
  card-bg: "#19140C"
  amber: "#F0A44C"
  amber-dim: "#B98647"
  masthead: "#E89842"
  masthead-ink: "#18110A"
  mast-rule: "#6C4719"
  mast-ink-dim: "#402A10"
  mast-badge-rule: "#4F3313"
  mast-ink-soft: "#241709"
  bone: "#E9DECB"
  bone-2: "#D2C6B2"
  dim: "#B6A790"
  micro: "#B3A288"
  dim-strong: "#5D5140"
  placeholder: "#8B7C64"
  system-blue: "#8FB2D6"
  positive-green: "#59C07F"
  positive-green-hover: "#7EDBA4"
  positive-border: "rgba(98, 201, 138, 0.4)"
  action-ink: "#0C1F14"
  dissent-red: "#F07A64"
  dissent-ink: "#E8C9BF"
  watching: "#7D725F"
  agent-selected-bg: "#221B11"
  scroll-thumb: "#6A4B28"
typography:
  wordmark:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "21px"
    fontWeight: 600
    lineHeight: 1
    letterSpacing: "-0.01em"
  lede:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "24px"
    fontWeight: 500
    lineHeight: 1.12
    letterSpacing: "-0.012em"
  question:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "18px"
    fontWeight: 500
    lineHeight: 1.3
  question-compact:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "17px"
    fontWeight: 500
    lineHeight: 1.3
  lede-body:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "13.5px"
    fontWeight: 400
    lineHeight: 1.52
  dispatch-head:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "17px"
    fontWeight: 500
    lineHeight: 1.25
  dissent:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "13px"
    fontWeight: 400
    lineHeight: 1.45
  ui-base:
    fontFamily: "Archivo, ui-sans-serif, system-ui, sans-serif"
    fontSize: "14px"
    fontWeight: 400
    lineHeight: 1.5
  body:
    fontFamily: "Archivo, ui-sans-serif, system-ui, sans-serif"
    fontSize: "13.5px"
    fontWeight: 400
    lineHeight: 1.55
  compact:
    fontFamily: "Spectral, Georgia, serif"
    fontSize: "13px"
    fontWeight: 500
    lineHeight: 1.28
  note:
    fontFamily: "Azeret Mono, ui-monospace, monospace"
    fontSize: "12px"
    fontWeight: 400
    lineHeight: 1.4
  label:
    fontFamily: "Azeret Mono, ui-monospace, monospace"
    fontSize: "11px"
    fontWeight: 400
    lineHeight: 1.4
    letterSpacing: "0.09em"
  data:
    fontFamily: "Azeret Mono, ui-monospace, monospace"
    fontSize: "11.5px"
    fontWeight: 400
    lineHeight: 1.45
rounded:
  none: "0px"
spacing:
  xs: "4px"
  sm: "8px"
  md: "12px"
  lg: "16px"
  xl: "24px"
components:
  masthead:
    backgroundColor: "{colors.masthead}"
    textColor: "{colors.masthead-ink}"
    rounded: "{rounded.none}"
    height: "46px"
    padding: "0 18px"
  agent-row:
    backgroundColor: "{colors.rail-bg}"
    textColor: "{colors.bone}"
    rounded: "{rounded.none}"
    padding: "8px 6px"
  agent-row-selected:
    backgroundColor: "{colors.agent-selected-bg}"
    textColor: "{colors.bone}"
    rounded: "{rounded.none}"
    padding: "8px 6px"
  lede-card:
    backgroundColor: "{colors.card-bg}"
    textColor: "{colors.bone}"
    rounded: "{rounded.none}"
    padding: "13px 16px 12px"
  source-chip:
    backgroundColor: "transparent"
    textColor: "{colors.dim}"
    rounded: "{rounded.none}"
    padding: "4px 8px"
  ask-input:
    backgroundColor: "#0B0906"
    textColor: "{colors.bone}"
    rounded: "{rounded.none}"
    padding: "9px 11px"
  file-button:
    backgroundColor: "{colors.positive-green}"
    textColor: "{colors.action-ink}"
    rounded: "{rounded.none}"
    padding: "0 14px"
    height: "42px"
---

## Overview

**Night Wire** is TerminalQ's private wire-service desk: one reader, a house of five specialist agents, and a wire that shows what each one filed. Amber ink on warm carbon carries the brand; **Spectral** speaks the desk's editorial voice (masthead, question, lede, dispatch heads, agent roles), **Archivo** runs controls and dispatch copy, **Azeret Mono** runs slugs, timestamps and tabular data. The signature move is the **dispatch rail** — a continuous amber hairline in the wire gutter with square detents that fill as agents file. Dissent is a first-class state, not an error.

The mockup lives at `frontend/mockups/night-wire.html` (single self-contained file; fonts embedded; synthetic demo data).

## Colors

- **Carbon** (`#0E0C09`, rails `#120F0B`, panels `#161208`, cards `#19140C`) is the ground, with a warm bias — never neutral grey.
- **Masthead amber** (`#E89842`) is the committed field of the shell, with ink `#18110A`; supporting mast colours: rule `#6C4719`, dim ink `#402A10`, badge rule `#4F3313`, soft ink `#241709`.
- **Signal amber** (`#F0A44C`) marks selection and live emphasis; **amber-dim** (`#B98647`) is its resting form.
- **Bone** (`#E9DECB`) is reading text; **bone-2** (`#D2C6B2`) secondary; **dim** (`#B6A790`) and **micro** (`#B3A288`) carry apparatus; `dim-strong` `#5D5140` separates slug parts; `placeholder` `#8B7C64` is the ask input placeholder. All text pairs are ≥ 4.5:1 on their grounds.
- **Semantic colours** carry jobs: **positive green** (`#59C07F`, hover `#7EDBA4`, border `rgba(98, 201, 138, 0.4)`, ink `#0C1F14`) = ready / positive delta / the commit action; **dissent red** (`#F07A64`, ink `#E8C9BF`) = dissent and negative delta; **system blue** (`#8FB2D6`) = provenance, query blocks and expanded source detail; **watching** `#7D725F` = an idle agent. Red marks always come with the word **DISSENT**; colour is never the only signal.
- Border rules: `rgba(233,222,203,.16)` hairlines; `rgba(240,164,76,.42)` amber rule around the lede and above the composer. Scrollbars use `#6A4B28`.

## Typography

- Three voices, each with a job: **Spectral** (editorial voice — wordmark 21, lede 24, question 18 / compact 17, dispatch heads 17, verdict values 13, dissent 13, lede body 13.5), **Archivo** (dispatch body and UI base 13.5 / 14), **Azeret Mono** (data 11.5, labels 11, notes 12, timestamps, tables, chips, query blocks).
- Type ramp in use: **24 → 21 → 18 → 17 → 14 → 13.5 → 13 → 12 → 11.5 → 11**. Do not add intermediate sizes; adjust weight or tracking instead.
- Micro labels are uppercase, 11px, `letter-spacing: .09em`, colour `--micro`; no functional text below 11px (12px for session, hint, status and synthetic notes). The narrow breakpoint raises question/lede slightly down the ramp (17 / 21) and never below 11px.
- Body measures stay 65–75ch: `.lede-body` 68ch, `.d-text` 76ch. Lede headlines cap at 31ch and balance.

## Layout

- Desktop shell: masthead 46px over a three-column grid `236px | minmax(0,1fr) | 290px` (desk · wire · side). At ≤1120px: `204 | 1fr | 262` with the lede at 21px. At ≤880px the columns stack in order **wire → desk → side**; the ask zone docks sticky at the bottom. At ≤560px the masthead hides the session id and keeps wordmark, badge and opened-clock on one line.
- Wire column scrolls inside a fixed viewport; the side rail scrolls independently if its content overflows. The ask zone is fixed at the bottom of the wire column with a full amber hairline boundary and 16px bottom padding.
- Left rail groups: roster → legend → session footer (footer pinned bottom). Right rail groups: Mandate → Book → Ledger; every panel separated by a hairline and 10px padding.
- The first viewport reads: question → lede → dissent → start of the first dispatch; the rail, roster and book are visible without scrolling at 1440×900.

## Elevation & Depth

Flat. This world has no shadows, no blur and no elevation layers; hierarchy comes from hairline rules, tonal grounds, amber fields and type scale. One authoring exception: entrance motion uses a short blur-in of the dispatch card (≤ 3px) as the "filing" gesture; it is motion, not decoration.

## Shapes

Sharp corners everywhere (`border-radius: 0`). Roughly square blocks: detent nodes 21×21px, agent marks 28×28px, status dots 6×6px, clock mark 6×6px. Full borders frame the lede and dispatch cards; single-sided coloured bars are not used.

## Components

- **Masthead** — solid amber band: Spectral wordmark + mono "PRIVATE WIRE"; right: `SYNTHETIC DEMO` badge, session id, "opened" clock. On ≤560px the session id hides; the rest stays on one line.
- **Agent row** — 28px letter-mark, mono callsign, italic role, status dot + short act line. Selected = `agent-selected-bg` fill + amber 1px border; dot colours: green ready, amber pulsing reading, red dissent, watching `#7D725F`. Clicking filters the wire; clicking the selected agent or "All dispatches" clears the filter.
- **Lede card** — amber-framed, card-bg fill: slug line (`Atlas · desk chief · the lede` + timestamp/confidence), Spectral headline, serif body, three-column verdict strip (Stance · The move · Window), dissent line (dissent-ink text on a flat red tint, red tag), source chips + foot note. Mandate changes re-brief it: opacity/blur re-entrance, verdict and cap recompute, the book flag updates.
- **Dispatch** — 62px left inset holding the rail node; slug line with agent, role, optional `DISSENT` tag, filed time and latency; Spectral head; Archivo body (tokens `{{cap}}`, `{{over}}`, `{{riskLabel}}` resolve from the mandate); source chips expand details in a blue-ruled box; `Show query` opens a mono pre block. Dissent dispatches tint the ground and use a red node.
- **Ask zone** — chips row (labelled `Scenario` on desktop) + input + green `File ↵` button + help line. `/` focuses the input; `Escape` clears an agent filter; Enter submits. Button hover uses `positive-green-hover`.
- **Mandate panel** — note, three selects (Risk band, Horizon, Coverage), live summary. Any change re-briefs lede, roster, book flag and dispatches.
- **Book panel** — mono table (Symbol / Weight / Last / Chg), rows are focusable buttons that fill the ask input; amber `book-flag` states the cap breach in words; target mix line below.
- **Ledger** — tag + text rows; the conflict row is flagged with the red tag and appears third (visible without expanding); green/ok tags use `positive-border`; `Show full ledger` toggles the rest; a synthetic-demo note closes the rail.

## Do's and Don'ts

- **Do** keep the amber masthead and the dispatch rail as the two signature constants. They are the identity.
- **Do** render every number with its source chip and timestamp; provenance is part of the answer, not an afterthought.
- **Do** keep dissent visible with the word + the colour; never smooth a disagreement into the lede.
- **Do** let the mandate change the answer: cap, stance, move and book flag recompute; the desk visibly re-briefs.
- **Do** keep labels at 11px+ and body copy at 13.5px+; do not trade legibility for density.
- **Don't** add rounded corners, shadows, gradients, glow or glass — flat ink on carbon.
- **Don't** add a command-line function-key bar or a fake terminal prompt: the ask input is a standard field, not a costume.
- **Don't** show an example portfolio when the store is empty; empty states point at setup.
- **Don't** use colour alone for status; pair every dot/tag with a word.
- **Don't** add a third accent; semantic green/red/blue are the only other colours.
