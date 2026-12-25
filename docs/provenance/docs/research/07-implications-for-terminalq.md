# 07 — Implications for TerminalQ

Synthesis: what the Bloomberg research changes in the TerminalQ redesign.
Cross-references: `docs/redesign.md` (v2 architecture), `tickets/`.

## 1. Principles to adopt

| # | Principle | Where it came from | Design consequence for TerminalQ |
|---|---|---|---|
| 1 | **A language, not a menu** | Keyboard grammar, mnemonics, autocomplete [S1][S7] | Short verb vocabulary (`port`, `risk`, `brief`, `screen`) + intent-shaped MCP tools; every prompt has a one-line mnemonic; autocomplete/help in one action |
| 2 | **Context is loaded, not repeated** | Loaded security per panel; Launchpad [S7][S10][S1] | Active context object: a *loaded symbol*, *active portfolio*, *active watchlist*; tools default to it; persistent side panels |
| 3 | **Colour encodes verbs** | Red stop / green action / yellow sector / blue panel [S8][S9] | If a TUI/GUI exists: same semantic colour classes; red cancel/logoff, green execute, yellow domains, blue panes. No decorative colour |
| 4 | **Density is a feature** | Dense tables; amber-on-black identity [S13][S12] | Compact markdown tables, sparklines, monospace grid, one-screen briefings; not prose walls |
| 5 | **Identity is a product feature** | "See a Bloomberg from a mile away" [S12][S13] | A recognizable TerminalQ look (amber-on-dark, monospace, block charts) across CLI/desktop/preview |
| 6 | **Provenance is the trust contract** | Attribution, click-through, BQL display, validation [S16][S20][S22][S23] | Uniform envelope: `data` + `provenance[]` + `warnings[]` + `confidence`; server-rendered freshness + disclaimer; "show the query" |
| 7 | **Embed AI in the workflow** | Summaries inside `CN`, transcripts, `DS`, `PORT` [S16][S18][S19] | No separate "AI" tab: every workflow uses citations, source links and the same envelope; prompts weave the summary into the task |
| 8 | **Private context is the differentiator** | IB chats (3 months, cited), Worksheets, Drive [S20] | Local store is our private context: holdings, RSU, watchlist, notes, targets; ask questions across them with citations to file + line |
| 9 | **Workflows are reusable objects** | ASKB Workflows: templates, schedules, triggers, sharing [S6][S22] | `tq brief` scheduled via cron; workflow templates; alerts on price/drift triggers; saved to repo/profile, shareable |
| 10 | **Narrow tools, rich metadata** | Enterprise MCP: 2 discovery tools, field semantics, entity resolution [S23] | 9 intent tools + 6 prompts + resources (docs/redesign.md §3.5); tool descriptions specify invariants, units, failure modes; a `terminalq://catalog` resource |
| 11 | **Low autonomy by default** | ASKB publishes nothing; Enterprise MCP read access [S24][S23] | Read/synthesise only; user commits actions; no auto-trading; writes only via explicit ingest CLI |
| 12 | **Truth over fluency** | Corners: corrections, benchmark-free claims, first-3-sentences paper [S26][S24] | Number validator on summaries (every number must trace to a fetched fact); honest `confidence`; publish limitations in output; no invented freshness |
| 13 | **Fail loud, no fake data** | Reference-data fallback produced a fictional portfolio; IDSA/ docs "hide complexity" not fake it | Empty store → setup error naming `tq setup`; no `reference/*.example.md` fallback |
| 14 | **Help and onboarding are part of the product** | Help key, Help Desk, BMC, university guides [S7][S8][S9] | `tq doctor`, `tq setup`, `tq explain <concept>`, one-command demo, sample prompts; every tool has `help` docs |
| 15 | **Permissions and privacy are explicit** | ASKB Drive permissions; entitlement checks; 3-month chat scope [S20][S23] | Local-only holdings; scoped reads; audit CLI; no holdings leave the machine (only symbols/queries) |

## 2. Concrete features suggested by the research

1. **The "desk" dashboard (Launchpad analog).**
   `tq watch` / `terminalq_watchlist` (or snapshot): a persistent multi-panel
   view — holdings + watchlist quotes, allocation chart, risk tiles, RSU
   timeline, next events — refreshable, with `--json`/`--md` output. It is the
   first screen a user opens, like Launchpad. [S1][S4]

2. **Loaded context (panel analog).**
   A persistent state file (`~/.local/state/terminalq/context.json`) naming
   the active symbol and portfolio; prompts/tools default to it. The CLI
   prompt reads like `TQ AAPL>` — `DES`-like verbs operate on it. [S1][S7]

3. **Mnemonic command palette.**
   Keep the MCP tool names descriptive (`terminalq_portfolio_analysis`), but
   offer short console verbs and slash commands mapping to the same intents:
   `port` → `portfolio_analysis`, `risk` → risk section, `brief <SYM>` →
   `security_brief`, `mkt` → `market_overview`, `screen` → `screen`,
   `hp` → `history`. Autocomplete from a registry. [S7][S30]

4. **"Show query" on every number.**
   For any value in a brief, a `query`/`source` link: provider endpoint +
   params, and for analytics the exact formula/SQL (the BQL analog). [S22]

5. **Source-click provenance.**
   News/earnings/transcript summaries carry `source_url` + excerpt offsets;
   a `citations[]` array on the envelope; markdown footnotes. [S16][S20]

