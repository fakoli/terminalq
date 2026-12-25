# 06 — Why It Is Special, and the Competition

What actually makes the Bloomberg Terminal defensible, and who is trying to
change that. Sources: S1, S2, S3, S4, S5, S12, S13, S18, S20, S23, S24, S29,
S30, S31, S33, S34.

## The moat, layer by layer

### 1. Data depth and the corpus
- **Breadth with history:** quotes, fundamentals, filings, 20+ years of
  history; >100M securities / 50,000+ fields at the Data License layer
  (Bloomberg's DL+ page cites 30,000+ fields for the Enterprise MCP section —
  the two figures come from different pages). [S23][S7]
- **Depth in fixed income** is the historical core: evaluated pricing
  (BVAL, 2008; IBVAL 15-second pricing in 2023–24), yield/spread analytics
  (`YAS`, `GC`, `DDIS`), dealer quotes (`ALLQ`), WIRP rate probabilities.
  [S24][S30]
- **Proprietary content competitors cannot license elsewhere:** Bloomberg
  News (5,000+ stories/day), Bloomberg Intelligence research (350+ analysts),
  400M documents, 30,000+ news sources, 1,200 sell-side providers,
  alternative data (Second Measure) and expert networks (Third Bridge,
  GLG). [S18][S33][S22][S5]
- **Metadata & entity resolution** — field definitions, qualifiers and
  instrument relationships are themselves a dataset; Enterprise MCP exposes
  them because raw values without meaning are unusable to agents. [S23]

### 2. The network (Instant Bloomberg)
- **~40 million IB chats a day**; **375,000 decision makers** on the network
  per the product page. [S4][S20]
- Instant messaging, not data or news, has long been argued to be the
  biggest driver of Bloomberg's dominance — the chat graph is where the
  market actually coordinates. [AFR 2015 headline via search; S20 confirms
  scale]
- ASKB GA makes the *user's own* chat history (3 months, cited) queryable —
  the network becomes an AI input. [S20]
- Competitors have targeted this specifically: Symphony (bank-backed
  messaging), Money.Net and others try to peel chat/data off the terminal.
  [Search-level evidence; Fast Company/industry coverage]

### 3. The interface and muscle memory
- One grammar (`TICKER SECTOR FUNCTION <GO>`), a keyboard where keys are
  colour-coded verbs, autocomplete over the whole system, and a function
  mnemonic culture (`DES`, `FA`, `HP`, `WIRP`, `PORT`) taught in universities
  and learned on trading floors. [S1][S7][S30]
- Switching costs are personal: a trader who has typed `WIRP <GO>` for 15
  years is faster on Bloomberg than anywhere else. The 2010 critique's
  accused "status symbol" behaviour is also real competence. [S12][S13]
- 2012's Bloomberg NEXT spent ~$100M improving discoverability/usability
  **without** changing the core language. [S1]

### 4. Embedded workflow and switching costs
- Data flows into Excel add-ins, BLPAPI, BQL, BQuant, PORT, RMS, EMSX —
  models and compliance processes are built on it. [S1][S23][S19]
- Two-year lease cycles, per-seat pricing, and fees that firms pass through;
  >85% of company revenue. [S1][S2]
- Trading workflow: pre- and post-trade analytics, order management and
  execution are in the same surface as the data. [S4]

### 5. Trust, governance and brand
- 40+ years of serving regulated institutions; audit trails for IM; a
  security master and evaluated pricing regulators have accepted
  (BVAL used in regulatory/valuation contexts; FIGI approved as a US
  standard). [S1][S24]
- Attribution and permissions in the AI layer (source citations, ASKB Drive
  permissions, Enterprise MCP entitlement checks) extend the trust brand into
  AI. [S20][S23]
- Recognizable amber-on-black; "see a Bloomberg from a mile away"; the
  keyboard as status symbol. [S12][S13]

### 6. Pricing power and the business model
- A single seat is commonly ~$30k/yr (sources range $24k–$32k+ depending on
  year); customers are professionals whose output justifies it. [S1][S3]
- Revenue is concentrated in the Terminal and has been resilient to
  challengers. [S1][S2]
- The AI features are *tiered* (PORT Enterprise, Data License, Terminal
  subscription), designed to defend the seat price, not undercut it. [S19][S23]

## Competitor map

