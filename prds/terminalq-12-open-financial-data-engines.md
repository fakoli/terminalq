# Project: TerminalQ Standalone — Institutional-Grade $0 Open Financial Data Engines & Polite Caching

**Depends on PRDs:** terminalq-07-live-intelligence, terminalq-09-runtime-live-wiring

## Summary

Build an institutional-grade, `$0/month`, pure-Rust (`#![forbid(unsafe_code)]`, edition 2024, MSRV 1.85) primary-source financial data stack backed strictly by local SQLite WAL and bounded local disk archives under `workspace/live/cache/`—with zero external cloud storage, zero paid data APIs, zero runtime Python/Node sidecars, and zero paid LLM spend.

Most commercial financial data APIs repackage public government filings, macro releases, and basic arithmetic behind recurring subscriptions. This PRD upgrades TerminalQ's live adapters (`crates/terminalq-live/`, `crates/terminalq-api/`, and `crates/terminalq-cli/`) into respectful, audit-grade native Rust engines reading directly from authoritative open primary sources: SEC EDGAR (normalized XBRL `companyfacts`, Form 4 insider XML, 13F-HR institutional holdings XML, 8-K Item 2.02 earnings releases, 10-K/10-Q Item 1A/7 excerpts, and opt-in offline `tq edgar sync-bulk` screening), US Treasury daily nominal and TIPS yield curve XML, Frankfurter ECB reference FX, BLS/BEA/EIA macro series and official FOMC/BLS release schedules, and primary RSS/Atom feeds—plus an opt-in loopback SearXNG (`127.0.0.1`) search adapter and a disabled-by-default BYO-key adapter boundary for proprietary exchange/consensus datasets.

## Problem Statement & Why Now

After PRDs 07 and 09, TerminalQ can fetch live Yahoo Finance quotes/daily bars, basic FRED CSV observations, and SEC submission indices—but three gaps prevent institutional-grade local research:

1. **Shallow primary-source coverage:** `sec_edgar` lists filing metadata only (no normalized financial statements, insider buys/sells, institutional holdings, or narrative excerpts) and sends a placeholder `User-Agent` contact instead of enforcing a real operator identity. Treasury yield curves, FX reference rates, BLS revisions, and primary RSS/Atom releases are absent.
2. **Insufficient upstream stewardship & archival caching:** Repeated ad hoc lookups waste upstream bandwidth, risk rate-limit bans, and fail to archive immutable historical filings and past yield curves on local disk. Every adapter must enforce token-bucket rate limits strictly below published ceilings, conditional HTTP (`ETag` / `If-Modified-Since` → `304`), `Retry-After` compliance, circuit breakers, persistent SQLite daily quotas, and write-once archival caching within a `10 GiB` default cap.
3. **Unclear licensing & proprietary boundaries:** Shared or commercial rooms must distinguish open government/reference sources from personal-use free tiers and never auto-activate external API keys from ambient environment variables.

## Target Users & Journeys

- **Solo or desk analyst researching a US equity:** Requests multi-year revenue, gross margin, FCF, net debt, and diluted share count; `QUILL` and `LEDGER` query cached XBRL `companyfacts`, Form 4 insider trades, and the latest 8-K Item 2.02 / 10-K Item 7 excerpts—citing exact accession numbers, tags, units, and periods with zero recurring API fees.
- **Macro strategist tracking rates and inflation:** `MARA` reads US Treasury nominal and TIPS daily XML curves, Frankfurter ECB reference FX, and BLS CPI/Payrolls observations with revision vintage flags and persistent daily quota guards.
- **Operator protecting upstream goodwill and disk budget:** Configures `TERMINALQ_SEC_USER_AGENT` once, caps local archival storage at `10 GiB` (configurable), observes per-host rate/quota/circuit-breaker telemetry in `GET /api/v1/live/providers/status`, and optionally runs `tq edgar sync-bulk` overnight for offline US fundamental screening.
- **Shared-room reviewer checking data rights:** Views explicit source-license and redistribution badges on every `EvidenceEnvelope` and Inspector source card before citing any figure externally.

## Goals

