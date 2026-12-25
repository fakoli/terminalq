# Project: TerminalQ Standalone — Live Local Intelligence, Portfolio Ingestion & Market Adapters

**Depends on PRDs:** terminalq-01-foundation, terminalq-03-runtime, terminalq-04-memory-services, terminalq-06-night-wire

## Summary

Connect the proven Night Wire finance room (`terminalq-06-night-wire`), common bot runtime (`terminalq-03-runtime`), and privacy/consent engine (`terminalq-04-memory-services`) to real local portfolios, independently authored read-only market/macro/SEC data adapters, and local Anvil router model inference—without changing application contracts, leaking private holdings, substituting synthetic fixtures in live mode, or incurring pay-per-token AI spend by default.

Users import schema-validated local CSV or JSON holdings, target-mix, and watchlist files into the isolated live SQLite store via `tq portfolio import` or authenticated local `ServiceBinding` ingestion. Read-only Market Quote/OHLCV, Macro (FRED), and SEC EDGAR Filing/Earnings adapters fetch fresh observations with strict schema validation, bounded retries/timeouts, auth-partitioned caching, observation/retrieval timestamps, and multi-source conflict detection feeding directly into Night Wire's Provenance & Conflict Ledger. Five-agent live Night Wire orchestration runs through `terminalq-03-runtime`'s local Anvil router OpenAI-compatible HTTP `HarnessAdapter` with structured JSON outputs, citation and calculation grounding validation, strict completion policy, and separate read-vs-disclosure consent barriers.

All automated development and CI verification runs offline against recorded provider outage and schema-drift fixtures. Real end-to-end live verification is strictly opt-in (`TERMINALQ_LIVE_OPT_IN=1` with explicit capability, loopback local Anvil destination, `local-test-book` scope, and `$0` paid-spend gate) and emits a SHA-256-bound redacted promotion evidence receipt.

## Problem Statement & Why Now

After `terminalq-01-foundation`, `terminalq-03-runtime`, `terminalq-04-memory-services`, and `terminalq-06-night-wire` land, TerminalQ has a complete offline synthetic Night Wire desk, local-model harness protocol, and privacy/consent architecture—but no validated way to ingest a real local portfolio, query live read-only financial data with freshness and conflict tracking, or orchestrate the five Night Wire specialists against the local Anvil router with strict numerical grounding.

