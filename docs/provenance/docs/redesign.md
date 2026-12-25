# TerminalQ v2 — Architecture Redesign

Status: **Draft for decision** · 2026-12-22 · Supersedes the architecture section of `CLAUDE.md`

> **Thesis.** Today TerminalQ is 32 thin wrappers around market-data APIs, with the
> intelligence living in prompt prose (skills + commands) and the durability living
> in hand-rolled parsers and shell hooks. The redesign inverts that: a **domain core**
> owns the data and math, a **provider registry** owns the network with schema
> contracts attached, and a **small intent-shaped MCP surface** exposes deep tools.
> The model's job shrinks to interpretation and prose.

---

## 1. Why redesign — what the live review showed

The code works when everything is shaped exactly as the author assumed. Every
defect found in the live review (`tickets/TQ-001` … `TQ-022`) traces to one of
four structural causes, not to a lack of care:

| Root cause | What it produced | Tickets |
|---|---|---|
| **No domain model** — holdings live as markdown tables parsed by regex in three places | multi-table header-as-data, required-column spelling bug, RSU separator-as-row, stale-static-vs-live value mismatch, no drift analysis because there is no target allocation to be off from | TQ-004, TQ-010, TQ-019 |
| **No provenance in the data path** — tools return raw provider JSON; skills are *told* to write a Data Freshness table by hand | freshness tables can be invented or omitted; the Stop hook can only grep for the literal words (and receives the hook input JSON, not the assistant text — see §6); the static-vs-live disagreement cannot be detected | TQ-019, hooks |
| **No schema contract at the provider seam** — each provider reads upstream dicts with ad-hoc `row.get(...)` and catches three httpx exceptions | S&P 500 CSV renamed two columns → **every sector screen returned 0**; yfinance tz-aware index → **every dividend call raised**; uncaught `httpx.HTTPError` leaks past the “never raise” promise | TQ-001, TQ-003, TQ-011 |
| **Duplicate orchestration in prose** — 27 commands and 6 skills each restate tool sequences and output sections in markdown | commands naming tools that don't exist; doc counts that drift from the registry; one workflow implemented twice (command + skill) and out of sync; `is_complete` semantics frozen into a convention sentence | TQ-005, TQ-006, TQ-017 |

The unit tests passed through all of it because they mock the *old* shapes.
Mocked tests prove the mock.

---

## 2. Design principles

1. **Deep modules over thin wrappers.** A tool's interface should be an *intent*
   (“review my portfolio”), not an endpoint (“get allocation”). Provider details,
   caching, fallback, date alignment and provenance live behind the interface.
2. **Provenance is data, not prose.** Every value carries where it came from,
   when it was true, and whether it was cached. Freshness tables and disclaimers
   are *rendered* from that data, never requested from the model.
3. **Parse upstream once, contractually.** Each provider adapter declares the
   shape it accepts; a renamed field becomes a loud `upstream_schema` error with
   the payload logged, not a silent empty string. Fixtures are recorded from the
   real upstream and refreshed by a command.
4. **One store, structured.** Portfolio state is a queryable local database with
   a schema and migrations. Markdown/CSV are *import formats*, not the live store.
5. **Single source of truth for workflows.** Each workflow exists once — as an
   MCP prompt + documented output contract. Commands and skills are thin triggers,
   never copies.
6. **Fail loudly, never fall back to examples.** Missing private data returns a
   setup error; it never silently reads `reference/*.example.md` and reports a
   fictional $64,330 portfolio (observed in the live smoke).

---

## 3. Target architecture