| Category | Players | Their angle | Where they beat Bloomberg | Where they lose |
|---|---|---|---|---|
| Full terminals | **LSEG Workspace** (Refinitiv/Eikon), FactSet, S&P Capital IQ, Morningstar Direct | Broad data + own terminals; LSEG ~23% share in 2016 vs Bloomberg ~33% | Cheaper, bundled with LSEG exchange/data business, strong in some asset classes | Network/IM, breadth of fixed-income analytics, brand, integrated execution |
| Chat / collaboration | Symphony, Money.Net | Bank-owned secure messaging | Price, bank control/security | Network liquidity (only valuable if everyone is on it) |
| Prosumer charting / screeners | TradingView, Koyfin, YCharts, Seeking Alpha, TIKR | Cheap/no-seat, user-friendly web UI, charting | Accessibility, price, modern web UX | Data depth, filings/economics/credit, institutional workflows |
| AI research | AlphaSense, general-purpose LLM agents, Perplexity/ChatGPT finance | Semantic search over filings/transcripts, summarisation | Fleetness, breadth of models, price | Entitled real-time data, defined identifiers/fields, provenance, permissions, auditability |
| Bloomberg-style clones | Godel Terminal ($996/yr; same mnemonics, browser, EQ instead of Equity) | Copy the command grammar and core equity/options workflows | Price (30× cheaper), modern UX | Fixed income depth, dealer network, messaging network, data licensing, function library size (its own comparison concedes these) [S30] |

## Industry context: what AI is doing to terminal economics

- Bloomberg Intelligence's *Agentic AI 2026 Outlook* frames 2026 as a
  transition year: AI agents embedded across enterprise workflows; pricing
  shifts from seat-based subscriptions toward usage-/outcome-based models;
  SaaS moats built on UI lock-in are under structural pressure; front-office
  adoption is fastest; app-software faces a $700B disruption with ~39%
  ($280B) of interface-heavy app spending at risk. [S31]
- Translated to the terminal market: a natural-language agent can replace
  *navigation effort* (the keyboard), but not the *data rights*, *context*,
  *permissions*, *verified numbers*, or *the network*. That is exactly what
  Bloomberg's 2025–2026 product choices target: ASKB grounds in the corpus
  and cites; Enterprise MCP sells governed data into other agents; workflow
  skills/Workflows turn analyst processes into reusable assets.
- The threat is not that ChatGPT "becomes Bloomberg"; it is that the seat
  becomes less necessary if an agent can answer from entitled data in a
  firm's own stack. Bloomberg's counter is to make its data the *context
  layer* for agents (Enterprise MCP, ASKB) and to keep private context inside
  the Terminal (ASKB Drive, IB chats, Worksheets).

## What "special" reduces to

1. **Owns the corpus** (data + documents + research + derived analytics) and
   the **metadata** that makes it usable.
2. **Owns the network** (IB) — a two-sided market of professionals.
3. **Owns the language** (function grammar/keyboard) that users have
   internalized.
4. **Owns the trust** (brand, compliance, entitlements, attribution).
5. **Owns the workflow** (Excel/quants/execution) and prices it per seat.

AI so far has strengthened layers 1 and 4 and added a natural-language layer
over layer 3; it has not replaced 2 or 5. That is the lesson for a from-scratch
terminal: **a competitor cannot win by having more tools or prettier screens —
it wins by owning a corpus, a context, a language and a trust contract for a
specific user.**

## What this means for TerminalQ

We cannot out-data or out-network Bloomberg. We can pick a different corpus
and a different network:

- **Corpus:** the user's own portfolio, watchlist, notes, RSU schedule,
  research files + a small curated set of free-tier market sources
  (Finnhub, FRED, SEC EDGAR, yfinance/Polygon, CoinGecko, Brave) with
  provenance.
- **Context:** `~/.terminalq` local store + agent memory. This is the
  "ASKB Drive + IB chats" analog at personal scale.
- **Language:** a small, memorable command vocabulary and intent-shaped MCP
  tools (the `DES`/`FA`/`HP` analog for portfolio intelligence), not 32
  endpoint wrappers.
- **Trust contract:** every number sourced, timestamped, reproducible; no
  fake freshness; explicit failure states; read-only by default.
- **Wedge workflows:** portfolio health + drift vs targets, company research
  with citations, earnings preview, market brief — the workflows where a
  prosumer or small advisory actually makes decisions.

Competitors in that wedge are Koyfin/TradingView (screens, no provenance,
no private context) and general LLM chat (fluent, weak on your data and
citations). The design bet: **be the private, sourced, reproducible portfolio
analyst**, not a cheap Bloomberg.
