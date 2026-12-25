# 02 — Product Anatomy

What is actually on the screen, and what is in the product. Sources: S1, S4,
S5, S6, S7, S8, S9, S10, S11, S14, S16, S18, S19, S20, S22, S23, S28, S30.

## The desktop

- **Client-server architecture.** Server-side on multiprocessor Unix; client
  is a Windows application connecting through a Bloomberg-provided router or
  over IP via **Bloomberg Anywhere** / Citrix; mobile apps for Android/iOS.
  Hardware today is accessories: custom keyboard, fingerprint reader, dual
  screens. [S1]
- **Panels.** Logging in opens up to **four panels/windows**, each an
  independent workspace with:
  1. **Toolbar** — menu tab, dropdown of recently loaded securities (current
     security visible), icons for export, favorites, help, defaults/display.
  2. **Command line** — where you type a ticker, function mnemonic, or keyword
     search; **autocomplete makes the entire Terminal discoverable from the
     command line**.
  3. **Function area** — the output of the function. [S7]
- **Displays.** Typical setup is **two monitors** (dual-screen configuration
  with adjustable heads); most setups use 2–6 displays; panels can be spread
  across them. [S1][S10][S11]
- **Active panel** is marked by a blue cursor; `<PANEL>` key or clicking
  switches panels. [S10][S7]
- **Launchpad** (`{BLP GO}`): customizable dashboard of persistent
  "components" (monitors, news, inbox, charts), separate from the four panels.
  A classic use is a constantly visible 30-stock list. [S1]
- **Saved displays:** "Save Display" recalls the screen layout at login. [S10]

## The keyboard

Released 1990 (trackball + voice chat), 1992 speaker/mic, biometric
fingerprint reader in the early 2000s; IDSA IDEA award 2004 for the dual-screen
+ keyboard design with fingerprint scanner and squawk mic. [S1][S3][S11]

| Colour | Meaning | Keys |
|---|---|---|
| **Red** | Stop / Cancel / Log off | Esc/CANCEL, login/logout keys |
| **Green** | Action keys | `<GO>` (Enter), Help (twice = Help Desk), Menu |
| **Yellow** | Market sector (F2–F12) | GOVT, CORP, MTGE, M-MKT, MUNI, PFD, EQUITY, COMDTY, INDEX, CURNCY, CLIENT/ALPHA |
| **Blue** | Panel navigation | `<PANEL>` |
| Black | Data entry | tickers, function codes, dates, search terms |

- `<GO>` is the enter key, coloured green, named after the Monopoly board
  ("passing GO"); Enter executes the command line. [S1][S8]
- `<MENU>` moves up one level in the function hierarchy; Back/Page Back/Fwd
  navigate; History recalls previous commands; `<HELP>` searches the whole
  system and once shows help for the current function. [S1][S8][S9]
- Traders' shorthand writes keys in angle brackets: `{VOD LN Equity GO}`,
  `{HP GO}`, `{DVD GO}`, `{CN GO}`, `{USDEUR Curncy GO}`. [S1]
- Hardware detail: early SEA100 ~3 kg with 3 mm key travel and 19 mm pitch,
  500 PPI fingerprint sensor; current "Starboard" keyboard 1.08 kg, chiclet
  keys. Alt-K shows a keyboard diagram. [S1][S9]

## Command grammar

```
TICKER  [VENUE]  <MARKET SECTOR>  FUNCTION   <GO>
IBM US           <EQUITY>         DES        <GO>
VOD LN           <Equity>         HP         <GO>
USDEUR           <Curncy>         <GO>
WEI              <GO>                         (non-security function)
```

- A security is *loaded* (ticker + venue + sector suffix) and every
  security-specific function then operates on it. [S7][S30]
- **Functions are two kinds:** non-security (market-wide, e.g. WEI, MOST, ECO)
  and security-specific (require a loaded security, e.g. DES, FA, HP, GP).
  [S7]
- Function mnemonics are short, memorable and shown in the toolbar. [S7]

## Function catalog (sampled across the product)