Integrating real data and real local models introduces four high-severity failure modes that must be solved together (`docs/astra-review/01-ticket-review.md` NW-05 and Gap #6):

1. **Silent synthetic fallback or malformed book ingestion:** Missing or malformed local portfolio files must fail closed in live mode and never silently fall back to synthetic demo holdings (`AAPL 22.1%` / `$121,890.05`).
2. **Uncontracted provider drift and stale facts:** Live market, FRED, and SEC endpoints experience outages, rate limits, renamed fields, and stale consensus estimates. Each adapter must be independently authored with strict closed-schema parsing, bounded timeouts/retries, auth-partitioned caches, and explicit stale/unavailable degradation plus cross-provider conflict detection.
3. **Ungrounded LLM claims and privacy leakage:** A real local model can invent numbers, cite non-existent filings, or leak private holdings read by `VIGIL` into a room before the owner approves disclosure. Every published live claim must pass citation and `terminalq-finance` calculation grounding checks, respect `03-runtime`'s strict completion policy, and enforce `04-memory-services`' separate read-vs-disclosure consent and revocation boundaries.
4. **Unintended external or paid API spend:** Default test runs and CI must never contact external providers, honor ambient `*_API_KEY` environment variables, or incur pay-per-token charges.

## Target Users & Journeys

- **Personal investor onboarding a real book:** Runs `tq portfolio import --file ./holdings.csv --targets ./targets.json --watchlist ./watchlist.json --mode live`, gets clear field-level validation feedback if a currency or `as_of` date is invalid, and connects the imported book as an owner-scoped read-only `ServiceBinding` without automatically granting any bot access.
- **Night Wire reader running live local analysis:** Grants `VIGIL` read-only portfolio access and asks the live Night Wire room about an upcoming earnings print; `MARA` (FRED), `VIGIL` (local book + OHLCV), `QUILL` (SEC EDGAR + consensus), `LEDGER` (conflict/freshness steward), and `ATLAS` (desk chief) run over the local Anvil router, validate every number against retrieved evidence and `terminalq-finance`, surface any cross-provider EPS conflict in the top 3 Ledger rows, and pause private portfolio disclosure until the owner approves the exact summary and audience.
- **Investor encountering a live provider outage or stale data:** Sees explicit `stale` / `unavailable` provider status in `Health` and the Ledger, receives a strict failed or honestly degraded outcome when required evidence is missing, and never sees synthetic demo data substituted for missing live quotes.
- **Release owner running the opt-in live smoke:** Sets `TERMINALQ_LIVE_OPT_IN=1` with explicit local Anvil loopback destination, `local-test-book` scope, and zero paid spend to execute a real multi-turn Night Wire synthesis + mandate re-brief and produce a SHA-256-bound redacted promotion evidence receipt.

## Goals

- Provide strict, schema-validated local CSV and JSON portfolio, target-mix, and watchlist ingestion into the isolated live SQLite store with fail-closed validation and zero synthetic fallback.
- Implement independently authored, read-only Market Quote/OHLCV, Macro (FRED), and SEC EDGAR Filing/Earnings adapters with bounded HTTP transport, auth-partitioned caching, freshness metadata, and multi-source conflict detection feeding the Night Wire Ledger.
- Orchestrate the five Night Wire specialists over `terminalq-03-runtime`'s local Anvil router OpenAI-compatible HTTP `HarnessAdapter` with structured outputs, citation/calculation grounding validation, strict completion, live mandate re-briefing, and `04-memory-services` read-vs-disclosure consent enforcement—with zero paid API spend by default.
- Verify resilience offline through recorded outage/schema-drift/conflict fixtures and provide an explicit opt-in live smoke (`TERMINALQ_LIVE_OPT_IN=1`, local test book) generating redacted promotion evidence.

## Non-Goals

- Importing code, provider packages, parsers, or test fixtures from the retired legacy TerminalQ plugin repository.
- Brokerage account OAuth, order placement, trading, money movement, or write access to any external financial service.
- Paid third-party LLM API calls, external cloud model routing, or automatic provider activation from ambient `*_API_KEY` environment variables.
- Supporting every historical or commercial market-data vendor at launch; v1 covers the minimum useful read-only set (local book, Market Quotes/OHLCV, FRED macro, SEC EDGAR filings/consensus).
- Weakening synthetic mode isolation, modifying `contracts/v1-baseline.json`, or promoting unexercised live capabilities as verified.

## Success Metrics & KPIs

Track separately from synthetic qualification runs:

- **Ingestion safety:** 100% fail-closed rejection on malformed CSV/JSON portfolios, mixed currencies, invalid/future `as_of` dates, or target sums outside `100.0 ± 0.1`; 0 instances of synthetic-store reads in live mode.
- **Adapter resilience:** 100% pass rate across recorded HTTP 503 outage, slow-drip timeout, HTTP 429 retry-bound, schema-drift, stale-timestamp, and multi-source conflict fixtures with outbound internet blocked.
- **Grounding & completion fidelity:** 100% rejection of ungrounded numerical claims or invented citations before publication; 0 partial fabricated verdicts when a required Night Wire specialist or source fails under strict completion.
- **Privacy & spend enforcement:** 0 unauthorized portfolio disclosures prior to invocation-bound approval; 0 post-revocation cache hits or provider calls; `$0.00` (`paid_spend_microunits: 0`) paid API spend across default runs, CI, and the opt-in local Anvil smoke; 0 holdings, prompt bodies, or credential markers in redacted promotion evidence.

## Requirements

- R001: Extend `contracts/openapi.yaml` strictly additively under `/api/v1` without altering `contracts/v1-baseline.json`, frozen enums, `Artifact.oneOf`, locked schemas, or existing `required` arrays. Add `POST /api/v1/portfolio/imports`, `GET /api/v1/portfolio/imports/latest`, and `GET /api/v1/live/providers/status` under `cookieAuth` with `Cache-Control: no-store`, HTTP `400` `ValidationProblem` (never `422`), and HTTP `409` `PortfolioImportConflictProblem` registered in `contracts/validate.py`. Add optional fields on `EvidenceItem` (`freshness_status`, `cache_status`, `provider_id`, `conflict_group_id`) and `Health` (`live_providers`). Never use credential-shaped field names (use `vault_ref` / `provider_binding_id`) and keep all new regex patterns RE2/Rust-`regex`-portable.
- R002: Add durable SSE event `portfolio.imported` to `contracts/events.yaml` with `durable: true`, closed `payload_schema`, and matching `entity_bindings.portfolio.imported`. Register golden examples (`contracts/examples/portfolio-import.json`, `contracts/examples/provider-status.json`) in `EXAMPLE_SCHEMA_MAP` and regenerate `apps/web/src/api/schema.d.ts` atomically.
- R003: Create `crates/terminalq-live/` (`#![forbid(unsafe_code)]`) implementing strict CSV (pure Rust RFC 4180 parser) and JSON parsers and validators for local holdings (explicit `asset_class` mapping to `cap_eligible: true/false`, symbol format, finite non-negative quantity/value, single consistent ISO currency, valid non-future `as_of` date, UTF-8 byte cap, symlink-safe reads), target-mix (`equity_pct + fixed_income_pct + cash_pct == 100.0 ± 0.1`), and watchlist files.
- R004: Fail closed on any malformed, incomplete, oversized, symlink-escaped, or unconfigured local portfolio in live mode; live mode must never read the synthetic database, substitute synthetic holdings, or fabricate missing prices. Feed validated live books directly into `terminalq-finance` for weight, cap-eligibility, and drift calculations.
- R005: Provide `tq portfolio import --file <path> [--targets <path>] [--watchlist <path>] [--mode live]` and authenticated `POST /api/v1/portfolio/imports` / `GET /api/v1/portfolio/imports/latest` persisting validated books into the isolated live SQLite store and associating them with an owner-scoped read-only `ServiceBinding` (`04-memory-services`) without granting automatic bot or room access. Support principal-scoped `idempotency_key` replay and `409 PortfolioImportConflictProblem` on conflicting reuse.
- R006: Build a shared bounded read-only HTTP transport (`rustls`-backed TLS, zero OpenSSL/unsafe native bindings) enforcing connect and total end-to-end deadlines, response UTF-8 byte caps, redirect rejection, bounded exponential retries on transient 5xx/transport failures only (never retrying 4xx auth/validation errors), and credential-free diagnostic error mapping.
- R007: Implement an auth-partitioned adapter cache keyed by `(principal_id, service_binding_id, policy_version, provider_id, canonical_query)` wired to `04-memory-services`' revocation bus so revoking a binding, changing policy, or switching principals immediately invalidates cached entries.
- R008: Author three independent, read-only, closed-schema financial adapters—Market Quote & 1y split-adjusted OHLCV (with secondary quote comparison when configured), Macro (FRED series `DGS10`, `DFF`, `DTWEXBGS`), and SEC EDGAR Filings & Earnings/Consensus (10-K/10-Q/8-K accession/section metadata and consensus estimates with >30-day staleness threshold)—emitting structured `EvidenceEnvelope` items (`observation_time`, `retrieved_at`, `freshness_status`, `cache_status`, safe credential-free `locator`, sanitized `query`) and explicit `stale`/`unavailable` degradation on faults or schema drift.
- R009: Implement a multi-source conflict detector and staleness aggregator comparing overlapping provider observations (for example EPS consensus differing across providers or stale estimates >30 days), emitting conflict-first `ProvenanceLedgerEntry` items (`status: "flag"` guaranteed in the top 3 rows, `warn` for stale/single-source, `ok` for corroborated fresh evidence) for `LedgerArtifact`, and exposing live provider readiness through `GET /api/v1/live/providers/status` and `Health.live_providers`.
- R010: Wire five-agent live Night Wire orchestration (`MARA`, `VIGIL`, `QUILL`, `LEDGER` parallel specialists → `ATLAS` Chief synthesis) to `terminalq-03-runtime`'s local Anvil router OpenAI-compatible HTTP `HarnessAdapter` over loopback `127.0.0.1` with versioned structured JSON-schema prompts (`DispatchDraft`, `LedeDraft`), disabled native tool execution, single bounded repair retry, and zero paid API spend by default (refusing external/paid destinations and stripping ambient `*_API_KEY` env vars).
- R011: Validate every live model draft before publication: reject malformed JSON, invented citations, or numerical claims that do not trace to an authorized `EvidenceEnvelope` or `terminalq-finance` calculation. Enforce `03-runtime` D003 strict completion policy for Night Wire synthesis—failing honestly with explicit missing-source/specialist diagnostics rather than publishing fabricated consensus or synthetic fallback—and support live versioned mandate re-briefing reusing fresh cached envelopes while preserving prior briefing versions.
- R012: Enforce `04-memory-services` separate read-vs-disclosure authorization and mid-run revocation barriers across live Night Wire execution: private portfolio analysis stays owner-visible until an invocation-bound disclosure approval authorizes room publication for the exact summary and audience, and revoking a `ServiceBinding` or room membership stops subsequent provider calls, cache hits, and publication immediately.
- R013: Provide an offline recorded-HTTP fault-injection and replay test suite covering provider HTTP 503 outage, slow-drip deadline timeout, HTTP 429 retry exhaustion, quote/FRED/SEC schema drift, stale timestamps, cross-provider EPS conflict surfacing, malformed/ungrounded model drafts, and proof of zero synthetic substitution in live mode.
- R014: Provide an explicit opt-in live Night Wire smoke binary (`terminalq-live-nightwire-smoke`) enforcing default-deny (`TERMINALQ_LIVE_OPT_IN=1` plus explicit capability `live-night-wire`, concrete `127.0.0.1` local Anvil router destination, `local-test-book` data scope, and `NoPaidSpend` cost boundary), executing local test-book ingestion → multi-turn live Night Wire synthesis + mandate re-briefing → grounding verification, and writing a SHA-256-bound redacted promotion evidence receipt that scrubs holdings, prompt text, and credential markers and lists all unexercised live capabilities as `unverified`.

## Architecture & Technical Constraints

Organize live ingestion, read-only financial provider adapters, conflict aggregation, live Night Wire orchestration, and the opt-in live smoke runner inside a dedicated workspace crate `crates/terminalq-live/` (`#![forbid(unsafe_code)]`, Rust edition 2024, MSRV 1.85, resolver 3). Declare all `terminalq-live` dependencies once in `T702` (`crates/terminalq-live/Cargo.toml`, using workspace-locked crates plus a pinned `reqwest` with `default-features = false, features = ["rustls-tls", "json", "gzip"]` so TLS stays pure Rust with zero OpenSSL bindings, updating `Cargo.lock` once when introducing the workspace member so subsequent tasks run cleanly under `cargo test --locked`). Parse CSV inputs with a dedicated pure-Rust RFC 4180 parser in `portfolio_ingest.rs` rather than adding unreviewed parser crates.

Preserve complete mode and storage isolation:
- Live portfolio imports persist into the isolated `live/` SQLite store via `terminalq-store`'s transactional `AtomicMutationStore` and link to owner-scoped `ServiceBinding` records from `terminalq-04-memory-services` (`vault_ref` only; OS credential brokering via `04-memory-services` keeps provider API keys out of SQLite, logs, prompts, locators, and API responses).
- Live Night Wire orchestration calls `terminalq-03-runtime`'s `LocalAnvilAdapter` (`HarnessAdapter` trait) on `127.0.0.1` with structured JSON outputs and disabled native tool execution. Ambient `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, and `GEMINI_API_KEY` environment variables are stripped and never activate paid or external destinations.
- All financial calculations (`weight_pct`, `cap_eligible`, `cap_status`, `$50`-rounded moves, `drift_pts`, cluster sums) call `crates/terminalq-finance/` (`terminalq-06-night-wire`); the LLM never owns financial arithmetic and `grounding.rs` rejects any numerical drift between model prose and `terminalq-finance` / `EvidenceEnvelope` facts.

Honor every additive `/api/v1` constraint in `contracts/validate.py` (`T701`): leave `contracts/v1-baseline.json` untouched, add only optional properties on non-locked schemas (`EvidenceItem`, `Health`), use HTTP `400 ValidationProblem` (never `422`), register `PortfolioImportConflictProblem` (HTTP `409`) in `PROBLEM_SCHEMA_SPECS` / `PROBLEM_SAFE_*` / `OPERATION_CONFLICT_VARIANTS`, register golden examples in `EXAMPLE_SCHEMA_MAP`, declare `entity_bindings.portfolio.imported`, use strictly RE2-portable regexes, and regenerate `apps/web/src/api/schema.d.ts` atomically. Keep `docs/live-verification.md` (`05-qualification:T515`) intact; document the Night Wire live smoke protocol in `docs/live-night-wire-smoke.md`.

## Features

### F001: Additive live ingestion and provider-status `/api/v1` contracts

Extend the room-native OpenAPI and SSE contracts strictly additively for local portfolio imports, evidence freshness/cache metadata, provider health, and `portfolio.imported` events.

**Requirements:** R001, R002

### F002: Schema-validated local portfolio, target-mix and watchlist ingestion

Parse, strictly validate, and persist local CSV/JSON holdings, target-mix, and watchlist books in the isolated live store via `tq portfolio import` and read-only `ServiceBinding` ownership, failing closed with zero synthetic fallback.

**Requirements:** R003, R004, R005

### F003: Independently authored read-only Market, Macro (FRED) and SEC adapters with conflict ledger

Build bounded read-only HTTP transport, auth-partitioned revocation-aware caching, closed-schema Market/FRED/SEC adapters, and cross-provider conflict/staleness aggregation feeding Night Wire's Provenance & Conflict Ledger.

**Requirements:** R006, R007, R008, R009

### F004: Live Night Wire 5-agent orchestration, consent barriers, fault fixtures and opt-in live smoke

Connect live Night Wire orchestration to the local Anvil router adapter with citation/calculation grounding, strict completion, read-vs-disclosure consent, offline outage/schema-drift replay suites, and a default-deny opt-in live smoke emitting redacted promotion evidence.

**Requirements:** R010, R011, R012, R013, R014

## Tasks

### T701: Add strictly additive live portfolio-ingestion and provider-status `/api/v1` contracts

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** contracts/openapi.yaml, contracts/events.yaml, contracts/validate.py, contracts/examples/portfolio-import.json, contracts/examples/provider-status.json, apps/web/src/api/schema.d.ts

Extend `/api/v1` and `contracts/events.yaml` strictly additively for local portfolio imports, live provider readiness, and evidence freshness/cache/conflict metadata, update `contracts/validate.py`, and regenerate `apps/web/src/api/schema.d.ts` atomically. Runs in the serialized contract wave after `03-runtime`, `04-memory-services`, and `06-night-wire` contract tasks.

**Acceptance criteria:**

- When `contracts/openapi.yaml` adds `POST /api/v1/portfolio/imports`, `GET /api/v1/portfolio/imports/latest`, and `GET /api/v1/live/providers/status` (`cookieAuth`, `Cache-Control: no-store`, `400 ValidationProblem`, `409 PortfolioImportConflictProblem`) plus optional fields on `EvidenceItem` (`freshness_status`, `cache_status`, `provider_id`, `conflict_group_id`) and `Health` (`live_providers`), and `contracts/events.yaml` adds durable `portfolio.imported` with `entity_bindings`, then `./scripts/validate-contracts` passes with `contracts/v1-baseline.json` and `BASELINE_DIGEST` untouched.
- When all new schemas and examples are validated, then every object sets `additionalProperties: false`, zero credential-shaped field names appear (`vault_ref` / `provider_binding_id` only), all new patterns are RE2/Rust-`regex`-portable, and `contracts/examples/portfolio-import.json` and `contracts/examples/provider-status.json` validate via `EXAMPLE_SCHEMA_MAP`.
- When browser types are regenerated into `apps/web/src/api/schema.d.ts`, then `npm --prefix apps/web run typecheck` passes with zero drift.

**Verification:**

- `./scripts/validate-contracts` (covers 1, 2)
- `npm --prefix apps/web run typecheck` (covers 3)

### T702: Create `terminalq-live` crate with schema-validated CSV/JSON portfolio, target-mix and watchlist ingestion

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-live/Cargo.toml, crates/terminalq-live/src/lib.rs, crates/terminalq-live/src/portfolio_ingest.rs, crates/terminalq-live/src/watchlist_ingest.rs, crates/terminalq-live/src/portfolio_store.rs, crates/terminalq-live/tests/portfolio_ingest_tdd.rs

Create the workspace-discovered `#![forbid(unsafe_code)]` `terminalq-live` crate (declaring workspace deps plus pinned `reqwest` with `rustls-tls` and refreshing `Cargo.lock` once for the new crate) with strict CSV/JSON parsers, currency/date/cap-eligibility validation, and isolated live-store persistence.

**Acceptance criteria:**

- When valid CSV or JSON holdings, target-mix, and watchlist files are ingested, then every holding maps explicitly to `cap_eligible` (`SingleNameEquity` → `true`; ETFs/cash → `false`), target-mix weights sum to `100.0 ± 0.1`, `terminalq-finance` computes exact weights/cap/drift outputs, and `portfolio_store.rs` persists the book atomically into the isolated live SQLite store via `AtomicMutationStore`.
- When a portfolio file contains malformed CSV/JSON, unknown/mixed currencies, future or invalid `as_of` dates, negative/NaN/infinite numbers, duplicate conflicting symbols, oversized payloads, or symlink escapes outside the allowed path, then ingestion fails closed with structured field-level errors and leaves committed live state unchanged.
- When live mode queries the store before any local book has been imported, then it returns an explicit unconfigured/missing-book state and never reads the synthetic store or substitutes demo holdings.

**Verification:**

- `cargo test --locked -p terminalq-live --test portfolio_ingest_tdd` (covers 1, 2, 3)

### T703: Implement `tq portfolio import` CLI verb and read-only local `ServiceBinding` registration

**Feature:** F002
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-cli/Cargo.toml, crates/terminalq-cli/src/lib.rs, crates/terminalq-cli/src/main.rs, crates/terminalq-cli/src/portfolio_import.rs, crates/terminalq-cli/tests/portfolio_import_tdd.rs
**Dependencies:** T701, T702

Add `tq portfolio import` to the `tq` binary so owners can validate and import local CSV/JSON holdings, targets, and watchlists into the live store while creating/updating an owner-scoped read-only `ServiceBinding` with zero automatic bot grants.

**Acceptance criteria:**

- When the owner runs `tq portfolio import --file <csv|json> [--targets <path>] [--watchlist <path>] --mode live`, then the CLI validates inputs, writes strictly to the isolated `live/` SQLite store, registers or refreshes the owner's read-only local `ServiceBinding` (`04-memory-services`) without granting automatic bot/room access, and prints a redacted summary excluding raw holdings values.
- When the owner passes a malformed file, mixed currencies, invalid `as_of` date, or targets `--mode synthetic`, then the command exits non-zero with actionable, credential-free field diagnostics and performs zero writes.

**Verification:**

- `cargo test --locked -p terminalq-cli --test portfolio_import_tdd` (covers 1, 2)

### T704: Build bounded HTTP transport, auth-partitioned cache and read-only Market Quote/OHLCV adapter

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-live/src/http_client.rs, crates/terminalq-live/src/cache.rs, crates/terminalq-live/src/adapters/mod.rs, crates/terminalq-live/src/adapters/market_quotes.rs, crates/terminalq-live/src/lib.rs, crates/terminalq-live/tests/market_quotes_tdd.rs
**Dependencies:** T701, T702

Implement the shared bounded `rustls` read-only HTTP client, auth-partitioned revocation-aware cache, and independently authored closed-schema Market Quote & 1y split-adjusted OHLCV adapter emitting structured `EvidenceEnvelope` observations.

**Acceptance criteria:**

- When `http_client.rs` executes read-only requests against loopback test endpoints, then it enforces connect and total end-to-end deadlines, response UTF-8 byte caps, redirect rejection, bounded exponential retries on transient 5xx/transport failures only (zero retry on 4xx), and credential-free diagnostic errors.
- When `cache.rs` stores and retrieves observations keyed by `(principal_id, service_binding_id, policy_version, provider_id, canonical_query)`, then distinct principals or policy versions never share cache entries and revoking a `ServiceBinding` immediately invalidates cached observations.
- When `market_quotes.rs` parses valid, stale, unavailable, or schema-drifted quote and 1y OHLCV payloads, then valid payloads produce `EvidenceEnvelope` items with `observation_time`, `retrieved_at`, `freshness_status`, `cache_status`, and sanitized `query`, while stale or malformed responses degrade explicitly to `stale`/`unavailable` without inventing prices.

**Verification:**

- `cargo test --locked -p terminalq-live --test market_quotes_tdd` (covers 1, 2, 3)

### T705: Build read-only Macro (FRED) and SEC EDGAR Filing/Earnings adapters

**Feature:** F003
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-live/src/adapters/fred.rs, crates/terminalq-live/src/adapters/sec_edgar.rs, crates/terminalq-live/src/adapters/mod.rs, crates/terminalq-live/tests/macro_sec_adapters_tdd.rs
**Dependencies:** T704

Implement independently authored read-only Macro (FRED) and SEC EDGAR Filing & Earnings/Consensus adapters over the shared bounded HTTP transport and auth-partitioned cache.

**Acceptance criteria:**

- When `fred.rs` retrieves configured macro series (`DGS10`, `DFF`, `DTWEXBGS`), then it validates closed-schema observation payloads, rejects non-finite values or unexpected fields, stamps `observation_time` and `retrieved_at`, flags observations outside the configured freshness window as `stale`, and strips all credentials from locators and query metadata.
- When `sec_edgar.rs` retrieves filing metadata (10-K/10-Q/8-K accession numbers, form dates, section/page locators) and consensus estimates, then it validates closed schemas, marks estimates older than 30 days as `stale`, respects bounded retries/timeouts and auth-partitioned caching, and reports explicit `unavailable` degradation on upstream outage without substituting synthetic filings.

**Verification:**

- `cargo test --locked -p terminalq-live --test macro_sec_adapters_tdd` (covers 1, 2)

### T706: Build multi-source conflict ledger aggregator and live provider health evaluator

**Feature:** F003
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-live/src/conflict_ledger.rs, crates/terminalq-live/src/provider_health.rs, crates/terminalq-live/src/lib.rs, crates/terminalq-live/tests/conflict_ledger_tdd.rs
**Dependencies:** T703, T705

Aggregate multi-provider `EvidenceEnvelope` observations into conflict-first Night Wire `LedgerArtifact` payloads and credential-free live provider readiness reports.

**Acceptance criteria:**

- When overlapping observations from multiple providers disagree (such as EPS consensus diverging by ≥`$0.01` or quote prices diverging beyond tolerance) or contain stale/single-source estimates, then `conflict_ledger.rs` emits `ProvenanceLedgerEntry` items placing every `status: "flag"` conflict row within the first 3 rows, sets `conflict_count` to the exact count of flagged rows, marks stale/single-source items `warn`, keeps baseline `entries: []`, and preserves all `evidence_ids`.
- When one or more live providers are healthy, stale, unconfigured, or unreachable, then `provider_health.rs` synthesizes a closed `ProviderHealthSummary` list for `Health.live_providers` and `/api/v1/live/providers/status` containing zero credentials, raw provider bodies, or private holdings.

**Verification:**

- `cargo test --locked -p terminalq-live --test conflict_ledger_tdd` (covers 1, 2)

### T707: Wire live Night Wire 5-agent orchestration, grounding validator and disclosure barrier

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-live/src/orchestrator.rs, crates/terminalq-live/src/prompts.rs, crates/terminalq-live/src/grounding.rs, crates/terminalq-live/src/disclosure.rs, crates/terminalq-live/src/lib.rs, crates/terminalq-live/tests/live_orchestrator_tdd.rs
**Dependencies:** T706

Wire live five-agent Night Wire convening (`MARA`, `VIGIL`, `QUILL`, `LEDGER` → `ATLAS`) and live mandate re-briefing to `terminalq-03-runtime`'s local Anvil router OpenAI-compatible HTTP `HarnessAdapter`, enforcing structured outputs, numerical/citation grounding, strict completion, read-vs-disclosure consent, and zero paid API spend.

**Acceptance criteria:**

- When live Night Wire runs against a loopback OpenAI-compatible local Anvil router endpoint (`127.0.0.1`), then `orchestrator.rs` invokes `03-runtime`'s `LocalAnvilAdapter` with versioned structured JSON-schema prompts, disabled native tool execution, stripped `*_API_KEY` env vars, and zero paid API spend, refusing any non-loopback or paid destination without explicit policy authorization.
- When a specialist or Chief draft contains an invented citation or a numerical value inconsistent with authorized `EvidenceEnvelope` observations or `terminalq-finance` calculations, then `grounding.rs` withholds the draft, permits at most one bounded repair retry with the discrepancy attached, and enforces `03-runtime` D003 strict completion (failing the synthesis honestly rather than fabricating consensus or substituting synthetic demo data).
- When `VIGIL` or `ATLAS` produces findings derived from a private `ServiceBinding` portfolio or when a binding/membership is revoked mid-run, then `disclosure.rs` keeps private findings owner-visible until an invocation-bound `04-memory-services` disclosure approval matches the exact summary and audience, blocks post-revocation calls/publication immediately, and supports live versioned mandate re-briefing reusing fresh cached envelopes while preserving prior briefing versions.

**Verification:**

- `cargo test --locked -p terminalq-live --test live_orchestrator_tdd` (covers 1, 2, 3)

### T708: Expose live portfolio import, provider-status and live Night Wire API routes in `terminalq-api`

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-api/Cargo.toml, crates/terminalq-api/src/live_portfolio.rs, crates/terminalq-api/src/live_night_wire.rs, crates/terminalq-api/src/server.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-api/tests/live_intelligence_api_tdd.rs
**Dependencies:** T707

Mount `POST /api/v1/portfolio/imports`, `GET /api/v1/portfolio/imports/latest`, `GET /api/v1/live/providers/status`, and live-mode Night Wire submission and mandate re-briefing routes in `terminalq-api` while keeping `--mode synthetic` 100% isolated and offline.

**Acceptance criteria:**

- When `--mode live` runs, then authenticated principals can import validated books via `POST /api/v1/portfolio/imports` (emitting durable `portfolio.imported` SSE frames, enforcing principal-scoped `idempotency_key` and `409 PortfolioImportConflictProblem`), inspect latest import metadata, check `/api/v1/live/providers/status` + `Health.live_providers`, and run live Night Wire submissions and mandate re-briefings over identical `/api/v1` room contracts.
- When live mode lacks an imported local portfolio or local Anvil router endpoint, then health and room routes report explicit `unconfigured`/`degraded` states and RFC 9457 problems (`Cache-Control: no-store`), never reading the synthetic store or leaking raw upstream payloads.
- When `--mode synthetic` runs, then live routes and outbound HTTP adapters remain inactive and all synthetic Night Wire tests stay 100% deterministic and offline.

**Verification:**

- `cargo test --locked -p terminalq-api --test live_intelligence_api_tdd` (covers 1, 2, 3)

### T709: Build offline recorded provider outage, schema-drift, conflict and model-fault test suite

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-live/tests/fixtures/provider_outage_503.json, crates/terminalq-live/tests/fixtures/schema_drift_quote.json, crates/terminalq-live/tests/fixtures/stale_and_conflict.json, crates/terminalq-live/tests/fixtures/malformed_model_output.json, crates/terminalq-live/tests/fault_injection_tdd.rs, crates/terminalq-live/tests/recorded_replay_tdd.rs
**Dependencies:** T707

Create a comprehensive offline recorded-HTTP test suite exercising every live provider and model fault path against controlled loopback replay servers with outbound networking blocked.

**Acceptance criteria:**

- When `fault_injection_tdd` replays HTTP 503 provider outages, slow-drip responses exceeding end-to-end deadlines, HTTP 429 rate limits exhausting bounded retries, and quote/FRED/SEC schema drift (renamed/missing fields, non-finite strings), then every adapter fails closed or degrades explicitly to `stale`/`unavailable` with redacted diagnostics and zero synthetic holdings substitution.
- When `recorded_replay_tdd` replays stale (>30-day) consensus estimates, cross-provider EPS discrepancies (`$0.04` spread), and malformed or ungrounded LLM JSON drafts, then conflicts appear in the top 3 Ledger rows with accurate `conflict_count`, repair retries run at most once, persistent grounding failures trigger honest strict-completion failure, and zero synthetic demo figures enter live snapshots.

**Verification:**

- `cargo test --locked -p terminalq-live --test fault_injection_tdd` (covers 1)
- `cargo test --locked -p terminalq-live --test recorded_replay_tdd` (covers 2)

### T710: Implement opt-in live Night Wire smoke (`TERMINALQ_LIVE_OPT_IN=1`) with redacted promotion evidence

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-live/src/live_smoke.rs, crates/terminalq-live/src/bin/terminalq-live-nightwire-smoke.rs, crates/terminalq-live/src/lib.rs, crates/terminalq-live/tests/fixtures/local_test_book.json, crates/terminalq-live/tests/live_smoke_tdd.rs, docs/live-night-wire-smoke.md
**Dependencies:** T708, T709

Ship the default-deny opt-in live Night Wire smoke binary and promotion evidence generator building on `docs/live-verification.md`, exercising local test-book ingestion and local Anvil router multi-turn synthesis + mandate re-briefing with zero paid spend.

**Acceptance criteria:**

- When default tests, CI, or an invocation lacking `TERMINALQ_LIVE_OPT_IN=1` or any required authorization dimension (`capability=live-night-wire`, concrete `127.0.0.1` local Anvil destination, `data_scope=local-test-book`, `cost=no-paid-spend`) runs, then zero sockets open, ambient `*_API_KEY` env vars are ignored, and the smoke refuses fail-closed before any adapter call.
- When invoked with `TERMINALQ_LIVE_OPT_IN=1` and explicit loopback local Anvil authorization against `local_test_book.json` (tested offline against a controlled loopback OpenAI-compatible server in `live_smoke_tdd`), then it runs ingestion → 5-agent Night Wire synthesis → mandate re-briefing → grounding check with `paid_spend_microunits: 0`.
- When the smoke completes, then it writes a SHA-256-bound redacted promotion evidence receipt recording build/contract/book digests, actual local model identity, grounding coverage, latency, `paid_spend_microunits: 0`, and explicit `unverified_capabilities` while scrubbing all raw holdings, prompt bodies, and credential markers; `docs/live-night-wire-smoke.md` documents the exact invocation and redaction contract.

**Verification:**

- `cargo test --locked -p terminalq-live --test live_smoke_tdd` (covers 1, 2, 3)

## Edge Cases & Failure Modes

- **Malformed or missing local portfolio in live mode:** Invalid CSV/JSON syntax, mixed currencies, invalid/future `as_of` dates, or target sums outside `100.0 ± 0.1` return HTTP `400 ValidationProblem` (or non-zero CLI exit) without mutating live state. An unconfigured live store never reads the synthetic database or displays demo holdings.
- **Provider outage, slow-drip timeout, or schema drift:** Upstream 503/429 failures exhaust bounded retries and transition affected observations to `unavailable`; slow-drip responses terminate at the single end-to-end deadline; renamed/missing JSON fields fail closed schema parsing rather than coercing nulls into zeros.
- **Cross-provider discrepancy and stale data:** Divergent EPS or quote observations emit `status: "flag"` entries guaranteed in the first 3 rows of `LedgerArtifact.provenance_entries`; estimates older than 30 days emit `freshness_status: "stale"` and `status: "warn"` without masquerading as current.
- **Ungrounded or malformed LLM output:** Model drafts containing invented citations or numbers diverging from `EvidenceEnvelope` / `terminalq-finance` values are withheld; at most one repair retry runs before failing the Night Wire synthesis honestly under strict completion.
- **Mid-run revocation or unapproved disclosure:** Revoking a `ServiceBinding` or room membership invalidates the auth-partitioned cache immediately and stops subsequent provider calls or publication. Private holdings analysis stays owner-only until an invocation-bound disclosure approval matches the exact content and audience.
- **Accidental external or paid API activation:** Ambient `*_API_KEY` environment variables are stripped from runtime and smoke processes; non-loopback model destinations and any non-zero paid spend budget fail closed.

## Acceptance Criteria

- When `./scripts/validate-contracts` runs after adding the live portfolio import and provider-status routes, optional `EvidenceItem`/`Health` fields, `PortfolioImportConflictProblem`, and `portfolio.imported` event, then validation succeeds with `contracts/v1-baseline.json` untouched and zero generated TypeScript drift.
- When an owner imports valid CSV/JSON holdings, targets, and watchlist via `tq portfolio import` or `POST /api/v1/portfolio/imports`, then holdings map cleanly to `cap_eligible`, persist into the isolated `live/` SQLite store under an owner-scoped read-only `ServiceBinding` with zero automatic bot grants, and malformed books fail closed without synthetic substitution.
- When the Market Quote/OHLCV, Macro (FRED), and SEC EDGAR adapters run against recorded loopback servers, then valid payloads produce timestamped `EvidenceEnvelope` items, auth-partitioned caches respect principal/binding isolation and immediate revocation, and outages/timeouts/schema drift degrade explicitly to `stale`/`unavailable`.
- When overlapping providers disagree on EPS consensus or quotes, then the conflict aggregator places every `status: "flag"` entry in the first 3 rows of `LedgerArtifact.provenance_entries` with accurate `conflict_count`.
- When live five-agent Night Wire orchestration runs against the local Anvil router over `127.0.0.1`, then structured outputs pass citation and `terminalq-finance` calculation grounding checks, ungrounded or failed required specialists fail closed under strict completion, live mandate re-briefs preserve prior briefing versions, and private portfolio findings wait for invocation-bound disclosure approval.
- When the offline fault-injection and recorded-replay suites run with outbound networking blocked, then HTTP 503, slow-drip timeouts, HTTP 429, schema drift, staleness, cross-provider conflicts, and malformed LLM outputs all pass with zero synthetic demo data leaking into live mode.
- When default CI runs, zero live sockets open and `$0.00` spend occurs; when `terminalq-live-nightwire-smoke` runs with `TERMINALQ_LIVE_OPT_IN=1` and explicit loopback local Anvil authorization against `local_test_book.json`, then it completes multi-turn synthesis + mandate re-briefing with `paid_spend_microunits: 0` and writes a SHA-256-bound redacted promotion evidence receipt listing all unexercised capabilities as `unverified`.

## Risks

- **Provider API churn and silent schema coercion:** Mitigated by closed-schema deserialization (`deny_unknown_fields` on bounded contract structs), explicit non-finite/null validation, and recorded schema-drift regression fixtures (`T709`).
- **Hallucinated financial figures from local models:** Mitigated by keeping all portfolio math in `terminalq-finance`, enforcing JSON-schema structured outputs, validating every numerical claim and citation in `grounding.rs`, and failing closed under strict completion rather than publishing unverified prose.
- **Private holdings leaking into shared context, logs, or evidence:** Mitigated by `04-memory-services` separate read-vs-disclosure consent (`disclosure.rs`), auth-partitioned caching (`cache.rs`), redacted diagnostic categories, and automated secret/holding-scrubbing assertions on promotion evidence receipts (`T710`).
- **Unintentional pay-per-token spend:** Mitigated by restricting live inference to loopback `127.0.0.1` local Anvil router endpoints, stripping ambient `*_API_KEY` env vars, and enforcing `NoPaidSpend` (`paid_spend_microunits: 0`) in both runtime guards and the opt-in live smoke gate.

## Rollout, Observability & Rollback

Keep live mode disabled by default (`--mode synthetic` remains the startup default). Roll out `terminalq-07-live-intelligence` in three gated stages after `01-foundation`, `03-runtime`, `04-memory-services`, and `06-night-wire` land:
1. **Offline live-path qualification:** Pass all unit, API, fault-injection (`T709`), and controlled-loopback smoke tests (`T710`) with outbound internet blocked.
2. **Local test-book opt-in smoke:** Run `terminalq-live-nightwire-smoke` with `TERMINALQ_LIVE_OPT_IN=1` against the local Anvil router (`127.0.0.1`) and `local_test_book.json`, archiving the SHA-256-bound redacted promotion evidence receipt.
3. **Owner-authorized personal live use:** Enable `--mode live` only after the owner imports their own local book and explicitly grants read-only `ServiceBinding` scopes to chosen bots.

Record redacted local diagnostics for import validation outcomes, provider latency/retry/cache-hit/staleness/conflict counts, grounding retry/rejection rates, disclosure approval waits, and strict-completion failures—never logging holdings, prompt text, raw provider bodies, or credential material.

On any grounding bypass, synthetic-to-live contamination, unauthorized disclosure, or unintended external request, immediately disable `--mode live` and affected provider adapters via configuration without affecting `--mode synthetic`, revoke active `ServiceBinding` grants, and preserve committed live store backups intact for inspection before recovery.

## Decisions

- D001: **Minimum viable read-only live provider set:** Launch live mode with local CSV/JSON portfolio/target/watchlist ingestion plus three independently authored read-only adapters—Market Quotes/1y OHLCV, Macro (FRED `DGS10`/`DFF`/`DTWEXBGS`), and SEC EDGAR Filings & Consensus—with zero brokerage or write access.
- D002: **Local Anvil router only with zero paid spend by default:** Live Night Wire five-agent orchestration uses `terminalq-03-runtime`'s `LocalAnvilAdapter` over loopback `127.0.0.1` OpenAI-compatible HTTP with structured JSON outputs and disabled native tool execution. Ambient `*_API_KEY` env vars are stripped and paid/external destinations remain disabled by default.
- D003: **Strict completion for live Night Wire synthesis:** Consistent with `terminalq-03-runtime` D003, live Night Wire requires all planned specialists and Chief synthesis to pass schema and grounding validation; if a required source, specialist, or Chief fails after at most one bounded repair retry, the synthesis fails honestly with explicit diagnostics rather than fabricating consensus or substituting synthetic demo data.
- D004: **Pure-Rust TLS and CSV stack:** Use `reqwest` (`default-features = false, features = ["rustls-tls", "json", "gzip"]`) for read-only HTTP/TLS and a pure-Rust RFC 4180 CSV parser inside `crates/terminalq-live/`—zero OpenSSL/unsafe native bindings and zero legacy plugin code reuse.
- D005: **Fail-closed live ingestion with zero synthetic fallback:** Live mode operates strictly against the isolated `live/` SQLite store; malformed CSV/JSON books, mixed currencies, or invalid/future `as_of` dates fail closed with field-level errors, and an empty live store reports explicit unconfigured status rather than displaying demo holdings.
- D006: **Separate read-vs-disclosure consent & auth-partitioned cache:** Importing a book creates an owner-scoped read-only `ServiceBinding` with zero automatic bot access. Private portfolio analysis stays owner-visible until an invocation-bound disclosure approval authorizes room publication for the exact summary and audience. Adapter cache keys partition on `(principal_id, service_binding_id, policy_version, provider_id, canonical_query)` and invalidate immediately on revocation.
- D007: **Conflict-first Ledger and staleness thresholds:** Cross-provider EPS spread ≥`$0.01` or quote discrepancy exceeding configured tolerance emits `status: "flag"` entries placed in the first 3 rows of `LedgerArtifact.provenance_entries`; consensus estimates older than 30 days or expired quotes/macro series emit `freshness_status: "stale"` and `status: "warn"`.
- D008: **Opt-in live smoke gate (`TERMINALQ_LIVE_OPT_IN=1`):** Default tests and CI make zero live network calls and incur `$0.00` spend. `terminalq-live-nightwire-smoke` requires `TERMINALQ_LIVE_OPT_IN=1` plus explicit capability (`live-night-wire`), concrete `127.0.0.1` local Anvil destination, `local-test-book` scope, and `NoPaidSpend` (`paid_spend_microunits: 0`), emitting a SHA-256-bound redacted promotion evidence receipt that marks all unexercised live capabilities `unverified`.
- D009: **HTTP status and additive v1 contract alignment:** New live ingestion and provider-status routes live under `/api/v1` with `cookieAuth`, `Cache-Control: no-store`, HTTP `400 ValidationProblem` (never `422`), HTTP `409 PortfolioImportConflictProblem` registered in `contracts/validate.py`, `vault_ref` / `provider_binding_id` naming (zero credential-shaped wire keys), RE2-portable regexes, and `contracts/v1-baseline.json` untouched.