```
            ┌──────────────────────────────────────────────────────────┐
            │  Clients                                                 │
            │  Claude Code plugin │ Hermes │ Codex │ Desktop │ CLI     │
            └──────────────┬───────────────┬───────────┬──────────────┘
                           │ MCP (stdio)   │           │ `tq` CLI
            ┌──────────────▼───────────────┴───────────▼──────────────┐
            │  Interface layer                                         │
            │  MCP tools (9) · MCP prompts (6 workflows) · resources   │
            │  CLI: setup, ingest, doctor, verify, audit, usage        │
            └──────────────┬───────────────────────────────────────────┘
      ┌─────────────────────┼─────────────────────────────────┐
      ▼                     ▼                                 ▼
┌──────────────┐   ┌──────────────────────┐   ┌────────────────────────┐
│ domain       │   │ analytics            │   │ providers              │
│ (pure)       │◄──┤ (pure over domain +  │◄──┤ registry               │
│ Position     │   │  time series)        │   │ capability chains      │
│ Holding      │   │ allocation, drift,   │   │ adapters (schema-      │
│ Account, RSU │   │ risk, concentration  │   │  contracted), cache,   │
│ Money        │   │                      │   │ rate limit, provenance │
└──────┬───────┘   └──────────┬───────────┘   └───────────┬────────────┘
       │                      │                            │
       ▼                      ▼                            ▼
┌─────────────────────────────────────────────────────────────────────┐
│  store  (SQLite, WAL, migrations)                                   │
│  positions · securities · rsu · watchlist · targets · cache         │
│  audit · usage          ~/.local/share/terminalq/terminalq.db       │
└─────────────────────────────────────────────────────────────────────┘
```

Dependencies point **inward**: interface → analytics → domain; providers and
store are adapters at seams the core owns. Domain and analytics import nothing
from providers or the store; they take plain inputs and return plain results —
testable without network or disk.

### 3.1 Domain model (pure)

- `Account(name, institution, type, tax_treatment)` — `tax_treatment` ∈ taxable / tax_deferred / tax_free.
- `Position(account, symbol, shares, cost_basis, acquired)` — canonical holding row;
  optional `Lot` rows later for tax-lot math.
- `Security(symbol, name, asset_class, region, sub_class, sector)` — the
  classification table, promoted from `etf-classifications.md` into the store;
  unknown symbols classify as `Unclassified` and are *flagged*, not silently
  counted in a bucket.
- `RSUGrant(name, symbol, grant_date, initial_value)` + `Vest(grant, vest_date, pct, est_value)`.
- `TargetAllocation(asset_class → pct)` — optional; powers drift/rebalancing
  advice that the portfolio-health workflow asks for today but cannot compute.
- `Quote(symbol, price, change, pct, as_of)`, `TimeSeries(symbol, [{date, close}])`.
- `Provenance(source, capability, as_of, fetched_at, cached)` and
  `Envelope(data, provenance[], warnings[], confidence)` — the uniform tool result.

### 3.2 Store

One SQLite database, `~/.local/share/terminalq/terminalq.db` (WAL mode, `PRAGMA
user_version` migrations, file mode 0600). XDG layout:

| Path | Holds |
|---|---|
| `~/.local/share/terminalq/terminalq.db` | accounts, positions, securities, rsu, watchlist, targets, audit, usage |
| `~/.cache/terminalq/` | cache (or in-db `cache` table; see decision D2) |
| `~/.config/terminalq/config.toml` | non-secret settings |
| `~/.env` | API keys only (unchanged) |

Writes are transactional (solves TQ-016 atomically), the file mtime/invalidation
problem (TQ-019) disappears because analytics reads the same rows, and audit is a
table with UTC timestamps and indexed queries — `tq audit --date`, `tq usage`.

**Ingest is a CLI verb**: `tq ingest holdings --from <file.csv|.md>`, `tq ingest
rsu`, `tq ingest watchlist`, `tq ingest classifications`. It validates, shows a
diff against the current store, and upserts in one transaction. The markdown
tables from the templates remain supported *input* formats; the server never
parses markdown again.

### 3.3 Providers — capability registry with schema contracts

