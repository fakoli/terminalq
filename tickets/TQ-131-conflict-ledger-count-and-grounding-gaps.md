# TQ-131: `ConflictLedgerReport` Under-Reports `conflict_count` After Rollup & `grounding.rs` Suffix/Subject Gaps

- **Severity:** `Medium`
- **Category:** `Bug`
- **Status:** `Open`
- **Area:** `crates/terminalq-live`, `crates/terminalq-finance`
- **Discovered By:** `Finance & Live Intelligence Auditor` (`f8eb7377-e121-4345-8c2d-17ccbc32fa2d`)
- **Related:** PRD-06 / PRD-07 financial accuracy & grounding safety

## 1. Bottom Line

Two precision/verification bugs affect conflict ledgers and grounded live prose:
1. **Conflict rollup under-count & >3 secondary cap-breach error:** When `flagged_rows.len() > TOP_LEDGER_VISIBLE_ROWS` (`3`), `conflict_ledger.rs::compact_flagged_rows` merges rows `2..` into one rollup row and `build_provenance_ledger` sets `conflict_count = flagged.len()` (`3`) even when `report.conflicts.len() == 5`. Calling `build_provenance_ledger` directly with 5 single-name cap breaches returns `Err(TooManyFlaggedLedgerEntries)`.
2. **`grounding.rs` numeric extraction & cross-entity swapping:** `extract_numeric_tokens` skips numbers attached to alphabetic unit suffixes (`50usd`, `250pct`, `999dollars`) or underscore prefixes (`risk_29.9%`), and `find_matching_fact` matches values globally with no ticker/symbol binding (allowing `"NVDA trades at $224.18"` when `$224.18` is `AAPL`'s price).

## 2. Verified Evidence

- `crates/terminalq-live/src/conflict_ledger.rs:429-435, 1356-1375` (`compact_flagged_rows`).
- `crates/terminalq-finance/src/ledger.rs:219-243`: rejects `flagged.len() > 3` and computes `conflict_count = flagged.len()`.
- `crates/terminalq-live/src/grounding.rs:1184-1193, 1265-1272`: skips `_`-prefixed percentages and alphabetic-suffixed numbers.
- `crates/terminalq-live/src/grounding.rs:865-874`: global numeric match ignoring entity/subject.

## 3. Where to Adjust Code

- `crates/terminalq-finance/src/ledger.rs` -> `ProvenanceLedger` & `build_provenance_ledger` -> roll up overflow flagged rows internally and track true `conflict_count` separately from visible row count (keeping contract parity in `contracts/openapi.yaml`).
- `crates/terminalq-live/src/grounding.rs` -> `extract_numeric_tokens` -> parse common unit suffixes (`usd`, `eur`, `gbp`, `dollars`, `percent`, `pct`, `basis`, `x`) and avoid skipping `_`-prefixed percentages; add optional `subject: Option<String>` on `AuthorizedNumericFact` to catch single-ticker price swaps.

## 4. Acceptance Criteria & Verification

- [ ] Feed 5 conflicts into `aggregate_conflict_ledger`: assert `report.ledger.conflict_count == 5`.
- [ ] Pass 5 single-name cap breaches (20% equal-weight, `Conservative`) to `build_provenance_ledger`: assert no error.
- [ ] `extract_numeric_tokens("Target is 999dollars, 250pct, 50usd, risk_88.8%.", &auth)` extracts all 4 and rejects them as `UngroundedNumber`.