6. **Number validator.**
   A post-processing check before an AI summary is returned: every numeric
   token must match a number in the fetched source text; otherwise mark
   `unverified` in `warnings[]`. (Direct response to the 2025 correction
   episode and the first-3-sentences study.) [S26][S24]

7. **Scheduled briefs / triggers (ASKB Workflows analog).**
   `tq brief morning --at 08:30` and `tq brief portfolio --trigger drift>5%`:
   generate a sourced briefing via cron; store output; diff against yesterday.
   [S6][S22]

8. **Private-context Q&A.**
   An MCP prompt/tool: "what did I record about AAPL?" — searches local
   notes, holdings, watchlist notes, RSU grants; answers cite the file/line.
   Scoped, local only. [S20]

9. **Filing / transcript excerpts with jump-to-source.**
   When a summary cites a filing or earnings transcript, attach
   `{document_id, quote, url}` so the client can open the exact page. [S16]

10. **Color-semantic TUI theme.**
    Optional terminal renderer: amber-on-dark, monospace, red/green deltas,
    yellow=domain headers, blue=context/panel labels; high-contrast mode for
    accessibility (Bloomberg's own dark-contrast finding). [S8][S13][S37]

11. **Explain-this (`tq explain`) and in-tool help.**
    One action to explain a metric (Sharpe, VaR, beta) or a function; mirrors
    the `<HELP>` key and BMC training. [S8][S7]

12. **Degradation banner.**
    Like Bloomberg's AI summaries being labelled/attributed, and ASKB's
    validation: every output with partial source failure shows what is
    missing and why (`warnings[]` rendered in the footer). [S24][S6]

13. **Entitlements analog: data-sources config + capability matrix.**
    `tq doctor` shows which providers are configured, which capabilities are
    degraded (e.g. Finnhub calendar), and what each workflow can still do —
    the "governed data" idea at personal scale. [S23]

14. **Reproducible reports.**
    Every generated report saves its inputs' provenance (source, as-of,
    hashes) so it can be re-rendered later — the "audit trail" brand promise.
    [S1][S24]

## 3. Anti-patterns to avoid (learned from Bloomberg's own record)

- **Do not build 32 shallow endpoint tools.** Bloomberg's MCP design uses
  narrow discovery tools + metadata; our surface should be 9 intent tools +
  prompts. Tool explosion is the opposite of a language. [S23][S7]
- **Do not pretend to more accuracy than measured.** No "Data Freshness"
  written by the model from thin air; no unverified summaries; state limits.
  [S24][S26]
- **Do not let the model invent or transcribe numbers.** Server renders the
  tables; the model writes interpretation around them. [S24]
- **Do not design for status-symbol complexity.** Dense is fine; undiscoverable
  is not. Provide autocomplete, help, onboarding. [S12][S7]
- **Do not chase data breadth.** Koyfin/TradingView/AlphaSense and Bloomberg
  own that; own private context + provenance + workflow depth instead. [S30][S6]
- **Do not move money or write records autonomously.** ASKB publishes
  nothing; keep the same ceiling. [S24]
- **Do not make the UI look generic-chat.** The identity and grammar *are*
  the product, even for a small tool.
- **Do not verify with grep hooks.** Provenance and validators do the work;
  a text-grep hook is theater (and was a no-op — see D6 in docs/redesign.md).

## 4. Open questions (decisions the owner should make)

1. Is the product **chat-first** (like the desktop app) or **TUI-first**
   (an actual terminal shell)? The research suggests both can share one
   command grammar; pick which is the primary surface.
2. Do we want an **amber-on-black TerminalQ identity**, or keep the host
   app's theme and only carry the language/density?
3. How far do **alerts/scheduling** go — one-shot briefs, or persistent
   triggers with a daemon? (TerminalQ is stdio MCP; triggers need cron or a
   CLI daemon.)
4. Is **private-context Q&A** (notes/files) in scope for v2, or post-v2?
5. Do we publish **any accuracy numbers** for our own summaries? If yes, we
   need a fixture-backed validator harness (see `tests/`).

## 5. Traceability

| Research finding | Design move | Where |
|---|---|---|
| Grammar + mnemonics [S1][S7] | 9 intent tools + command palette + prompts | redesign §3.5; this file §1, §2 |
| Panel context [S7][S10] | active context object | this file §2.2 |
| Provenance/attribution [S16][S20] | envelope, showcase query, citations | redesign §3.6; this file §2.4–2.5 |
| Validators [S24] | number validator + confidence/warnings | this file §2.6, §5 |
| Embed in workflow [S18][S19] | workflows as prompts; reports with sections | redesign §3.5, §3.6 |
| Private context [S20] | local store, notes search, scoped context | redesign §3.2; this file §2.8 |
| Narrow tools/metadata [S23] | catalog resource + descriptions invariants | redesign §3.3, §3.5 |
| Low autonomy [S24] | read-only tools, ingest CLI only writes | redesign §3.8 |
| Fail loud [TQ-012/TQ-019] | no example fallback; warnings[] | redesign §2.6 |
| Identity [S12][S13] | amber-on-dark theme, dense tables | this file §2.10 |

## 6. The one-sentence takeaway

**Bloomberg is special because it gave professionals a language, a network,
a corpus and a trust contract — then embedded AI inside that trust contract.
TerminalQ should copy the contract, not the data: own the user's private
context, speak a small language, cite every number, and stay honest about
what it knows.**
