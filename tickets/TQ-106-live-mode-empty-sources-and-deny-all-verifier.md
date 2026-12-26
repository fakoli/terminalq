# TQ-106: Production `--mode live` Hardcodes `EmptyLiveObservationSource`, `DenyAllDisclosureVerifier`, and Empty Provider Registry

- **Severity:** `Critical`
- **Category:** `Integration Gap`
- **Status:** `Open`
- **Area:** `crates/terminalq-api`, `crates/terminalq-live`, `crates/terminalq-cli`
- **Discovered By:** `Finance & Live Intelligence Auditor` (`f8eb7377-e121-4345-8c2d-17ccbc32fa2d`)
- **Related:** PRD-07 live intelligence, `crates/terminalq-live/src/adapters/*`, `crates/terminalq-live/src/disclosure.rs`

## 1. Bottom Line

In production `tq start --mode live`, `server.rs` and `live_night_wire.rs` hardcode `EmptyLiveObservationSource`, `DenyAllDisclosureVerifier`, and an empty `LiveProviderRegistry`. None of the three live adapters (`MarketQuotesAdapter`, `FredMacroAdapter`, `SecEdgarAdapter`) or `SqliteDisclosureVerifier` are ever constructed outside `tests/` — meaning live mode fetches zero market/macro/filing data and permanently denies every approved room disclosure.

## 2. Verified Evidence

- `crates/terminalq-api/src/server.rs:816-821` calls `LivePortfolioService::from_config(&config, live.clone())` and `LiveNightWireService::from_portfolio(live_portfolio.clone())`.
- `crates/terminalq-api/src/live_night_wire.rs:318-327` passes `Arc::new(EmptyLiveObservationSource)`.
- `crates/terminalq-api/src/live_night_wire.rs:423-447` (`build_default_orchestrator`) constructs:
  ```rust
  let barrier = Arc::new(DisclosureBarrier::new(
      Arc::clone(portfolio.revocation_bus()),
      Arc::new(DenyAllDisclosureVerifier),
  ));
  ```
- `crates/terminalq-api/src/live_portfolio.rs:1147-1182` marks `market_quotes`, `fred_macro`, and `sec_edgar` unconditionally `unconfigured` (`provider_unconfigured`) unless `registry.overrides` is populated; no production code invokes `with_registry`, the adapters, or `SqliteDisclosureVerifier`.
- `build_default_orchestrator` never configures `local_router_auth_header` or reads a live model ID override (`DEFAULT_LIVE_MODEL_ID = "anvil/llm.primary"` at `live_night_wire.rs:85`).

## 3. Root Cause & Impact

PRD-07 adapters and disclosure verification were unit- and integration-tested via injected mocks without wiring a production composition root in `server.rs` + config schema (`config.toml`). Operators enabling `--mode live` cannot pull quotes/macro/SEC filings, cannot override the model ID or router auth header ref, and cannot share owner-approved disclosures inside rooms.

## 4. Where to Adjust Code

- `crates/terminalq-api/src/config.rs` & `crates/terminalq-cli/src/config.rs` -> parse opt-in `[live]` / `[live.providers.*]` settings from `home/live/config.toml` (model ID, secret-ref name for router auth, adapter endpoints, enabled flags — zero literal keys in config).
- `crates/terminalq-api/src/server.rs` -> `router_with_optional_services` -> wire `SqliteDisclosureVerifier::open_with_consumption_db(...)` (dedicated DB under `home/live/data/`) instead of `DenyAllDisclosureVerifier`, and build a real `LiveObservationSource` backed by configured `MarketQuotesAdapter`, `FredMacroAdapter`, and `SecEdgarAdapter` instances.
- `crates/terminalq-api/src/live_portfolio.rs` -> update `LiveProviderRegistry` status from actual configured adapters/fetches rather than hardcoding `unconfigured`.

## 5. Acceptance Criteria & Verification

- [ ] Loopback live integration test via `router_with_auth_and_services` (`Mode::Live`): configure mock quote/FRED/SEC/Anvil loopback servers and an approved SQLite `disclosure_proposals` row.
- [ ] Assert `GET /api/v1/live/providers/status` reflects configured provider readiness (not unconditionally `unconfigured`).
- [ ] Assert `POST /api/v1/rooms/{id}/submissions` fetches live observations and honors the approved SQLite disclosure via `SqliteDisclosureVerifier` while still denying unapproved or revoked disclosures.
- [ ] Keep default synthetic mode 100% network-blocked and credential-free.
