# 01 — Origin and Business Model

How the Bloomberg Terminal started, what it grew into, and how it makes money.
Sources: S1, S2, S3, S4, S12, S28, S29.

## In one paragraph

Michael Bloomberg was fired from Salomon Brothers in 1981 with a $10 million
equity payout and a thesis: Wall Street would pay a premium for high-quality
business information delivered instantly, with analytics attached. With
Thomas Secunda, Duncan MacMillan and Charles Zegar he founded Innovative
Market Systems (IMS), built a terminal for bond data and bond math, and
launched it as **Market Master** in December 1982 with Merrill Lynch as the
first customer ($30 million for 30% and a five-year exclusivity). The company
became Bloomberg L.P., added news (1990), colour screens and a trackball
keyboard (1990–91), opened its software to customer PCs (Open Bloomberg,
1995), stopped leasing dedicated boxes (2000), and is now a ~$15B-revenue
company whose Professional Services division (the Terminal) is ~85%+ of
revenue, with 325,000+ subscribers. [S1][S3][S2][S28]

## Timeline

| Year | Event | Source |
|---|---|---|
| 1981 | Bloomberg fired from Salomon; $10M payout; founds Innovative Market Systems (IMS) with Secunda, MacMillan, Zegar | S1, S3 |
| 1982 (Dec) | Market Master / Bloomberg Terminal launches. First 22 terminals to Merrill Lynch; initially US government bond prices + bond calculation tools | S1, S3 |
| 1982 | Merrill Lynch invests $30M for 30% and a 5-year exclusive | S1, S3 |
| 1984 | Merrill waives the exclusivity restriction | S1, S3 |
| 1986 | Company renamed Bloomberg L.P. | S28 |
| 1990 | Bloomberg News launched (Matthew Winkler, ~a dozen reporters); keyboard gains trackball and voice chat | S3, S1 |
| 1991 | First colour edition of the Terminal | S1 |
| 1992 | Keyboard gains built-in speaker, phone/headphone/mic jacks ("squawk") | S3 |
| 1995 | "Open Bloomberg" software for customer PCs | S3 |
| 2000 | Stops leasing dedicated terminal hardware | S3 |
| 2001 | Bloomberg steps back to run for NYC mayor; returns later (2014/15) | S1, S28 |
| 2009 | Bloomberg begins applying AI/ML in finance domain (company's own start date for AI) | S5, S16 |
| 2012 | **Bloomberg NEXT**: multi-year, ~$100M redesign to improve discoverability and usability of the Core Terminal | S1 |
| 2012 | Terminal revenue overtakes Thomson Reuters for the first time | S1 |
| 2016 | Bloomberg holds ~33% of financial data market share; Thomson Reuters ~23% | S29 |
| 2021 | FIGI approved as US national standard; 2022 LEI Common Data Format issued | S1 |
| 2024 | Bloomberg L.P. revenue ~$15B | S2 |
| 2025–2026 | AI product wave: news/document AI, PORT commentary, ASKB, Enterprise MCP, BQuant Assistant | S16–S23 |

## Business model

- **Per-user, per-year lease.** Long contracts (two-year cycles; originally
  based on number of displays connected). [S1]
- **Price:** ~$1,600/month in 1999 (~$19.2k/yr); roughly $24k–$27k/yr per user
  cited in 2022 material; "starts at $30,000 per user per year" on Wikipedia;
  IEEE Spectrum (2026) says "upwards of $32,000" per year. A single seat is
  commonly quoted near **$30k/yr**. [S3][S1]
- **Revenue concentration:** Terminal sales are **>85% of Bloomberg L.P.
  revenue**; company revenue ~$15B in 2024. [S1][S2]
- **Add-ons and fees:** exchanges and news organizations can charge their own
  additional fees for real-time data delivered through the Terminal. [S1]
- **Scale:** 325,000 subscribers (2022, S1); current product page frames it as
  a network of **375,000 "influential decision makers"** (S4); Investopedia
  cites ~350,000 subscribers (S14).
- **Multi-display economics:** most setups run 2–6 displays; up to four
  independent panels per login. [S1][S7]

## Why customers pay

1. **One integrated surface** for data, analytics, news, chat and execution —
   replacing dozens of separate systems. [S3][S4]
2. **Data depth and breadth** across every asset class: quotes, fundamentals,
   filings, fixed-income analytics, FX, commodities, economic data, alternative
   data, and a security master. Bloomberg's own pages cite >100M securities
   and 50,000+ fields for its Data License/MCP layer [S23], 5M+ bonds, equities,
   commodities, currencies and funds [S8], 5,000+ news stories/day, 30,000+
   news sources, 400M documents in the research library [S18][S33].
3. **The network.** Instant Bloomberg connects the market; the product page
   calls IB the access to clients and counterparties "that no one else can".
   ASKB GA cites **~40 million IB chats per day**. [S4][S20]
4. **Workflow lock-in.** Excel add-ins, BLPAPI, BQL, BQuant and terminal
   functions are embedded in models and processes; training and muscle memory
   compound over years. [S1][S3]
5. **Status and trust.** The keyboard, the amber screen and the annual price
   are signals of seriousness on a trading floor; the audit trail and
   compliance posture matter to regulated firms. [S12][S13][S24]

## The origin lesson

Market Master did not win because it had more data than Reuters or Dow Jones —
it won because it **bundled data with calculation** (bond pricing math) into a
single terminal for a workflow that was previously manual spreadsheets + phone
calls + printed price sheets. The first customer was not the mass market; it
was a single investment bank, and the product was a tool for a specific job.
[S3]

The parallel for TerminalQ: the value is not "more APIs" but **the workflow +
the calculation + the memory of the user's context** in one place.
