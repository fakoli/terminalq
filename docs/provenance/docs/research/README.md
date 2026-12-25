# Bloomberg Terminal Research

Research for the TerminalQ ground-up redesign. Goal: understand what the
Bloomberg Terminal *is*, what it does, why it is special, what its design
language is, and how it has absorbed AI — then translate that into design
decisions for TerminalQ.

**Researched:** 2026-12-22 (all URLs checked this day)

## How this was gathered

- Primary sources where reachable: Bloomberg product pages
  (`professional.bloomberg.com`), Bloomberg's student getting-started guide
  (PDF), PR Newswire syndications of Bloomberg press releases, and the arXiv
  paper for BloombergGPT.
- `bloomberg.com` editorial/company pages returned HTTP 403 to automated
  fetch; facts from those are taken from syndications, library guides, and
  secondary reporting, and are marked as such.
- One long-form secondary source — Bursera Consulting's *How Bloomberg Used AI*
  (4 parts) — is used for the 2016–2026 AI system timeline because it cites
  first-party announcements and papers system by system. It is treated as
  secondary and its claims are labelled.
- Function mnemonics were cross-checked against Bloomberg's getting-started
  guide, university library guides, and dated press releases (e.g.
  `{MODL<GO>}`, `{BDVD<GO>}`, `{SPLC<GO>}`, `{PORT<GO>}`, `{ALTD<GO>}`).

## Source index