```python
class Capability(StrEnum):
    QUOTE = "quote"; HISTORY = "history"; FUNDAMENTALS = "fundamentals"
    NEWS = "news"; FILINGS = "filings"; MACRO = "macro"; FX = "fx"
    CRYPTO = "crypto"; SEARCH = "search"; CALENDAR = "calendar"

class Provider(Protocol):
    name: str
    capabilities: frozenset[Capability]
    async def fetch(self, cap: Capability, **params) -> RawResult: ...
```

- **Chain per capability**, ordered in config:
  `quote: [finnhub, polygon]`, `history: [yahoo, polygon]`,
  `fundamentals: [edgar]`, `macro: [fred]`, `calendar: [fred_releases]`,
  `crypto: [coingecko]`, `fx: [fred]`, `search: [brave]`, `news: [finnhub]`.
  A chain falls through only on `network`-class errors; `not_found` and
  `upstream_schema` do not trigger fallback by default.
- **One shared httpx client** per provider: timeouts, bounded retries with
  jitter on 429/5xx, one token bucket per provider shared by all capabilities.
- **Schema models** (Pydantic, already a transitive dependency of `mcp`): each
  adapter declares `QuoteResponse`, `BarsResponse`, `CompanyFacts`, … A parse
  failure raises `UpstreamSchemaError` which the registry converts into
  `error.kind = "upstream_schema"` plus the raw body in the log. The S&P CSV
  incident becomes a `tq doctor` failure instead of 0 rows.
- **Cache at the registry seam**: key = `capability:sorted_params_hash`, TTL
  from a single table in config, value stored whole (data + provenance);
  cache hits return `cached: True` with original `fetched_at`.
- **Capability reality is data**: `store.capabilities()` / `tq doctor` reports
  which keys are configured and which capabilities degrade (e.g. Finnhub
  calendar is premium → `calendar` maps to FRED releases instead, TQ-007).
- **Recorded fixtures**: `tests/fixtures/<provider>/<case>.json` captured from
  live responses by `scripts/refresh_fixtures.py`. Adapter tests parse the
  fixtures; the smoke (`tq verify --live`) is the only thing that needs the
  network.

### 3.4 Analytics (pure, date-aligned)

Input: `Envelope`-wrapped holdings valuation and time series. Output: plain
result objects with their own provenance.

- **Valuation**: positions × latest quotes → per-position market value, daily
  change, weights; missing quotes fall back to last statement value with a
  warning (never silently zero).
- **Allocation**: by asset class / region / sub-class / sector, computed from
  dollar values and rounded **once** (TQ-019); unknown securities listed in
  `unclassified` with dollar weight.
- **Drift**: weight vs `TargetAllocation` → per-class delta and rebalance
  dollars.
- **Concentration**: single-name > 10 %, combined employer stock + unvested
  RSU > 15 % (thresholds in config).
- **Risk**: returns aligned by **date intersection** across symbols and
  benchmark (fixes TQ-009), weights from latest valuation, Sharpe/Sortino/max
  drawdown/VaR/beta/benchmark comparison, coverage reported
  (`symbols_analyzed`, `symbols_excluded`).
- **RSU exposure**: unvested schedule valued at the employer symbol's quote,
  merged with direct holdings.
- No function in this layer touches the network, the clock, or files.

### 3.5 Interface layer — 9 tools, 6 prompts, 3 resources

The tool surface flips from *endpoint-shaped* to *intent-shaped*. Each composite
tool calls providers/analytics internally and returns one `Envelope`; the model
gets a complete data pack in **one call** instead of orchestrating five or six.

