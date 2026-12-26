# TQ-118: `FredMacroAdapter` Rejects Real St. Louis Fed FRED JSON Payloads & `"."` Holiday Rows

- **Severity:** `High`
- **Category:** `Bug`
- **Status:** `Open`
- **Area:** `crates/terminalq-live`
- **Discovered By:** `Finance & Live Intelligence Auditor` (`f8eb7377-e121-4345-8c2d-17ccbc32fa2d`)
- **Related:** PRD-07 live macro adapter (`crates/terminalq-live/src/adapters/fred.rs`)

## 1. Bottom Line

`FredMacroAdapter` targets `https://api.stlouisfed.org/fred/series/observations`, but its strict `#[serde(deny_unknown_fields)]` struct expects a top-level `series_id` field (which the real FRED API omits) and rejects standard FRED envelope fields (`realtime_start`, `count`, `limit`, etc.). It also fails the entire series when any bank-holiday row contains `"value": "."` instead of skipping missing-value rows.

## 2. Verified Evidence

- `crates/terminalq-live/src/adapters/fred.rs:47, 64-65` defines `DEFAULT_FRED_OBSERVATIONS_PATH = "/fred/series/observations"` and documents `https://api.stlouisfed.org`.
- `crates/terminalq-live/src/adapters/fred.rs:284-295`:
  ```rust
  #[derive(Debug, Deserialize)]
  #[serde(deny_unknown_fields)]
  struct RawFredPayload {
      series_id: String,
      ...
      observations: Vec<RawFredObservation>,
  }
  ```
- `crates/terminalq-live/src/adapters/fred.rs:480-492` returns `Err(FredParseError::SchemaDrift { ... })` whenever `trimmed == "."`.

## 3. Root Cause & Impact

100% of real St. Louis Fed FRED API responses for daily series like `DGS10` or `DTWEXBGS` fail parsing as `schema_drift_malformed_json`, breaking live macro context once adapters are wired (`TQ-106`).

## 4. Where to Adjust Code

- `crates/terminalq-live/src/adapters/fred.rs` -> `RawFredPayload` / `parse_fred_series_json` -> accept standard St. Louis Fed envelope metadata fields and make `series_id` optional (defaulting to `expected_series_id` when omitted, still rejecting a mismatched `series_id` if present).
- `crates/terminalq-live/src/adapters/fred.rs` -> `parse_fred_series_json` -> skip `"value": "."` bank-holiday rows (recording omitted-row count) and fail closed only when zero valid numeric observations remain.

## 5. Acceptance Criteria & Verification

- [ ] Fixture test feeding a verbatim St. Louis Fed `DGS10` JSON response (with `realtime_start`, `realtime_end`, `count`, `limit`, no top-level `series_id`, and one `"value": "."` row) parses cleanly and selects the latest valid numeric observation.
- [ ] A response containing only `"."` observations still fails closed.
- [ ] A response with a mismatched explicit `series_id` still fails closed.
