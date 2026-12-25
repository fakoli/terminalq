# 04 — AI History and Systems at Bloomberg

What Bloomberg has actually built with AI, in order. Sources: S5, S6, S16–S25,
S26, S27, S32, S33, S35.

## Before the LLM era (2009–2022)

Bloomberg's own boilerplate says it has been building and using AI in finance
"since 2009 — machine learning (ML), natural language processing (NLP),
information retrieval (IR), time-series analysis, and generative models."
[S5][S16] The published record shows AI went in **narrowly, inside
rule-based systems**, long before chat models:

| Year | System | What it did | Source |
|---|---|---|---|
| 2008 | **BVAL** | Evaluated pricing service for fixed income/OTC derivatives; snapshot prices several times a day | S24 |
| Mar 2016 | **LQA** (Liquidity Cost Analysis) | Estimates liquidation cost/liquidity score for bonds: clusters comparable bonds, calibrates a parametric model; regulator-style liquidity buckets; default half bid-ask spread overridable by the fund manager | S24 |
| Apr 2016 | **Project Cyborg** | Automated earnings/trading stories written by rules-based templates and sent to the wire without a human approving each item; bylined in yellow to mark automation | S24 |
| 2016–2018 | **BAI** (Bloomberg Automated Intelligence) | Automated story triggers on insider buying, implied volatility, active bond trading; reported 16.7% preceded M&A announcements; Bloomberg's own paper suggested filtering to reduce excess publication | S24 |
| Jul 2021 | **Corporate emissions model** | Predicts GHG emissions for companies that do not disclose: only 2.27% of filers disclose; trained on 24,052 figures from 3,960 companies, applied to 619,703 records from 61,467 companies; waterfall of sources with trained model at the bottom | S24 |
| Apr 2022 | **EntSUM** | Research system for abstractive entity summarisation from news (research paper) | S24 |
| Oct 2023 / Apr 2024 | **IBVAL / IBVAL Front Office** | Intraday evaluated bond prices as fast as every 15 seconds; combination of ML and rules-based models; ingestion peak cited at 300,000 market-data ticks/second; expanded April 2024 | S24 |

Note the pattern: the trained "AI" part was often one component (ranking,
classification, clustering) inside a larger hand-built system — consistent
with the general observation that most of a mature ML system is ordinary
software. [S24]

## Research milestone: BloombergGPT (Mar 2023)

- **50 billion parameter** language model purpose-built for finance. [S25]
- Trained on a **363 billion token** financial dataset (Bloomberg's own
  sources) plus **345 billion tokens** of general-purpose data. [S25]
- Reported to outperform existing models on financial NLP tasks without
  losing general benchmark performance. [S25]
- Training details: **512 GPUs, 53 days**; the first run was abandoned before
  a second succeeded; Unigram tokenizer; training chronicles published in the
  paper. [S24][S25]
- It is a **research model**; the feature timeline that follows uses
  domain-trained models with Bloomberg Intelligence analysts in the loop
  rather than a public BloombergGPT endpoint. [S16][S24]

## The LLM and agent timeline (2024–2026)