| Domain | Functions (mnemonics) |
|---|---|
| Company | DES (description), FA (financials), ANR (analyst ratings), ERN (earnings), DVD (dividends), CF (filings), HDS (holders), SI (short interest), BETA (beta), SPLC (supply chain), EQS (equity screener) |
| Price & chart | HP (historical price), GP/GIP (graph), G (chart library), GR (ratio chart), GV (volatility graph) |
| News & monitors | N (news search), TOP (top news), CN (company news), MOST (most active), IMAP (intraday market map), WEI (world indices), WEIF (index futures), GLCO (commodities), IPO, ECO (economic calendar) |
| Rates, FX, bonds | WIRP (rate-move probabilities), GC (yield curve), YAS (yield & spread analysis), DDIS (debt by maturity), FXIP (FX info portal), ALLQ (dealer quotes) |
| Options | OMON (option monitor), OVME (pricer), OVDV (volatility surface) |
| Portfolio & research | PORT (portfolio & risk analytics), MODL (financial models), BDVD (dividend forecast), ALTD (alternative data), BI (Bloomberg Intelligence), DS (document search) |
| Help/system | HELP, LAST, EASY, HDSK, PDFB (launchpad settings), SECF (security finder) |

Mnemonics sourced from S30 (secondary, 2026), S7, S16, S22, S28.

## The product pillars

1. **Market data & quotes** — real-time prices across asset classes, news,
   economic data, historical data back 20+ years. [S3][S7]
2. **News** — Bloomberg News (5,000+ stories/day), TV, radio, Businessweek;
   integrated into the Terminal (`TOP`, `N`, `CN`). [S3][S4][S5]
3. **Messaging** — **Instant Bloomberg (IB)**: chat between Terminal users
   and across firms, chat rooms, file sharing; ~40M chats/day in 2026.
   Long cited as the biggest driver of dominance. [S4][S20]
4. **Analytics** — bond yield/spread analysis, yield curves, options pricing,
   FX, economic calendars, equity screening, technical and fundamental
   analysis, portfolio & risk analytics (PORT), performance attribution, risk
   models (MAC HPA), Bloomberg Intelligence research (350+ analysts). [S7][S19][S4]
5. **Execution** — electronic trading / order management across multi-asset
   classes, with pre- and post-trade analytics. [S1][S4]
6. **Research & documents** — Bloomberg Intelligence, sell-side research,
   RMS Enterprise, Document Search (DS) over hundreds of millions of company
   documents, notes and transcripts. [S18][S33]
7. **Data plumbing** — Excel add-ins, **BLPAPI** open API SDKs (Python, C++,
   Java, .NET, etc.), **BQL**, BQuant, **Data License Plus**, Enterprise MCP.
   [S1][S23]
8. **Mobility** — Bloomberg Professional app for iOS/Android, Bloomberg
   Anywhere remote access, Apple Vision Pro support mentioned in ASKB roadmap.
   [S1][S22]
9. **Support & education** — 24/7 Help Desk (twice `<HELP>`), Bloomberg Market
   Concepts (BMC) training, university education program. [S8][S7]

## The ecosystem (analyst → quant → enterprise)

- **Excel**: Terminal ships Excel add-ins; most models pull Bloomberg data
  from spreadsheets. [S1]
- **BLPAPI / BQL / BQuant**: programmatic access and a Python analytics
  environment; BQuant Desktop/Enterprise combine compute with data and
  analytics. [S23][S5]
- **Data License Plus (DL+)** and **Enterprise MCP** (Sep 29, 2026): the
  licensed-data surface for enterprise AI agents — "AI access layer for DL+",
  >100M securities and 50,000+ fields, AI-ready metadata (field meaning,
  calculation, qualifiers like currency, price type, as-of date),
  semantic field discovery and entity resolution, narrow tool design (one
  security discovery + one field discovery), reusable "Workflow Skills"
  (e.g. outlier detection, price-deviation review, sanctions exposure),
  entitlement validation on every request, ODS resolution, per-call caps.
  Bloomberg hosts the MCP; the client owns the agents/prompts. Real-time data
  and a Terminal-subscriber desktop path are announced as future. [S23][S5]
- **Bloomberg's standards role**: per the launch coverage, Bloomberg leads the
  MCP Financial Services Interest Group, has seats on the Agentic AI
  Foundation board and technical committee, and authors enterprise-governance
  MCP proposals. [S23]

## What this means for a TerminalQ surface

- The Terminal has **one entry point** (the command line) from which every
  function is discoverable; it does not make the user learn 32 unrelated
  commands.
- The **security object** is the context; functions are verbs applied to it.
- **Panels** persist context across tasks; Launchpad persists *watched* lists.
- Data, news, chat and analytics live **side by side**, not in separate apps.
- Enterprise integrations (Excel, BLPAPI, MCP) reuse the same language and
  metadata, so one mental model teaches all of them.