- Create pure-Rust primary-source parsers and normalizers for SEC EDGAR (`companyfacts`, Form 4, 13F-HR, 8-K/10-K/10-Q sections, opt-in bulk ZIP sync), US Treasury nominal/TIPS XML, Frankfurter FX, BLS/BEA/EIA macro series, official FOMC/BLS calendars, and RSS/Atom feeds with `$0/month` required data cost.
- Enforce polite upstream stewardship across every host: per-host token buckets (`sec.gov` default `4 req/s`, hard ceiling `8 req/s`), persistent SQLite daily quota counters, mandatory real `TERMINALQ_SEC_USER_AGENT` (fail-closed if unset or `example.test`), conditional HTTP (`304 Not Modified`), `Retry-After` honoring, circuit breakers, and a `10 GiB` two-tier local archival cache.
- Preserve 100% offline determinism in synthetic mode and keep all runtime parsing in safe Rust (`#![forbid(unsafe_code)]`) without external storage or subprocess sidecars.
- Expose opt-in loopback SearXNG (`127.0.0.1`) search, a disabled-by-default BYO-key adapter trait boundary, and verbatim licensing/attribution metadata on every `EvidenceEnvelope` and Inspector source card.

## Non-Goals

- Scraping paywalled publishers, bypassing bot protections or CAPTCHAs, or redistributing non-redistributable feeds commercially.
- External cloud object storage (S3, R2, GCS), external vector databases, or runtime Python/Node scraper sidecars.
- Auto-activating paid providers from ambient `*_API_KEY` environment variables or bundling real operator contact emails in repository defaults.
- Replacing the opt-in live verification policy in `docs/live-verification.md` or altering `contracts/v1-baseline.json`.

## Success Metrics & KPIs

- **Upstream politeness:** 0 requests exceeding configured per-host ceilings (`sec.gov <= 4 req/s` default, `8 req/s` hard cap); 0 live SEC requests sent with an unset or `example.test` `User-Agent`; 100% `Retry-After` and `304 Not Modified` handling verified offline.
- **Archival reuse:** Immutable historical SEC filings, XBRL accession snapshots, and past-date Treasury curves are fetched at most once and served from local archival storage across restarts within the configured disk cap (`10 GiB` default).
- **Parsing fidelity & provenance:** 100% pass rate across offline golden fixtures (XBRL restatements/units, Form 4 codes, 13F-HR amendments, 8-K/10-K section bounds, Treasury missing tenors, BLS revisions, RSS/Atom malformed XML); 0 figures emitted without exact primary source citation.
- **Cost & isolation:** `$0.00` required recurring data cost; 0 outbound network requests in synthetic mode; 0 ambient `*_API_KEY` auto-activations.

## Requirements