| New tool | Params | Returns | Replaces (old tools) |
|---|---|---|---|
| `quotes` | `symbols: list[str]` | live quotes; routes per symbol class (`crypto:BTC`, `fx:EURUSD`, else equity) | `get_quote`, `get_quotes_batch`, `get_crypto`, `get_crypto_batch`, `get_forex` |
| `history` | `symbol, period, interval` | OHLCV series | `get_historical` |
| `price_chart` | `symbols, period, chart_type` | rendered chart + return stats | `chart_price`, `chart_comparison` |
| `security_brief` | `symbol, sections?` | profile, quote, dividends, financials, filings, earnings, ratings, technicals, news — each section with its own provenance; partial failures in `warnings` | `get_company_profile`, `get_news`, `get_earnings`, `get_analyst_ratings`, `get_financials`, `get_filings`, `get_technicals`, `get_dividends` |
| `portfolio_snapshot` | — | live-valued holdings, daily P&L, weights, accounts, watchlist quotes, allocation chart, freshness | `get_portfolio`, `get_portfolio_live`, `get_watchlist`, `get_rsu_schedule`, `chart_allocation` |
| `portfolio_analysis` | `period="1y"` | allocation, drift vs targets, concentration, risk, benchmark, RSU exposure, pre-rendered tables | `get_risk_metrics`, `get_allocation` |
| `market_overview` | `indicator=""` | indices & mood, sector heatmap, yield curve, macro dashboard (11 indicators), FX majors, crypto majors, upcoming releases; or one indicator series | `get_economic_indicator`, `get_macro_dashboard`, `chart_yield_curve`, `chart_sector_heatmap`, `get_economic_calendar` |
| `screen` | `sector, min/max_market_cap, min_dividend_yield, max_pe, limit` | filtered results with **honest** `completeness` (TQ-006) | `screen_stocks` |
| `web_search` | `query, count` | results | `web_search` |

Removed from the MCP surface: `get_audit_log`, `get_usage_stats` → operator
concerns, moved to the **CLI** (`tq audit`, `tq usage`). The model never needs
them and they were the one pair exempted from auditing — a smell in the old
design.

**Prompts** (MCP `prompts/list` + `prompts/get`): `market_brief`,
`company_research`, `trade_research`, `portfolio_health`, `economic_outlook`,
`earnings_preview`. Each prompt is a template with arguments (e.g. symbol) that
(1) names the call to make, (2) defines section order from the output contract,
(3) states that numbers must come from returned tables verbatim, (4) requires
copying the returned `freshness_markdown` and `disclaimer`. Clients that surface
MCP prompts get them as slash commands; the 27 `commands/*.md` collapse to the
prompt arguments or thin wrappers that reference the prompt.

**Resources**: `terminalq://catalog` (capabilities, providers, TTLs, degraded
sources), `terminalq://contracts/{name}` (the output-contract markdown), and
`terminalq://portfolio` (the snapshot as an MCP resource for clients that read
resources before calling tools).

### 3.6 The envelope

Every tool returns the same shape (JSON text block):

```json
{
  "data": { "total_value": 78130.20, "holdings": [ ... ] },
  "provenance": [
    {"source": "finnhub", "capability": "quote", "as_of": "2026-12-22T15:31:00Z", "fetched_at": "2026-12-22T15:31:02Z", "cached": false},
    {"source": "local_store", "capability": "positions", "as_of": "2026-12-01", "fetched_at": "2026-12-20T18:00:00Z", "cached": false}
  ],
  "warnings": [
    {"kind": "stale", "symbol": "CASH", "message": "no live quote — valued at statement price"}
  ],
  "confidence": "high",
  "freshness_markdown": "| Source | Age | Confidence |\n|---|---|---|\n...",
  "disclaimer": "This analysis is for informational and educational purposes only — not financial advice. ..."
}
```

The freshness table and disclaimer are **generated by the server** from
`provenance`; the workflow prompts tell the model to paste them verbatim. That
removes the unverifiable "did the model write a disclaimer" hook entirely.

### 3.7 Errors

One taxonomy, machine-readable, returned (never raised) by all tools:

```json
{"error": {"kind": "rate_limited", "provider": "finnhub", "message": "60/min limit reached", "retry_after": 18}, "symbol": "AAPL"}
```

