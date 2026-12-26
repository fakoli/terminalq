# TQ-105: Split-Brain Portfolio Persistence Makes `tq portfolio import` Invisible to `--mode live`

- **Severity:** `Critical`
- **Category:** `Integration Gap`
- **Status:** `Open`
- **Area:** `crates/terminalq-cli`, `crates/terminalq-api`, `crates/terminalq-live`
- **Discovered By:** `Finance & Live Intelligence Auditor` (`f8eb7377-e121-4345-8c2d-17ccbc32fa2d`)
- **Related:** PRD-07 live intelligence, `tq portfolio import`, `GET /api/v1/portfolio/imports/latest`

## 1. Bottom Line

`tq portfolio import` writes imported books exclusively to `home/live/store.sqlite3`, whereas `LivePortfolioService` in `terminalq-api` reads exclusively from a separate sidecar database `home/live/data/live_intelligence.sqlite3`. Consequently, CLI-imported portfolios are completely invisible to `--mode live` (`404` on latest import, `portfolio_unconfigured` in health, `503` on live Night Wire submissions), and HTTP `POST /api/v1/portfolio/imports` dual-writes both DBs with no atomic rollback.

## 2. Verified Evidence

- `crates/terminalq-cli/src/portfolio_import.rs:467-481` opens `home/live/store.sqlite3` via `LivePortfolioStore::open(&store_path)` and calls `store.import_book(request)` — never touches `live_intelligence.sqlite3`.
- `crates/terminalq-api/src/live_portfolio.rs:1296-1300` sets `sidecar_db_path: config.live_root.join("data").join("live_intelligence.sqlite3")`.
- `crates/terminalq-api/src/live_portfolio.rs:1543-1590, 1595-1611` (`latest_bundle_for_owner`, `any_live_portfolio_record`) return `None` immediately when `!self.sidecar_db_path.is_file()` and query only `live_portfolio_imports` in the sidecar DB.
- `crates/terminalq-api/src/live_portfolio.rs:2387-2553` commits `store.import_book` to `store.sqlite3` first (line 2407), then inserts into `sidecar_db_path` second (line 2500) in two separate SQLite transactions with no compensating rollback.

## 3. Root Cause & Impact

Two separate persistence stores exist for the same portfolio book without a single source of truth or reconciliation step:
1. CLI import (`tq portfolio import`) → invisible to server (`404` / `503` / `unconfigured`).
2. HTTP API import failing after the first commit → partial-commit divergence between `store.sqlite3` and `live_intelligence.sqlite3`.

## 4. Where to Adjust Code

- `crates/terminalq-api/src/live_portfolio.rs` -> `latest_bundle_for_owner` & `any_live_portfolio_record` -> read authoritatively from `LivePortfolioStore` in `live/store.sqlite3` (eliminating the duplicate `live_portfolio_imports` copy if possible), **or** share one repository helper across CLI and API writing atomically into `live/store.sqlite3`.
- `crates/terminalq-api/src/live_portfolio.rs` -> `commit_single_or_multi_owner_import` -> eliminate non-atomic two-DB writes (if a sidecar projection remains strictly necessary, reconcile from `live/store.sqlite3` on startup and on miss).

## 5. Acceptance Criteria & Verification

- [ ] Run `tq portfolio import --home $TMP --mode live --file holdings.json`, start `LivePortfolioService::from_config`, and assert `latest_bundle_for_owner` returns `Ok(Some(...))`, `GET /api/v1/portfolio/imports/latest` returns `200`, and `evaluate_health_live_providers()` marks `local_portfolio` configured.
- [ ] Verify fault injection on HTTP import never leaves `store.sqlite3` and `live_intelligence.sqlite3` out of sync.
- [ ] Run `cargo test --locked -p terminalq-cli --test portfolio_import_tdd` and `cargo test --locked -p terminalq-api --test live_intelligence_api_tdd`.