- R001: Enforce polite outbound transport across all live adapters in `crates/terminalq-live/` via a domain-family token-bucket `EgressRateLimiter` with conservative defaults strictly below published limits (a single shared bucket for the entire `*.sec.gov` family — `data.sec.gov`, `www.sec.gov`, `efts.sec.gov` — defaulting to `4 req/s` with hard ceiling `8 req/s`, strictly below SEC's `10 req/s` fair-access rule; separate buckets for other domains), strict `Retry-After` honoring on HTTP `429`/`503`, jittered exponential backoff with bounded retries, and per-host circuit breakers. Require a real operator-configured `TERMINALQ_SEC_USER_AGENT` containing application name and contact in live mode; fail closed if missing, malformed, or containing `example.test`.
- R002: Implement a persistent, bounded local archival cache under `workspace/live/cache/` (SQLite metadata index + content-addressed compressed payloads, configurable byte cap defaulting to `10 GiB`) storing HTTP `ETag` and `Last-Modified` validators for conditional GET (`304 Not Modified`). Separate **immutable write-once entries** (per-accession filings under `/Archives/edgar/data/...`, past-date Treasury curves, historical FX dates, superseded BLS vintages — never re-fetched) from **volatile conditional-GET entries** (rolling per-CIK `companyfacts/CIK{cik}.json`, quotes, RSS indices — TTL-bounded LRU eviction with `ETag`/`If-Modified-Since` revalidation). When immutable entries alone fill the `10 GiB` cap, reject new archival/bulk writes fail-closed with a typed `cache_cap_exceeded` error while continuing to serve existing cached reads. Persist UTC-day API quota counters (for example BLS `<= 20/day` keyless, `<= 450/day` registered) in SQLite so restarts never reset upstream quotas.
- R003: Build pure-Rust SEC EDGAR XBRL `companyfacts` normalizer (`data.sec.gov/api/xbrl/companyfacts/CIK{cik}.json`) emitting canonical Income Statement, Balance Sheet, Cash Flow, derived margins, FCF, cash/debt, diluted shares, and YoY/TTM series—preserving exact accession number, form, fiscal period/end date, unit, taxonomy tag, and restatement/filing date. Expose opt-in offline bulk sync command (`tq edgar sync-bulk`) that streams and indexes SEC's nightly `companyfacts.zip` into local SQLite for `$0` unlimited US fundamental screening within the configured disk cap.
- R004: Build pure-Rust XML/HTML parsers for SEC Form 4 (insider acquisitions/dispositions, transaction codes, derivative flags), 13F-HR (institutional holdings, CUSIP/issuer, shares, value, amendment flags), 8-K Item 2.02 earnings releases (including Exhibit 99.1 text extraction), and distinct per-form narrative section excerpts: **Form 10-K** Part I Item 1A (Risk Factors) and Part II Item 7 (MD&A), and **Form 10-Q** Part I Item 2 (MD&A) and Part II Item 1A (Risk Factors). Enforce strict byte caps, XML entity-expansion rejection (zero XXE risk), and bounded section output. Expose live bot tools `sec_financials`, `sec_insiders`, and `sec_filing_section` with verifiable `EvidenceEnvelope` provenance.
- R005: Implement pure-Rust US Treasury daily XML adapters (**nominal par yields `1M–30Y`** and **TIPS real yields `5Y–30Y`: `5Y, 7Y, 10Y, 20Y, 30Y`**, explicitly marking missing tenors) and Frankfurter ECB reference FX adapters (latest and historical range lookups) emitting explicit `"reference rate — not a tradable quote"` attribution. Archive past business days immutably on local disk.
- R006: Implement pure-Rust BLS macro series adapter (CPI, PPI, Nonfarm Payrolls, Unemployment) with revision/vintage tracking and persistent daily SQLite quota enforcement, plus optional free-key BEA (GDP/PCE) and EIA (energy) adapters (disabled when unconfigured). Parse official Federal Reserve FOMC meeting and BLS release schedules into a structured local release-calendar store for downstream catalyst views.
- R007: Implement a pure-Rust polite RSS/Atom feed reader supporting SEC 8-K Atom feeds, Federal Reserve press releases, and owner-configured company IR feeds—enforcing conditional GET, `>= 15m` minimum polling interval per feed, strict XML entity limits, URL allowlist/egress checks, and local deduplication by canonical GUID/hash.
- R008: Add an optional loopback-only SearXNG JSON search adapter (`http://127.0.0.1:<port>`, strictly opt-in via explicit configuration) providing `$0` structured web search as an alternative to DuckDuckGo HTML scraping while keeping existing egress allowlist, content sanitization, and synthetic-mode isolation intact.
- R009: Define a disabled-by-default `OptionalProviderAdapter` trait boundary for opt-in personal BYO-key providers covering proprietary datasets (exchange-licensed real-time quotes, sell-side consensus, analyst ratings). Never read ambient `*_API_KEY` environment variables; keys reside exclusively in explicit OS-keyring/vault references (`vault_ref`) configured by the operator.
- R010: Extend `EvidenceEnvelope` and `GET /api/v1/live/providers/status` strictly additively with source-licensing metadata (`license_class`: `open_government` | `open_reference` | `personal_free_tier` | `byo_commercial` | `user_supplied`, `redistribution_allowed`, `attribution_text`), per-host rate/quota telemetry, and circuit-breaker state. Display licensing and attribution cues verbatim in Inspector source cards and regenerate `apps/web/src/api/schema.d.ts`.

## Architecture & Technical Constraints

- Pure safe Rust (`#![forbid(unsafe_code)]`, edition 2024, MSRV 1.85, resolver 3 — zero unstable let-chains) across `crates/terminalq-live/`, `crates/terminalq-api/`, and `crates/terminalq-cli/`. Zero runtime Python/Node sidecars and zero external cloud storage.
- Local SQLite WAL + content-addressed files under `workspace/live/cache/` (never shared with `synthetic/`). Reuse `terminalq-live`'s existing `rustls`-backed bounded HTTP client and `RevocationBus`.
- Strict XML safety: reject DTDs and entity expansion, bound document depth, element counts, and UTF-8 bytes before parsing.
- All REST additions stay strictly additive under `/api/v1` with RFC 9457 Problem responses, `Cache-Control: no-store`, and untouched `contracts/v1-baseline.json`.
- Offline fixture tests in CI never touch the live internet; live probing remains opt-in per `docs/live-verification.md`.

## Edge Cases & Failure Modes

- Missing, blank, or `example.test` `TERMINALQ_SEC_USER_AGENT` in live mode must fail closed before opening any outbound connection.
- Malformed XML, DTD entity-expansion payloads (`billion laughs`), truncated ZIP archives, or oversize HTTP bodies must fail closed cleanly with bounded memory allocation.
- HTTP `429` or `503` responses with numeric or HTTP-date `Retry-After` headers must pause requests past the stated window and open the per-host circuit breaker after repeated faults.
- Missing Treasury tenors on holidays/auctions, XBRL fiscal-year-end shifts, amended 13F-HR filings, and revised BLS historical prints must never be silently interpolated or zero-filled.
- Reaching the `10 GiB` cache cap must evict only volatile entries by LRU first; if immutable archival entries alone fill the `10 GiB` cap, reject new archival/bulk writes fail-closed with a typed `cache_cap_exceeded` error surfaced in `providers/status` and CLI while continuing to serve existing cached reads. Never delete immutable archives silently or crash startup.
- Presence of ambient `FINNHUB_API_KEY`, `TWELVEDATA_API_KEY`, `BEA_API_KEY`, or `EIA_API_KEY` environment variables must leave optional adapters disabled unless explicitly bound by the operator.
- Configuring SearXNG with a non-loopback host or credentials in URL must fail validation closed.

## Acceptance Criteria

- When outbound bursts target `data.sec.gov` or `www.sec.gov`, then token-bucket pacing keeps requests at or below `4 req/s` by default and never exceeds `8 req/s` even if configured higher.
- When `TERMINALQ_SEC_USER_AGENT` is unset, malformed, or contains `example.test` in live mode, then SEC calls fail closed with a typed configuration error before opening a socket.
- When an immutable per-accession SEC filing (`/Archives/edgar/data/...`) or past-date Treasury curve is cached locally, then subsequent queries across restarts serve from `workspace/live/cache/` with zero outbound HTTP calls; rolling per-CIK `companyfacts` aggregates revalidate via conditional GET (`ETag`/`If-Modified-Since`).
- When a volatile cache entry expires with an `ETag` and the upstream returns `304 Not Modified`, then cached metadata refreshes without re-downloading the response body.
- When recorded XBRL, Form 4, 13F-HR, 8-K, 10-K/10-Q, Treasury XML, Frankfurter FX, BLS, and RSS/Atom fixtures are parsed, then every emitted figure preserves exact primary provenance and license metadata while rejecting XXE/oversize inputs.
- When `tq edgar sync-bulk` runs against a local test ZIP archive, then facts index idempotently into SQLite within bounded memory without touching external hosts.
- When SearXNG is configured on loopback `127.0.0.1`, then `web_search` returns structured sanitized results; when configured with a non-loopback URL, validation rejects it closed.
- When optional BYO keys appear only in ambient environment variables without explicit operator binding, then optional adapters stay disabled and report zero outbound requests.
- When contract validation, compatibility checks, and type drift gates run, then all additive `/api/v1` updates pass with `contracts/v1-baseline.json` untouched.

## Risks

- Upstream schema drift on SEC XBRL tags, Treasury XML columns, or BLS JSON payloads can break naive parsing; mitigate with closed-schema golden fixtures and explicit `unavailable` degradation rather than silent fallback.
- Unbounded `companyfacts.zip` expansion could exhaust local disk on smaller machines; mitigate with streaming decompression, explicit byte ceilings, and the configurable `10 GiB` default cap.
- Accidental non-loopback SearXNG configuration could introduce SSRF exposure; mitigate with strict `127.0.0.1` IP validation and redirect rejection.
- Mixing non-redistributable personal-tier data with open government records in shared rooms creates licensing risk; mitigate by attaching explicit `license_class` and attribution metadata on every `EvidenceEnvelope`.
- New Rust crates for streaming ZIP/deflate could violate MSRV 1.85 or add heavy transitive trees; mitigate by vetting MSRV 1.85 and running `cargo test --locked --workspace` before landing.

## Rollout, Observability & Rollback

- Ship strictly behind additive modules and opt-in flags (`TERMINALQ_SEC_USER_AGENT`, loopback SearXNG URL, explicit `tq edgar sync-bulk`, `OptionalProviderAdapter` bindings) so existing synthetic and live setups stay functional without breaking changes.
- Expose per-host request counts, cache hit/miss/`304` ratios, remaining daily quotas, disk usage vs. `10 GiB` cap, and circuit-breaker state inside `GET /api/v1/live/providers/status` (zero credentials or user prompts logged).
- Keep synthetic mode completely isolated from `workspace/live/cache/` and run offline recorded-HTTP replay tests in CI before every merge.
- Roll back any adapter independently by reverting its focused PR commit or disabling the provider in `config.toml`; immutable cache entries under `workspace/live/cache/` can be purged safely without affecting rooms or account state.

## Decisions

- D001: **Primary sources over resellers:** Default to authoritative government and open-reference feeds (SEC EDGAR, US Treasury, Frankfurter, BLS, BEA, EIA, Fed RSS/Atom) parsed natively in Rust rather than paid repackagers.
- D002: **Fail-closed SEC identity and conservative pacing:** Live SEC requests enforce a real operator-configured `TERMINALQ_SEC_USER_AGENT` (rejecting unset or `example.test` values) with `4 req/s` default pacing and an `8 req/s` hard ceiling strictly below SEC's `10 req/s` fair-access limit.
- D003: **Two-tier `10 GiB` local archival cache:** Separate immutable per-accession historical artifacts (`/Archives/edgar/data/...`, past-date Treasury/FX/BLS vintages — write-once, never re-fetched) from TTL-bounded conditional-GET volatile responses (including rolling per-CIK `companyfacts` aggregates, quotes, and RSS indices) under a configurable **`10 GiB`** default disk cap (accommodating bulk EDGAR sync), failing closed with `cache_cap_exceeded` if immutable entries alone fill the cap, with SQLite-persisted daily quotas and `304 Not Modified` revalidation.
- D004: **Opt-in offline bulk EDGAR sync:** Include `tq edgar sync-bulk` on explicit operator invocation (never automatically at startup) to enable `$0` unlimited US fundamental screening locally while keeping ordinary workspaces small.
- D005: **Opt-in loopback SearXNG adapter:** Include an explicit `127.0.0.1` SearXNG JSON search adapter alongside existing DuckDuckGo/Wikipedia fallbacks for operators running local search infrastructure.
- D006: **Explicit licensing transparency and disabled-by-default BYO boundary:** Never read ambient `*_API_KEY` env vars; attach `license_class`, `redistribution_allowed`, and `attribution_text` directly to `EvidenceEnvelope` records and render them verbatim in the UI.

## Features

### F001: Polite Upstream Transport, Persistent Archival Cache & Rate Governance

Per-host token buckets, fail-closed SEC identity, conditional HTTP (`304`), `Retry-After` compliance, circuit breakers, persistent daily quotas, and bounded `10 GiB` two-tier local archival caching.

**Requirements:** R001, R002

### F002: Native Rust SEC EDGAR XBRL, Form 4, 13F-HR & Filing Section Engines

Pure-Rust parsers and normalizers for `companyfacts` XBRL statements, Form 4 insider XML, 13F-HR institutional holdings, 8-K/10-K/10-Q narrative sections, live bot tools, and opt-in offline `tq edgar sync-bulk`.

**Requirements:** R003, R004

### F003: Native US Treasury Yield Curve, Frankfurter FX & Macro/Release Calendar Engines

Direct Treasury nominal/TIPS XML curves, Frankfurter ECB reference FX, BLS/BEA/EIA macro adapters with revision tracking, and official FOMC/BLS release calendar ingestion.

**Requirements:** R005, R006

### F004: Polite Primary RSS/Atom Reader & Optional Loopback SearXNG Adapter

Conditional-GET RSS/Atom ingestion for SEC 8-K, Fed, and company IR feeds plus opt-in `127.0.0.1` SearXNG JSON search.

**Requirements:** R007, R008

### F005: Optional BYO-Key Adapter Boundary & Licensing/Attribution Ledger

Fail-closed opt-in trait boundary for proprietary personal/commercial feeds plus additive license/attribution/rate telemetry on `EvidenceEnvelope`, provider status APIs, and Inspector UI.

**Requirements:** R009, R010

## Tasks

### T1201: Implement domain-family rate limiter, circuit breaker, and fail-closed SEC User-Agent guard

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-live/src/rate_limit.rs, crates/terminalq-live/src/http_client.rs, crates/terminalq-live/src/lib.rs

Implement `EgressRateLimiter` (domain-family token bucket sharing one bucket across all `*.sec.gov` subdomains — `data.sec.gov`, `www.sec.gov`, `efts.sec.gov` — with default `4 req/s` and hard cap `8 req/s`; per-host buckets for other domains), `Retry-After` parsing (seconds and HTTP-date), jittered backoff, per-host circuit breakers, and mandatory `TERMINALQ_SEC_USER_AGENT` validation helper.

**Acceptance criteria:**

- When concurrent bursts target both `data.sec.gov` and `www.sec.gov`, then combined outbound SEC-family pacing stays within the single shared bucket (`4 req/s` default, never exceeding `8 req/s` even if configured higher).
- When `TERMINALQ_SEC_USER_AGENT` is missing, malformed, or contains `example.test`, then SEC validation fails closed with a typed configuration error before opening a socket.
- When an upstream returns HTTP `429` or `503` with `Retry-After`, then retries honor the delay and open the host circuit breaker after repeated faults.

**Verification:**

- `cargo test --locked -p terminalq-live rate_limit` (covers 1, 2, 3)

### T1202: Add persistent 10 GiB two-tier local archival cache and SQLite daily quota ledger

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-live/src/archival_cache.rs, crates/terminalq-live/src/quota_store.rs, crates/terminalq-live/src/lib.rs

Add a SQLite-backed archival cache under `workspace/live/cache/` supporting `ETag`/`If-Modified-Since` conditional GET (`304 Not Modified`), write-once immutable tiers (per-accession filings and past-date historical snapshots), TTL-bounded LRU eviction for volatile entries (including rolling per-CIK `companyfacts` aggregates, quotes, and RSS indices) within a configurable disk cap (`10 GiB` default), fail-closed `cache_cap_exceeded` when immutable entries alone fill the cap, and persistent UTC-day quota counters (BLS `20/day` keyless, `450/day` registered).

**Acceptance criteria:**

- When an immutable per-accession historical artifact is already cached, then subsequent requests return it locally with zero outbound HTTP traffic even after process restart.
- When a volatile entry (including rolling per-CIK `companyfacts`) expires with a stored `ETag` and upstream responds `304`, then cached metadata refreshes without re-downloading the body.
- When daily quota reaches the configured ceiling or immutable entries alone fill the `10 GiB` cap after volatile eviction, then new quota-limited calls or archival writes fail closed (`quota_exceeded` / `cache_cap_exceeded`) while existing cached reads continue succeeding.

**Verification:**

- `cargo test --locked -p terminalq-live archival_cache` (covers 1, 2, 3)

### T1203: Build pure-Rust SEC EDGAR XBRL companyfacts normalizer

**Feature:** F002
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-live/src/adapters/sec_xbrl.rs, crates/terminalq-live/src/adapters/mod.rs

Parse and normalize SEC `companyfacts` JSON into canonical annual/quarterly/TTM Income Statement, Balance Sheet, Cash Flow, margin, FCF, cash/debt, and share-count tables preserving exact accession, taxonomy tag, unit, fiscal period, and filing date (handling restatements deterministically).

**Acceptance criteria:**

- When parsing recorded XBRL fixtures containing restatements, fiscal-year-end shifts, and mixed units (`USD`, `USD/shares`, `shares`), then latest-filed values are selected deterministically with full accession/tag/period citations.
- When a required XBRL concept is absent or malformed, then the field reports `unavailable` rather than substituting zero or synthetic values.

**Verification:**

- `cargo test --locked -p terminalq-live sec_xbrl` (covers 1, 2)

### T1204: Add opt-in offline `tq edgar sync-bulk` CLI command

**Feature:** F002
**Priority:** medium
**Type:** feature
**Dependencies:** T1202, T1203
**Likely files:** crates/terminalq-cli/src/edgar_bulk.rs, crates/terminalq-cli/src/main.rs, crates/terminalq-cli/src/lib.rs

Add explicit opt-in CLI verb `tq edgar sync-bulk` supporting `--archive <path>` (local offline ZIP) and `--download` (rate-limited polite fetch honoring `TERMINALQ_SEC_USER_AGENT`), streaming `companyfacts.zip` entries into local SQLite within bounded memory and the `10 GiB` cache cap.

**Acceptance criteria:**

- When `tq edgar sync-bulk --archive <fixture.zip>` runs, then normalized company facts index idempotently into SQLite with bounded memory and zero temporary leakage outside the workspace.
- When invoked with `--download` without a valid `TERMINALQ_SEC_USER_AGENT` or with a truncated/oversize archive, then the command fails closed cleanly without partial corruption.

**Verification:**

- `cargo test --locked -p terminalq-cli edgar_bulk` (covers 1, 2)

### T1205: Parse SEC Form 4, 13F-HR, 8-K Item 2.02, and 10-K/10-Q sections safely in Rust

**Feature:** F002
**Priority:** high
**Type:** feature
**Dependencies:** T1201
**Likely files:** crates/terminalq-live/src/adapters/sec_filings.rs, crates/terminalq-live/src/adapters/mod.rs

Implement bounded, XXE-safe pure-Rust XML/HTML extractors for Form 4 insider transactions, 13F-HR institutional holdings, 8-K Item 2.02 earnings releases (including Exhibit 99.1), **Form 10-K** (Part I Item 1A Risk Factors, Part II Item 7 MD&A), and **Form 10-Q** (Part I Item 2 MD&A, Part II Item 1A Risk Factors).

**Acceptance criteria:**

- When XML/HTML inputs contain DTD entity expansion attempts or exceed byte/depth caps, then parsing fails closed cleanly before allocating unbounded memory.
- When parsing valid Form 4, 13F-HR, 8-K, and 10-K/10-Q fixtures, then transactions, holdings, and excerpts retain exact accession numbers, dates, and section labels.

**Verification:**

- `cargo test --locked -p terminalq-live sec_filings` (covers 1, 2)

### T1206: Expose sec_financials, sec_insiders, and sec_filing_section live bot tools

**Feature:** F002
**Priority:** high
**Type:** feature
**Dependencies:** T1201, T1203, T1205
**Likely files:** crates/terminalq-api/src/bot_tools_live.rs, crates/terminalq-api/src/bot_extensions_store.rs

Wire `sec_financials`, `sec_insiders`, and `sec_filing_section` into the live bot tool planner/executor and built-in catalog, enforcing `TERMINALQ_SEC_USER_AGENT` fail-closed validation and removing the legacy placeholder SEC contact string.

**Acceptance criteria:**

- When authorized bots invoke `sec_financials`, `sec_insiders`, or `sec_filing_section`, then outcomes convert into `EvidenceEnvelope` items honoring egress and rate-limit policies.
- When `TERMINALQ_SEC_USER_AGENT` is unset or `example.test`, then live SEC bot tools return a clear fail-closed configuration error without contacting `sec.gov`.

**Verification:**

- `cargo test --locked -p terminalq-api bot_tools_live` (covers 1, 2)

### T1207: Add native US Treasury nominal/TIPS yield curve and Frankfurter FX adapters

**Feature:** F003
**Priority:** high
**Type:** feature
**Dependencies:** T1201, T1202
**Likely files:** crates/terminalq-live/src/adapters/treasury.rs, crates/terminalq-live/src/adapters/frankfurter_fx.rs, crates/terminalq-live/src/adapters/mod.rs

Implement bounded XML parsing for US Treasury daily nominal par yield curves (`1M–30Y`) and TIPS real yield curves (`5Y–30Y`: `5Y, 7Y, 10Y, 20Y, 30Y`) plus JSON parsing for Frankfurter ECB reference FX rates (latest and historical ranges), storing past business days immutably in the archival cache.

**Acceptance criteria:**

- When a Treasury XML fixture omits specific tenors or marks holiday dates, then missing tenors remain explicit `null`/absent without interpolation.
- When Frankfurter FX rates are emitted, then every observation carries explicit `"reference rate — not a tradable quote"` attribution and ECB date, and cached past dates cause zero outbound HTTP calls.

**Verification:**

- `cargo test --locked -p terminalq-live treasury` (covers 1, 2)

### T1208: Add BLS/BEA/EIA macro adapters and official release calendar parser

**Feature:** F003
**Priority:** medium
**Type:** feature
**Dependencies:** T1201, T1202
**Likely files:** crates/terminalq-live/src/adapters/bls.rs, crates/terminalq-live/src/adapters/macro_extra.rs, crates/terminalq-live/src/adapters/release_calendar.rs, crates/terminalq-live/src/adapters/mod.rs

Implement native BLS series ingestion (CPI, PPI, Payrolls, Unemployment) with revision vintage tracking and persistent daily quota guards, optional free-key BEA/EIA adapters (disabled when unconfigured), and official Fed FOMC / BLS release calendar parsing.

**Acceptance criteria:**

- When a BLS fixture returns revised historical periods, then both original/vintage metadata and revised values are retained explicitly and daily quota limits persist across restarts.
- When BEA or EIA keys are absent or appear only as ambient env vars, then provider status reports `disabled_unconfigured` with zero outbound requests.
- When parsing FOMC/BLS schedule fixtures, then upcoming timestamps normalize to RFC3339 UTC.

**Verification:**

- `cargo test --locked -p terminalq-live bls` (covers 1, 2)
- `cargo test --locked -p terminalq-live release_calendar` (covers 3)

### T1209: Add polite RSS/Atom reader and opt-in loopback SearXNG adapter

**Feature:** F004
**Priority:** medium
**Type:** feature
**Dependencies:** T1201, T1202
**Likely files:** crates/terminalq-live/src/adapters/rss_atom.rs, crates/terminalq-live/src/adapters/searxng.rs, crates/terminalq-api/src/bot_tools_live.rs

Implement safe RSS/Atom feed polling (SEC 8-K Atom, Federal Reserve press releases, owner-configured company IR feeds) enforcing `>= 15m` poll floors and conditional GET, plus an opt-in `127.0.0.1` SearXNG JSON search adapter for `web_search`.

**Acceptance criteria:**

- When a feed is polled again within 15 minutes, then the cached snapshot is returned without contacting the upstream host.
- When SearXNG is configured with a non-loopback or disallowed URL, then validation fails closed; when configured on loopback, `web_search` returns structured sanitized results and synthetic mode performs zero network I/O.

**Verification:**

- `cargo test --locked -p terminalq-live rss_atom` (covers 1)
- `cargo test --locked -p terminalq-live searxng` (covers 2)

### T1210: Define opt-in BYO-key OptionalProviderAdapter trait

**Feature:** F005
**Priority:** medium
**Type:** feature
**Likely files:** crates/terminalq-live/src/optional_provider.rs, crates/terminalq-live/src/lib.rs

Add the `OptionalProviderAdapter` trait (disabled by default, `vault_ref`-only, zero ambient `*_API_KEY` loading) covering proprietary optional feeds (exchange-licensed real-time quotes, sell-side consensus, analyst ratings) plus license-class enums (`open_government`, `open_reference`, `personal_free_tier`, `byo_commercial`, `user_supplied`).

**Acceptance criteria:**

- When ambient `FINNHUB_API_KEY` or `TWELVEDATA_API_KEY` env vars exist without explicit operator binding, then optional adapters remain disabled with zero outbound requests.
- When a provider emits an observation, then it attaches explicit `license_class`, `redistribution_allowed`, and `attribution_text` metadata.

**Verification:**

- `cargo test --locked -p terminalq-live optional_provider` (covers 1, 2)

### T1211: Extend OpenAPI/examples with licensing & telemetry fields and regenerate web types

**Feature:** F005
**Priority:** critical
**Type:** feature
**Dependencies:** T1210
**Likely files:** contracts/openapi.yaml, contracts/examples/provider-status.json, apps/web/src/api/schema.d.ts

Extend `EvidenceItem` and `GET /api/v1/live/providers/status` strictly additively with `license_class`, `redistribution_allowed`, `attribution_text`, per-host rate/quota telemetry, cache disk usage vs. cap, and circuit-breaker state; update golden examples and regenerate browser types.

**Acceptance criteria:**

- When contract validators and compatibility checks run, then all additions are strictly additive with `contracts/v1-baseline.json` untouched.
- When `check:types` runs, then generated TypeScript declarations match `contracts/openapi.yaml` byte-for-byte.

**Verification:**

- `./scripts/validate-contracts` (covers 1)
- `./scripts/check-contract-compat` (covers 1)
- `npm --prefix apps/web run check:types` (covers 2)

### T1212: Render licensing and attribution badges verbatim in Inspector source cards

**Feature:** F005
**Priority:** medium
**Type:** feature
**Dependencies:** T1211
**Likely files:** apps/web/src/components/RoomInspector.tsx, apps/web/src/nightwire/rooms.css, apps/web/tests/rooms-inspector-a11y.test.tsx

Render optional `license_class`, redistribution status, and `attribution_text` verbatim on Inspector source cards and ensure flat styling, RTL alignment, and WCAG 2.2 AA compliance.

**Acceptance criteria:**

- When an evidence item includes `license_class` and `attribution_text`, then the Inspector source card displays them verbatim without inventing rights claims.
- When `license_class` is absent on legacy synthetic items, then cards render cleanly without empty badges or errors.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T1213: Add offline end-to-end replay suite for open primary-source engines

**Feature:** F005
**Priority:** high
**Type:** feature
**Dependencies:** T1201, T1202, T1203, T1205, T1207, T1208, T1209, T1210
**Likely files:** crates/terminalq-live/tests/open_engines_replay.rs

Exercise all new primary-source engines together against local recorded-HTTP mock servers covering `304`, `429 Retry-After`, `503` circuit-break, malformed XML, missing SEC `User-Agent`, daily quota exhaustion, and cache persistence across restart.

**Acceptance criteria:**

- When mock servers simulate outages, rate limits, and schema drift, then every engine degrades honestly without panics, unbounded retries, or synthetic data substitution.
- When tests run with outbound internet unavailable, then 100% of assertions pass deterministically.

**Verification:**

- `cargo test --locked -p terminalq-live --test open_engines_replay` (covers 1, 2)