`kind` ∈ `config_missing | auth | rate_limited | not_found | upstream_schema | network | no_data | internal`.
Adapters raise typed exceptions internally; the registry converts them at the
seam. The tool layer has a final catch-all that produces `kind: "internal"` with
the exception class logged — the error contract holds even when a provider
breaks (TQ-011).

### 3.8 CLI `tq`

| Command | Purpose |
|---|---|
| `tq setup` | create store, import templates, report key status (replaces `setup.sh` + `/tq-setup` logic) |
| `tq ingest <kind>` | holdings / rsu / watchlist / classifications — validate, diff, upsert |
| `tq doctor` | keys, store schema version, provider reachability, degraded capabilities, fixture freshness |
| `tq verify --live` | run the stdio MCP smoke over every tool (in-repo script) |
| `tq audit [--date]` / `tq usage` | the removed MCP introspection tools |
| `tq serve` | run the MCP stdio server (what `.mcp.json` invokes) |
| `tq db migrate` | apply schema migrations |

### 3.9 Packaging

- **Core**: installable package `terminalq` exposing `tq` and `tq serve`.
  Works with any MCP client (Claude Code, Hermes, Codex, Desktop).
- **Claude Code plugin**: `.claude-plugin/`, `commands/` (thin wrappers referencing
  prompts), `skills/` (only trigger-routing descriptions if needed), `hooks/`
  (fixed — see §6), `.mcp.json` → `uv run --directory ${CLAUDE_PLUGIN_ROOT} tq serve`.
- Runtime never writes into the repo: no `CACHE_DIR` env plumbing in `.mcp.json`.

---

## 4. Decisions taken (change if you disagree)

| # | Decision | Recommendation | Alternative |
|---|---|---|---|
| D1 | Client scope | **Client-agnostic MCP core**, Claude Code plugin is a thin skin | Claude Code only (simpler, locks you in) |
| D2 | Store | **SQLite** for portfolio + audit + usage; cache in SQLite `cache` table too (one file, atomic) | Markdown/JSON files kept, improved parsers (current path) |
| D3 | Tool shape | **Hybrid**: 9 intent tools + low-level `quotes`/`history` for ad hoc; operator tools move to CLI | Keep 32 endpoint tools, improve docs |
| D4 | Economic calendar | **FRED releases** (required-key only); Finnhub calendar only if a premium key is present | Pay for Finnhub premium |
| D5 | Workflows | **MCP prompts** as the single definition; commands wrap them | Keep markdown skills + commands duplicated |
| D6 | Disclaimers/freshness | **Server-rendered from provenance**; stop grep-hook enforcement | Keep instructing the model, keep the hook |
| D7 | Language/deps | Stay **Python 3.11 / uv**; add pydantic (already transitive), keep stdlib `sqlite3` | TypeScript MCP SDK rewrite |
| D8 | Location | In-place on a `v2` branch; delete v1 modules at cutover | Separate repo |

---

## 5. Explicitly kept

- The six workflow intents — they map to real questions the user asks.
- `docs/output-contracts.md` as the section rubric for prompts (referenced, not duplicated).
- Terminal charts (ASCII line/candlestick/sparkline/allocation/heatmap) as the presentation module — a good fit for a terminal and needs no network.
- Free-tier-first data sources and the privacy posture: holdings never leave the machine; only symbols/queries go to providers; audit redacts args.
- Audit trail concept (now a queried table), cache TTL policy, per-provider rate limits.

## 6. Hooks, fixed or removed

- `SessionStart` (`session-check.sh`): reads settings + store + key status via `tq doctor --quiet`; fixes TQ-022 (it currently ignores `~/.env` and reports a false "degraded").
- `Stop` (`stop-quality-gate.sh`): Claude Code passes a **JSON object** on stdin
  (`transcript_path`, `session_id`, …), not the assistant's text — so the
  current marker grep never matches and the gate is a silent no-op. Either
  (a) parse `transcript_path` and check the last assistant message, or
  (b) drop it: freshness/disclaimer now come from server-rendered fields, and
  a workflow prompt that forgets them is a skill bug caught by fixture tests of
  the prompt template. Recommendation: (b), keep (a) only if you rely on the
  hook for hand-written analyses.

