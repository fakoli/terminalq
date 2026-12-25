# 03 — Design Language

The visual, interaction and hardware language of the Bloomberg Terminal, and
the design philosophy behind it. Sources: S1, S7, S8, S9, S10, S11, S12,
S13, S14.

## 1. Visual identity

- **Amber/orange text on a black screen.** It began in the 1980s because
  colour monitors were rare and most screens were amber or green on black.
  It stayed because it became the brand: Mike Bloomberg argued the
  amber-on-black gave the company a distinctive look — "you could walk onto
  a trading floor anywhere in the world and spot Bloomberg terminals across
  the room." [S13]
- **Colour as semantics, not decoration.** Red/green for direction
  (price moves), red/green/yellow keys for system actions; colour is
  functional. [S8][S13]
- **Dense tabular layout.** Data-heavy pages, grids, compact labels; the
  Terminal is optimized for how much a professional can read at once, not
  for whitespace. [S3][S12]
- **Recognizability as a product feature.** CEO Lex Fenwick (2010): "We have
  to be religiously consistent … You can see a Bloomberg from a mile away."
  Users identify the product by sight. [S12]
- **The dark financial terminal became a convention.** Competitors later
  adopted similar black screens; the aesthetic is now a category signal.
  [S13]

## 2. The keyboard as interaction design

The keyboard is the clearest expression of the Terminal's design thinking:
it turns a vocabulary into muscle memory.

- **Three colour-coded verb classes + a sector class + navigation:**
  red = stop/cancel/log off; green = action (`<GO>`, Help, Menu);
  yellow = market sector (F2–F12: GOVT, CORP, MTGE, M-MKT, MUNI, PFD,
  EQUITY, COMDTY, INDEX, CURNCY, CLIENT/ALPHA); blue = `<PANEL>`. [S8][S9][S14]
- **Named keys replace function-key numbers.** F8 is not "F8", it is
  `EQUITY`. F10 is `INDEX`. Esc is `CANCEL`. Enter is `GO`. The labels carry
  meaning. [S1]
- **Grammar lives on the keys:** `TICKER <SECTOR> FUNCTION <GO>`. The keys
  are a sentence. [S1][S7]
- **Physical cues for state:** red for danger/stop, green for execute, the
  Monopoly-inspired `GO` for committing a command. [S1]
- **Support built into hardware:** `<HELP>` searches the whole system and
  twice summons the 24-hour Help Desk; `<MENU>` climbs the function
  hierarchy; History/Last recall what you did. Discovery is never far away.
  [S8][S9]
- **Hardware ergonomics:** 3 kg -> 1.08 kg, 3 mm travel and 19 mm pitch to
  chiclet keys, trackball (1990), speaker/mic (1992), fingerprint login
  (2000s), dual-screen heads on a single arm (IDSA award). [S1][S3][S11]

## 3. Interaction grammar & navigation

- **One command line, whole system discoverable.** Typing a ticker, mnemonic
  or keyword; **autocomplete** completes the system from the command line.
  [S7]
- **Hierarchy via `<MENU>`; history via `<LAST>`/History; addressability via
  security + function.** [S1][S9]
- **Persistent context in panels:** each panel remembers its loaded security
  and last function; up to four panels run independently. [S7][S10]
- **Launchpad for persistent monitoring:** components that stay on screen
  (watchlists, news tickers, inbox). [S1]
- **Everything is typeable and copyable.** Commands appear as
  `{TICKER SECTOR FUNCTION GO}` strings that users share in chat and docs;
  the Terminal's instructions are portable text. [S1]
- **Security identifiers are explicit:** ticker + venue/exchange suffix +
  asset class (e.g. `VOD LN Equity`, `USDEUR Curncy`). Ambiguity is resolved
  by syntax, not clicks. [S1]

## 4. Design philosophy (as stated and as observed)

- **"Religiously consistent."** The core look and interaction model are
  protected; newer surfaces (AI, mobile) are added around them rather than
  replacing them. [S12][S20]
- **"Hide complexity"** — Bloomberg's UX team frames modernisation as
  concealing complexity while preserving user acceptance. Ash Brown, Global
  Head of UX: "The concept of user acceptance is really important." The UX
  team "designs with empathy" for 325K+ users when evolving the Terminal.
  [S36]
- **Discoverability via the command line** — the autocomplete was added
  specifically so the system could be discovered by typing. [S7]