| Key | Source | URL |
|---|---|---|
| S1 | Wikipedia — Bloomberg Terminal | https://en.wikipedia.org/wiki/Bloomberg_Terminal |
| S2 | Wikipedia — Bloomberg L.P. | https://en.wikipedia.org/wiki/Bloomberg_L.P. |
| S3 | IEEE Spectrum — "A Brief History of the Bloomberg Terminal" (Allison Marsh) | https://spectrum.ieee.org/bloomberg-terminal |
| S4 | Bloomberg Professional — Terminal product page | https://professional.bloomberg.com/products/bloomberg-terminal/ |
| S5 | Bloomberg Professional — Bloomberg AI | https://professional.bloomberg.com/products/bloomberg-terminal/ai/ |
| S6 | Bloomberg Professional — ASKB product page | https://professional.bloomberg.com/products/bloomberg-terminal/ai/askb/ |
| S7 | Bloomberg — Getting started on the Bloomberg Terminal (student guide, PDF) | https://data.bloomberglp.com/professional/sites/10/Getting-Started-Guide-for-Students-English.pdf |
| S8 | Cornell University Library — The Keyboard | https://guides.library.cornell.edu/bloomberg_intro/keyboard |
| S9 | University of Tampa Library — Bloomberg Keyboard | https://utopia.ut.edu/bloomberg/keyboard |
| S10 | Yale University Library — Getting Started: Basics | https://guides.library.yale.edu/Bloomberg/Bloomberg_Basics |
| S11 | IDSA IDEA 2004 — Bloomberg Terminal (Antenna Design) | https://www.idsa.org/awards-recognition/idea/idea-gallery/bloomberg-terminal/ |
| S12 | UX Magazine — "The Impossible Bloomberg Makeover" (Dominique Leca, 2010) | https://uxmag.com/articles/the-impossible-bloomberg-makeover |
| S13 | Ted Merz — "Amber on Black" (2021) | https://ted-merz.com/2021/06/26/amber-on-black/ |
| S14 | Investopedia — How to Use the Bloomberg Terminal | https://www.investopedia.com/articles/active-trading/121114/bloomberg-terminal-step-step.asp |
| S16 | PR Newswire — Bloomberg Launches AI-Powered Earnings Call Summaries (2024-01-22) | https://www.prnewswire.com/news-releases/bloomberg-launches-ai-powered-earnings-call-summaries-302040670.html |
| S17 | PR Newswire (Yahoo Finance syndication) — Gen AI Document Insights (2025-04-07) | https://finance.yahoo.com/news/bloomberg-accelerates-financial-analysis-gen-100000250.html |
| S18 | InPublishing — Investors harness Bloomberg's expanded AI tools (2025-12-02) | https://www.inpublishing.co.uk/articles/investors-harness-bloombergs-expanded-ai-tools-to-discover-and-summarize-news-26052 |
| S19 | PR Newswire — AI Portfolio Commentary in PORT Enterprise (2025-09-23) | https://www.prnewswire.com/news-releases/bloomberg-advances-portfolio-analytics-with-launch-of-ai-portfolio-commentary-in-port-enterprise-302563062.html |
| S20 | PR Newswire (EQS syndication) — The Next Evolution of ASKB / GA (2026-10-15) | https://www.eqs-news.com/news/corporate/the-next-evolution-of-askb-your-insights-bloombergs-intelligence-one-conversation/234842da-ffb3-4ebc-8cf0-1ac8ae2ce989_en |
| S21 | InPublishing — Bloomberg announces next step in ASKB's evolution (2026-10) | https://www.inpublishing.co.uk/articles/bloomberg-announces-next-step-in-askbs-evolution-27042 |
| S22 | AI Magazine — How Bloomberg is Using Agentic AI for Complex Workflows (ASKB roadmap, Apr 2026) | https://aimagazine.com/news/how-bloomberg-is-using-agentic-ai-for-complex-workflows |
| S23 | OrchestriAI — Bloomberg Enterprise MCP (launch reported 2026-09-29) | https://www.orchestriai.com/blog/bloomberg-enterprise-mcp-finance-data-agents |
| S24 | Bursera Consulting — How Bloomberg Used AI (parts 1–4, 2026) | https://burseraconsulting.com/how-bloomberg-used-ai/part-1.html |
| S25 | arXiv 2303.17564 — BloombergGPT (2023-03-30) | https://arxiv.org/abs/2303.17564 |
| S26 | Talking Biz News — Bloomberg's rocky start with AI summaries (2025-03-29) | https://talkingbiznews.com/media-news/bloomberg-has-a-rocky-start-with-ai-summaries/ |
| S27 | Bloomberg Government — AI Assistant launch (2024-09-17) | https://about.bgov.com/insights/company-news/bloomberg-government-launches-new-ai-tool-with-innovation-studio-approach-to-development/ |
| S28 | Union College LibGuide — Bloomberg: History | https://libguides.union.edu/bloombergterminal/history |
| S29 | The Trade News — Bloomberg holds market share as terminal users decline (2016) | https://www.thetradenews.com/bloomberg-holds-market-share-as-terminal-users-decline/ |
| S30 | Godel Terminal — Bloomberg functions cheat sheet (Nov 2026, secondary) | https://godeldiscount.com/blog/bloomberg-terminal-functions |
| S31 | Bloomberg Intelligence — Agentic AI 2026 Outlook (2026-04-29, PDF) | https://assets.bbhub.io/professional/sites/41/Bloomberg-Intelligence-Agentic-AI-Deep-Dive.pdf |
| S32 | e-forex — Bloomberg launches AI-powered news summaries | https://e-forex.net/bloomberg-launches-ai-powered-news-summaries/ |
| S33 | InPublishing — Document Search & Analysis preview | https://www.inpublishing.co.uk/articles/bloomberg-launches-new-solution-25482 |
| S34 | PR Newswire — GLG provides expert insights on ASKB | https://www.prnewswire.com/apac/news-releases/glg-provides-expert-insights-on-bloombergs-askb-302771900.html |
| S35 | LinkedIn / Bloomberg Professional product posts (dates computed from LinkedIn activity IDs) | Bloomberg Professional Service, Kevin Sheekey, Rosie Piñeiro posts |
| S36 | Bloomberg Stories — "How Bloomberg Terminal UX designers conceal complexity" (headline + LinkedIn summary; page 403 to fetch) | https://www.bloomberg.com/company/stories/how-bloomberg-terminal-ux-designers-conceal-complexity/ |
| S37 | Bloomberg Stories — "Designing the Terminal for Color Accessibility" (headline + snippet; page 403 to fetch) | https://www.bloomberg.com/company/stories/designing-the-terminal-for-color-accessibility/ |

## Files