## 7. Testing strategy

| Layer | Test style | What it proves |
|---|---|---|
| domain | pure unit, no mocks | money math, classification, valuation rules |
| analytics | pure, fixture inputs | allocation sums to 100, date-aligned risk, drift |
| adapters | recorded upstream fixtures (`tests/fixtures/`) | schema contract; refresh script + `tq doctor` warns when stale |
| store | temp SQLite | migrations, transactions, ingest diffs |
| interface | in-process tool calls with faked registry | envelope shape, error taxonomy, partial failure |
| contract | golden tool-surface snapshot; doc/tool cross-refs; plugin layout | no tool renames/removals without updating docs; every prompt/command names real tools |
| smoke | `tq verify --live` (opt-in) | the real server over stdio against live keys |

CI: `ruff check`, `pytest`, contract tests, smoke in `--offline` fixture mode.
Live smoke on a schedule or before release, not in every PR.

## 8. Migration path

| Phase | Scope | Fixes tickets | Exit criterion |
|---|---|---|---|
| 0 | Branch `v2`, freeze v1 (`tickets/`), write this doc into decisions | — | agreed design |
| 1 | `terminalq.domain`, `terminalq.store`, `tq ingest` (import existing markdown/CSV), `tq doctor` skeleton | TQ-004, TQ-010, TQ-016 | `tq ingest` round-trips the example portfolio into SQLite; domain+store tests green |
| 2 | provider registry, shared HTTP client, schema models + fixtures; port adapters one by one | TQ-001, TQ-003, TQ-007, TQ-008, TQ-011, TQ-014, TQ-015 | every capability has a fixture test; `tq doctor` reports chains |
| 3 | analytics modules (valuation, allocation, drift, concentration, risk, RSU) | TQ-009, TQ-019, TQ-013 | parity table: v2 numbers vs v1 on the example portfolio (differences explained) |
| 4 | MCP surface (9 tools, 6 prompts, 3 resources, envelope); CLI verbs | TQ-002, TQ-006, TQ-005, TQ-012, TQ-018 | `tq verify --live` green; old tool modules deleted |
| 5 | plugin thin layer, hooks fix, docs, CI, version 1.0 | TQ-017, TQ-020, TQ-022 | doc counts equal registry; ruff+pytest+contract in CI |

Each phase is shippable and reversible; v1 stays runnable until phase 4 cutover.

## 9. Non-goals

- Order execution, brokerage connectivity, or anything that moves money.
- Hosted/multi-user service; streaming ticks; intraday HFT data.
- Portfolio optimisation/robo-advisory beyond weights-vs-targets drift.
- Rewriting `docs/output-contracts.md` content — the section list stays; only
  the delivery mechanism changes.

## 9a. Research input

The Bloomberg Terminal research behind the interface/UX decisions is in
`docs/research/` (start with `docs/research/README.md`): origin and business
model, product anatomy, design language, AI history and systems, AI design
patterns and critique, competition, and implications. Findings that map to
specific design moves are listed in `docs/research/07-implications-for-terminalq.md` §5.

## 10. Open questions for the owner

1. Do you want the desktop/Hermes/Codex clients to use TerminalQ too (D1), or
   keep it a Claude Code-only plugin for now?
2. Is markdown-editing of `~/.terminalq/*.md` a workflow you use by hand? If
   yes, the store can export markdown on ingest-out so hand edits round-trip;
   if no, the store owns it outright.
3. Target allocation file: do you have (or want) per-account targets for the
   drift/rebalancing sections, or should that section stay advisory-only?
4. Any preference on Finnhub premium vs. strictly free-tier keys (D4)?