- **The 2012 Bloomberg NEXT program** ($100M, multi-year) was explicitly
  about improving discoverability and usability of the Core Terminal —
  evidence that even Bloomberg treats "learnability for new users" as a
  distinct problem from "efficiency for power users". [S1]
- **Help and training are part of the product:** BMC (Bloomberg Market
  Concepts), library guides, university programs, 24/7 desk. [S7][S8]

## 5. Why it looks "old" — the critique

- **The 2010 UX Magazine critique** ("The Impossible Bloomberg Makeover" by
  Dominique Leca) called it "hideous" and argued the design persists because
  users take pride in mastering a complex interface: "The pain inflicted by
  blatant UI flaws such as black background color and yellow and orange text
  is strangely transformed into the rewarding experience of feeling and
  looking like a hard-core professional." It noted IDEO's 2007 redesign
  proposal and Lex Fenwick's consistency defense. [S12]
- **The counterpoint (Ted Merz, 2021):** the amber-on-black is branding,
  recognizable on any trading floor, and competitors copied it. The critique
  misses why a dense, memorizable interface is efficient for users who live
  in it all day. [S13]
- **Accessibility:** Bloomberg's own UX team has published work on "Designing
  the Terminal for Color Accessibility" — researching dark-background
  contrast and colour discrimination, noting difficulty distinguishing
  darker colours on dark backgrounds. [S37]
- **The real trade-off:** the interface is optimized for *throughput of
  expert users* and *brand recognition*; it is not optimized for first-run
  discoverability. The Terminal mitigates with autocomplete, `<HELP>`, menus,
  training, and a $100M usability program — not by simplifying the look.
  [S1][S7][S12]

## 6. The AI-era design language

Bloomberg's 2024–2026 AI features add a new layer while keeping the old
grammar:

- **Embedded, not a destination.** AI summaries appear *inside* existing
  functions (`CN <GO>`, earnings transcripts, document search, PORT) rather
  than as a separate app. [S18][S16][S19]
- **Three-bullet summaries** at the top of news; timestamped summary blocks
  in Company News with topic grouping. [S32][S18]
- **Click-through to source.** Summary bullets link to the corresponding
  transcript excerpt; context links jump to `{MODL<GO>}`, `{BDVD<GO>}`,
  `{SPLC<GO>}`; ASKB answers cite original sources and, for private chats,
  cite the source chat. [S16][S1][S20]
- **Show your work.** ASKB can display the BQL code used for analyses so it
  can be inspected and reused; workflows and BQL can be shared. [S22][S6]
- **The conversational layer has a name and a function code.** ASKB is both a
  chat interface and a thing you invoke; it is pinned to the mobile tab bar.
  [S20][S6]
- **Continuity across devices.** Start on desktop, continue on mobile;
  personal lists (Worksheets/watchlists) carry into the conversation. [S6][S20]
- **Colours remain the same.** Screens described by users are still dark,
  dense, multi-panel — the AI layer sits inside that frame. [S12][S13]

## 7. Design-language checklist for TerminalQ

What we can borrow:

1. **A grammar of verbs**, not a list of endpoints — short, memorable names
   that compose with an object (symbol, portfolio).
2. **Colour semantics with meaning** — red stop, green action, yellow
   domains, blue context. If we render a terminal UI, use the same classes.
3. **One discoverable command surface** with autocomplete; the system should
   teach its vocabulary through the input box.
4. **Persistent context panes** (a loaded symbol, a portfolio, a watchlist)
   rather than repeating parameters every turn.
5. **Density with provenance** — compact tables, every number with source +
   as-of; click-through is the trust mechanism.
6. **Identity** — a recognizable visual signature (amber-on-dark, monospace
   grid, dense tables) is part of the product, not decoration.
7. **A "GO" moment** — an explicit, low-friction commit to run the command.
8. **Help built in** — every surface should answer "what does this mean?"
   in one action.

What to avoid:

- Replacing the power-user grammar with prose-only chat (the critique/defense
  both show the value of a typeable language).
- Hiding the source or the calculation.
- Redesigning for first-run beauty at the cost of daily throughput — but
  note Bloomberg spends heavily to bring first-run up to speed (autocomplete,
  help, training), so "discoverable" and "dense" are not opposites.
- Treating "old-looking" as a bug; treating "undiscoverable" as one is right.
