# TQ-132: `portfolio_ingest.rs` Drops Fractional Shares & Omits `shares` from Digest; `valuation.rs` Hardcodes `$`/100

- **Severity:** `Medium`
- **Category:** `Defect`
- **Status:** `Open`
- **Area:** `crates/terminalq-live`, `crates/terminalq-finance`
- **Discovered By:** `Finance & Live Intelligence Auditor` (`f8eb7377-e121-4345-8c2d-17ccbc32fa2d`)
- **Related:** `tq portfolio import`, `crates/terminalq-finance/src/valuation.rs`

## 1. Bottom Line

1. `portfolio_ingest.rs::optional_u64_shares` silently returns `None` for fractional quantities (e.g., `10.5` ETF shares) while still computing `market_value = qty * price`.
2. `compute_book_digest` omits `shares` from `content_sha256`, so re-importing a book after a stock split or share correction with identical `market_value` produces the exact same digest and is silently dropped as an idempotent replay.
3. `VALID_ISO_CURRENCIES` accepts `EUR`, `GBP`, `CHF`, `JPY`, etc., yet `valuation.rs` hardcodes `$` and divides integer minor units by `100` (wrong symbol for non-USD and 100× scale error for zero-decimal `JPY`).

## 2. Verified Evidence

- `crates/terminalq-live/src/portfolio_ingest.rs:1076-1085` (`optional_u64_shares`), `1221` (fractional float market value), `1775-1800` (`compute_book_digest` omitting `shares`).
- `crates/terminalq-cli/src/portfolio_import.rs:403-411` (`derive_cli_idempotency_key` relies on `content_sha256`).
- `crates/terminalq-finance/src/valuation.rs:235-253` (`format_usd_cents`, `format_usd_whole`) & `portfolio_ingest.rs:26-30` (`VALID_ISO_CURRENCIES`).

## 3. Where to Adjust Code

- `crates/terminalq-live/src/portfolio_ingest.rs` -> `compute_book_digest` -> include `shares` in the canonical digest hash.
- `crates/terminalq-live/src/portfolio_ingest.rs` -> `finalize_portfolio_book` -> reject fractional shares fail-closed with a `ValidationIssue` or persist scaled integer micro-shares instead of silently dropping to `None`.
- `crates/terminalq-finance/src/valuation.rs` -> pass currency code and minor-unit exponent (`0` for `JPY`, `2` for `USD`/`EUR`/`GBP`), or restrict `VALID_ISO_CURRENCIES` to `USD` until currency-aware formatting lands.

## 4. Acceptance Criteria & Verification

- [ ] Two portfolios differing only in `shares: 10` vs `shares: 20` (same `market_value`) produce distinct `content_sha256` digests.
- [ ] Fractional `shares: 10.5` is either explicitly rejected or accurately retained (never silently `None`).
- [ ] `JPY` portfolio displays `¥` / zero decimals without 100× scaling distortion.