| Date | Product / system | What it is | Source |
|---|---|---|---|
| **Jan 22, 2024** | **AI-Powered Earnings Call Summaries** | Summaries of earnings calls on the Terminal: guidance, capital allocation, hiring/labor, macro, new products, supply chain, consumer demand; ~400 Bloomberg Intelligence analysts helped train the models; each summary bullet jumps to the matching transcript excerpt; context links to `MODL`, `BDVD`, `SPLC`; initially Russell 1000 + top 1000 European companies | S16, S24 |
| **Jan 15, 2025** | **AI-Powered News Summaries** | Three AI-generated bullet points at the top of Bloomberg News articles; evaluated continuously by subject-matter experts | S32, S24, S26 |
| **Apr 7, 2025** | **AI-Powered Document Insights** | Ask questions in plain language inside company documents; evolution of earnings summaries, complements news summaries; 200M+ company documents, 5,000+ news stories/day, BI research; built with Bloomberg AI guardrail systems; BI analysts trained models | S17 |
| **2025 (beta; announced release end-2025)** | **Document Search & Analysis** | Natural-language Q&A across 400M+ documents, follow-up questions, structured comparative views across companies/time; links to IB chat with analysts and RMS Enterprise; beta users incl. Schroders, Bantleon, Bernstein, Mizuho, Groupama | S33 |
| **Sep 23, 2025** | **AI Portfolio Commentary (PORT Enterprise)** | Generates explanations of portfolio return drivers by combining attribution data with news; 750+ PORT Enterprise clients; MAC HPA attribution model | S19 |
| **Nov–Dec 2025** | **AI Summary for Company News** (`CN <GO>`) | Timestamped summary of recent company news grouped by analysis topics with attribution links; AI-Powered News Summaries extends to more news sources | S18 |
| **Feb 2026** | **ASKB (beta)** | Conversational AI interface for the Terminal: a coordinated network of Bloomberg AI agents across data, news, research, analytics; "grounded in Bloomberg's high-quality, trusted data with transparent attribution to original sources" | S6, S24, S35 |
| **Apr 16, 2026** | **ASKB roadmap** | Move from "data discovery" to "institutional intelligence": ASKB integrated with PORT, RMS Enterprise, alternative data (`ALTD`), expert networks (Third Bridge, 100k+ interview transcripts), ASKB Workflows (scheduled briefs, triggers), BQL formulas shareable, suggested questions inside Terminal functions, more asset classes, mobile, Apple Vision Pro | S22 |
| **Aug 18, 2026** | **ASKB mobile** | ASKB pinned in the Bloomberg Professional mobile tab bar, thread continues from desktop to mobile | S35, S6 |
| **Sep 29, 2026** | **Bloomberg Enterprise MCP** | AI access layer for Data License Plus: 100M+ securities, 50,000+ fields (DL+ page: 30,000+); AI-ready metadata (meaning, calculation, qualifiers: currency, price type, as-of), semantic field discovery, entity resolution, narrow tool design (one security + one field discovery tool), reusable Workflow Skills (outliers, price-deviation review, sanctions exposure), entitlement validation on every request, per-call caps; Bloomberg hosts MCP, clients own agents; real-time and a Terminal-subscriber desktop path announced | S23, S5 |
| **Oct 15, 2026** | **ASKB generally available** | All subscribers; can query own **Instant Bloomberg chats** (~40M IB chats/day in the network; up to 3 months of a user's history, answers cite the source chat), **Worksheets/watchlists**, and **Bloomberg Drive** files; files persist across threads | S20, S21 |
| **Oct 28, 2026** | **BQuant Assistant** | Domain-grounded conversational coding agent inside BQuant: generates Python code, answers BQuant questions, helps query Bloomberg datasets via BQL; GA in BQuant Enterprise end of Oct 2026, limited beta in Desktop | S35, S5 |

Adjacent Bloomberg Industry products on the same pattern: **Bloomberg
Government AI Assistant** (Sep 17, 2024) lets users ask questions of a
federal bill (summaries, co-sponsors, effects) in an Innovation Studio beta.
[S27] Bloomberg Law launched generative AI features (Law Answers, Brief
Analyzer) in the same period (search-level evidence, not in source index).

## What the timeline shows

1. **Summarisation was the wedge.** Earnings calls (2024), then news (2025),
   then documents (2025) — each step added a bigger corpus and a more
   conversational query surface. [S16][S32][S17]
2. **The corpus is the product.** 200M → 400M documents; 30,000+ sources;
   5,000+ stories/day; 1,200 sell-side providers; BI analysts as trainers.
   [S17][S18][S33][S22]
3. **The workflow is the wrapper.** Every feature launches *inside* an
   existing Terminal function (`CN`, earnings transcript, `DS`, `PORT`) or as
   an additive layer (`ASKB`) — not as a standalone chatbot. [S16][S18][S19]
4. **Private context arrived last and is the differentiator.** 2026's ASKB
   GA brings the user's own chats, lists and files into the answer. [S20]
5. **The plumbing went open.** Enterprise MCP exposes licensed data to
   third-party agents with metadata, skills and entitlements — the same data
   strategy, new protocol. [S23]
6. **The autonomy ceiling is deliberately low.** ASKB retrieves, reasons and
   answers; it does not publish, trade, or change records. The 2016 wire
   automation was rule-based, pre-approved by story type, and *still* runs
   that way; the "agentic" label in 2026 describes research workflows, not
   autonomous action. [S24][S22][S23]
