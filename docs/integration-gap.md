# Research tools and data sources

This comparison uses the [TerminalQ Claude plugin, v0.5.0](https://github.com/fakoli/terminalq-legacy/blob/841c50c/README.md#mcp-tools)
as a feature inventory. The standalone application has its own implementation.
The old 32 MCP names, 27 slash commands and six workflows are not an API
offered by the new server. The table below groups all 32 tools by user task.
Provider notes were checked on 30 December 2026.

## What you can use now

| Question | Where to start | Who can see the result |
| --- | --- | --- |
| How has a stock or ETF moved? | In a live room, choose **Chart**, a symbol and a period. Switch between candles and the closing price line. Move through dates with the arrow keys. | Only the owner who opened the chart. The provider receives the symbol and period. |
| Can the desk compare two dates? | Enable **Internet**, permit the market site and save **Price history** for the chosen bot. Ask for one ticker and a supported period. | The answer is a room message, subject to the reader's history grant. It does not use the owner's chart. |
| What is the latest quoted price? | Grant **Market quotes** separately. Check the source and timestamp before using the answer. | The room can read a posted answer. Quotes can be delayed. |
| Why did a briefing change? | In Night Wire, open the dissent, evidence and previous briefing. Review the mandate and the ledger. | Night Wire is private to the owner. Synthetic briefings use examples. |
| What can a bot read? | Check **Internet**, the site rules, **Tools & skills**, **Plugins & MCP** and the saved settings. | The owner manages the bot. Granting a tool does not give a person access to a room or private service. |

A candle covers one available daily session. Its body spans the opening and
closing prices. The wick spans the low and high. The line connects closing
prices. Look at the selected date, currency, volume and omissions. The latest
session can be incomplete. A change in price excludes dividends and is not
a total investment return.

## Catalog and runtime

The [built-in catalog](../crates/terminalq-api/src/bot_extensions_store.rs)
lists nine tools. Six starter skills and four plugin bundles group instructions
and capabilities. The bundles cover macro research, public web research,
quantitative work and SEC filings. A disabled MCP template demonstrates
configuration. A configured server still needs approval and successful
discovery before its tools can be used.

- The [live bot executor](../crates/terminalq-api/src/bot_tools_live.rs)
  handles `market_quotes`, `market_history`, `fred_macro`, `sec_edgar`,
  `web_search`, `web_fetch` and `deterministic_calculate`. Specific tools
  and site permissions constrain each request. The web search path uses
  DuckDuckGo and Wikipedia. The historical and quote paths use Yahoo Finance.
- `document_retrieve` and `portfolio_inspect` describe scoped capabilities.
  They do not give the general live chat planner unrestricted file or
  portfolio access. Import holdings locally only when intended.
- The [live ingestion crate](../crates/terminalq-live/) separately supports
  portfolio imports, provider records and conflict handling. An installed
  adapter, a saved bot setting and a successful retrieval are different
  states. Check `GET /api/v1/live/providers/status` for ingestion readiness.
  An unconfigured ingestion provider can coexist with a working bot lookup.
- Synthetic mode exercises the application without external market, web,
  model or MCP calls. A public web result is not a structured data feed.

## Comparison with the former plugin

Names omit the old `terminalq_` prefix. “Partial” indicates a narrower
workflow or a different output. “Missing” means no equivalent built-in
workflow for this task.

| Former tools | Standalone coverage | Remaining work |
| --- | --- | --- |
| `get_quote`, `get_quotes_batch` | Partial. Market quotes in chat. | Document source entitlements, latency and per-symbol batch errors before promising real-time coverage. |
| `get_historical`, `chart_price` | Daily open, high, low, close and volume, candles, line and bot history. | Weekly and monthly intervals, longer windows and corporate-action treatment. |
| `get_dividends` | Missing. | Dividend dates, cash amounts and split adjustments. |
| `get_economic_calendar` | Missing. | Date releases in the user's time zone and distinguish actuals from estimates. |
| `get_portfolio`, `get_portfolio_live`, `get_watchlist`, `get_allocation` | Partial. Local import, portfolio weights, watchlists, mandates and drift. | A reconciled current book with per-position profit and loss, coverage and update timestamps. |
| `get_rsu_schedule`, `get_risk_metrics` | Partial. Concentration and cap checks. | Vesting schedules and risk statistics based on a suitable return series. |
| `get_company_profile`, `get_news`, `get_earnings`, `get_analyst_ratings` | Partial. Public page search and reading. | Structured issuer metadata, licensed headlines, earnings dates, consensus and recommendation history. |
| `get_filings`, `get_financials` | Partial. SEC ticker lookup and filing submissions. | Configure a real requester identity, normalize statement facts and cite the exact period, units and accession. |
| `get_technicals`, `screen_stocks` | Missing. Daily prices alone do not supply these. | Indicator definitions, a licensed stock universe and dated membership. |
| `web_search` | Search and page reading with site controls. | Brave Search is not wired into this path. |
| `chart_comparison`, `chart_allocation`, `chart_yield_curve`, `chart_sector_heatmap` | Missing. A table of weights and individual series are available. | Normalize comparisons to a shared starting session, then add portfolio, rates and sector views with coverage labels. |
| `get_economic_indicator`, `get_macro_dashboard` | Partial. FRED series lookups. | A dated panel with original units, revisions and release cadence. |
| `get_forex` | Partial. Import-time conversion records preserve original values. | A general exchange-rate lookup with date and source. |
| `get_crypto`, `get_crypto_batch` | Missing. | A dedicated source with asset identifiers and redistribution terms. |
| `get_audit_log`, `get_usage_stats` | Partial. Evidence, tool outcomes, cost controls and diagnostics. | A member-safe usage report and provider budget history. |

The old `/company-research` and `/earnings-preview` depended on fundamentals
and earnings data. `/market-overview` and `/economic-outlook` need broader
market and release coverage. `/portfolio-health` and `/trade-research` need
reconciled positions, prices and risk history. Night Wire can organize the
discussion and preserve dissent. It does not reproduce those six workflows
or execute trades.

## Which feeds to add first

Free access does not imply permission to display data to paying customers.
Confirm caching, derived use, display, retention and redistribution for each
dataset before connecting it to a shared commercial room.

| Priority | Source and access | What it would add |
| --- | --- | --- |
| 1 | [SEC submissions and XBRL facts](https://www.sec.gov/search-filings/edgar-application-programming-interfaces) with [declared identity and fair access limits](https://www.sec.gov/search-filings/edgar-search-assistance/accessing-edgar-data) | Company statements linked to original filings. Replace the example contact before live use and enforce the aggregate rate limit. |
| 2 | [US Treasury daily XML](https://home.treasury.gov/treasury-daily-interest-rate-xml-feed) and [BLS public data](https://www.bls.gov/developers/api_FAQs.htm) with up to 25 unregistered BLS queries a day | A dated yield curve, inflation and employment series. Record missing tenors and revisions explicitly. |
| 3 | [Frankfurter](https://frankfurter.dev/) offers keyless reference rates. [World Bank indicators](https://datahelpdesk.worldbank.org/knowledgebase/articles/889392-about-the-indicators-api-documentation) have [dataset-specific licenses](https://datacatalog.worldbank.org/public-licenses). [EIA](https://www.eia.gov/opendata/) provides a free registered API. | Historical exchange rates, economic context across countries and energy data. Reference rates can differ from tradable quotes. |
| 4 | Evaluate commercial equity feeds before expanding quotes and charts. [Yahoo Finance](https://help.yahoo.com/kb/SLN2352.html) prohibits redistribution. [Finnhub](https://www.finnhub.io/pricing) and [Twelve Data](https://twelvedata.com/pricing) distinguish personal plans. [Alpha Vantage](https://www.alphavantage.co/support/api-key/) offers a limited free tier subject to [its terms](https://www.alphavantage.co/terms_of_service/). | Price and dividend history, licensed corporate events, market comparisons, news and analyst data. Confirm exchange coverage and delays for the target audience. |
| 5 | Revisit [CoinGecko](https://www.coingecko.com/en/api/pricing) and [Brave Search](https://api-dashboard.search.brave.com/documentation/pricing) when those data gaps matter. | Digital assets and another search provider. Verify attribution, permitted use and billing before enabling either. |

Review [FRED terms](https://fred.stlouisfed.org/docs/api/terms_of_use.html)
and each series’ source, including for the graph CSV path. See the
[distribution checklist](licensing.md) and [live verification policy](live-verification.md).
A data agreement and an operator's authorization to run a test serve different purposes.