| File | What it covers |
|---|---|
| [01-origin-and-business-model.md](01-origin-and-business-model.md) | Origin story, growth timeline, pricing, contracts, revenue mix, scale |
| [02-product-anatomy.md](02-product-anatomy.md) | What is actually on the screen: panels, keyboard, command grammar, function catalog, data, news, messaging, analytics, execution, research, APIs, mobile |
| [03-design-language.md](03-design-language.md) | Visual identity, colour semantics, density, interaction grammar, hardware, design philosophy, critiques and accessibility |
| [04-ai-history-and-systems.md](04-ai-history-and-systems.md) | AI before LLMs (2009–2022), the LLM/agent timeline (2023–2026), and deep dives on 11+ systems |
| [05-ai-design-patterns-and-critique.md](05-ai-design-patterns-and-critique.md) | How Bloomberg designs AI features, what it validates, what critics say, open questions |
| [06-why-it-is-special-and-competition.md](06-why-it-is-special-and-competition.md) | The moat layer by layer; competitor map; how AI-native challengers compare |
| [07-implications-for-terminalq.md](07-implications-for-terminalq.md) | Design principles and feature ideas for TerminalQ from the research |

## Ten findings that matter most for the redesign

1. **The Terminal is a language, not a UI.** Its core grammar is
   `TICKER <MARKET SECTOR> FUNCTION <GO>` (`IBM US <EQUITY> DES <GO>`); function
   mnemonics (DES, FA, HP, WIRP, PORT…), sector keys and `<GO>` form a
   typeable, memorizable instruction set. Autocomplete makes the whole system
   discoverable from the command line. [S1][S7]
2. **The coloured keyboard is the design system.** Red = stop/cancel/logoff,
   green = action (`<GO>`, Help, Menu), yellow = market sector (F2–F12),
   blue = Panel. The colours encode the verbs of the workflow. [S8][S9][S14]
3. **Panels are persistent context.** Up to four independent panels, each
   with its own loaded security and command line; typically two to six
   monitors. Launchpad turns panels into always-on dashboards. [S1][S7][S10]
4. **Information density is a feature, and so is identity.** Amber-on-black
   dates to 1980s monochrome monitors, became the brand ("you can see a
   Bloomberg from a mile away"), and competitors copied the dark screen.
   [S13][S12]
5. **The moat is the network, not the data.** Instant Bloomberg carries ~40
   million chats a day, and 375,000 decision makers are on the network; the
   IM graph is cited as the stickiest part of the product. [S4][S20]
6. **AI has been in the Terminal for over a decade** — since 2009 in
   Bloomberg's own framing: evaluated bond pricing (BVAL/IBVAL), liquidity
   models (LQA), automated earnings wire stories (Project Cyborg), emissions
   estimation, and entity summarisation. [S5][S24]
7. **The AI era began with summarisation, then document Q&A, then agents.**
   Earnings Call Summaries (Jan 2024) → News Summaries (Jan 2025) → Document
   Insights (Apr 2025) → Document Search & Analysis (2025) → AI Portfolio
   Commentary (Sep 2025) → ASKB (beta Feb 2026, GA Oct 15 2026) → Enterprise
   MCP (Sep 29 2026) → BQuant Assistant (Oct 28 2026). [S16][S17][S18][S19][S20][S22][S23]
8. **Bloomberg's AI design pattern is "grounded, attributed, non-autonomous".**
   Answers cite original sources with click-through to the transcript/document;
   pages show the BQL behind an analysis; validators post-process answers to
   check numbers came from attributed sources; ASKB "publishes nothing" — it
   hands the answer back to the human. [S6][S16][S24][S20]
9. **Private context is the new differentiator.** ASKB GA (Oct 2026) lets a
   user query their own IB chats (3 months of history, cited back to the
   source chat), Worksheets, watchlists, and Bloomberg Drive files alongside
   market data. [S20]
10. **Bloomberg is shipping open-standard plumbing, not just chat.** Enterprise
    MCP (Sep 2026) exposes Data License Plus via MCP with AI-ready metadata,
    field semantics, entity resolution, entitlement checks and reusable
    "Workflow Skills"; Bloomberg leads the MCP Financial Services Interest
    Group and sits on the Agentic AI Foundation board/technical committee.
    [S5][S23]

## Caveats

- Some numbers differ by source and date (price $24k–$32k/yr; subscribers
  325k in 2022 vs 375k "decision makers" on the current product page; field
  counts 50,000+ vs 30,000+ between two Bloomberg pages). Differences are
  noted where they appear.
- No independent accuracy benchmarks exist for ASKB as of Oct 2026; the
  critique section records that gap rather than repeating vendor claims.
- All research is public-source; we have not used a Terminal account.
