# 02 — Domain Model

The domain rules the backend owns. Everything the UI displays as a derived fact
(cap breach, weights, verdict text, summaries) is computed here and returned
verbatim — the front end performs no domain arithmetic.

## 1. Entities

| Entity | Key fields | Notes |
|---|---|---|
| **Desk / Session** | `session_id` (`NN-XXX`, e.g. `04-C7A`), `opened_at`, `mode`, `active_thread_id`, `updated_at` | One desk per process in v1; `session_id` generated at boot, stable for the process lifetime |
| **Agent** | `id` (ATLAS, MARA, VIGIL, QUILL, LEDGER), `callsign`, `role`, `mark`, `status`, `activity` | Fixed roster in v1; status ∈ ready / reading / dissent / watching; `activity` ≤ 40 chars |
| **Holding** | `symbol`, `name?`, `weight_pct`, `last?`, `change_pct?`, `flags[]` | `last`/`change_pct` null for CASH or missing quotes; `flags` includes `cap` when the current mandate is breached |
| **Portfolio** | `as_of`, `currency`, `total_value`, `holdings[]`, `cap_status?`, `target_mix` | `as_of` = statement date; weights = value / total |
| **Target mix** | `equity_pct`, `fixed_income_pct`, `cash_pct`, `text` | Default 84 / 15 / 1 in the demo book; comes from the local targets store |
| **Mandate** | `risk_band`, `horizon`, `coverage`, `cap_pct`, `summary`, `options`, `updated_at` | The desk's configuration; drives verdict, cap status, dispatch tone |
| **Starter** | `id`, `label`, `question` | Scenario chips; 3 authored in synthetic mode |
| **Thread** | `thread_id`, `question`, `status`, `revision`, `created_at`, `updated_at`, `agent_count`, `convened_ms`, `focus_agent`, `starter_id`, `lede`, `dispatches[]`, `counts`, `ledger`, `disclaimer`, `error?` | One question per thread in v1 |
| **Lede** | `agent`, `filed_at`, `confidence`, `headline`, `body`, `verdict{stance,move,window}`, `dissent?`, `sources[]`, `foot_note` | The Chief's synthesis; filed after specialist dispatches |
| **Dispatch** | `id`, `agent`, `role`, `filed_at`, `latency_ms`, `headline`, `body`, `sources[]`, `query?`, `dissent` | One per specialist; VIGIL's may be a dissent |
| **SourceRef** | `label`, `detail` | Chip on lede/dispatch; expandable detail |
| **Ledger** | `source_count`, `conflicts`, `entries[{tag,text,status}]`, `note` | Thread-level provenance summary; flagged entries in first three |
| **Event** | `seq`, `event`, `payload`, `thread_id?`, `created_at` | Persisted for SSE replay; ordered by `seq` |

## 2. Invariants (server MUST enforce)

1. **Weights sum to 100 ± 0.1** across holdings (rounding to 1 dp). Total value
   is the sum of position market values (cash included).
2. **`cap_status` derives from the current mandate:**
   - `over_pts = weight_pct − cap_pct` (1 dp, signed)
   - `status = over` iff `over_pts > 0`; `inside` otherwise
   - `text` formats as `"{symbol} {weight}% — {over} pts over the {cap}% single-name cap"`
     when over, or `"{symbol} {weight}% — inside the {cap}% single-name cap"` when inside.
   - At most one cap flag in v1 (the largest holding); if multiple holdings exceed the
     cap, the backend flags the largest and reports the rest in the ledger.
3. **Thread state machine:** `convening → ready`; `ready → re_briefing → ready`;
   any state → `failed` (with `error` Problem). A thread in `failed` is immutable.
4. **Revision:** every persisted mutation increments `Thread.revision` by 1 in
   the same transaction; the SSE event carries the new revision.
5. **Dissent:** if any dispatch has `dissent: true`, `lede.dissent` MUST be
   non-null and point at that dispatch (`thread_dispatch_id`). Conversely, if
   `lede.dissent` is present, a matching dissent dispatch exists.
6. **Provenance:** every lede and every dispatch has ≥ 1 `SourceRef`; a ready
   thread has a non-null `ledger` with `source_count ≥ 1`; `conflicts` equals
   the count of `status: "flag"` entries; flagged entries appear in the first
   three ledger entries.
7. **Convening completeness:** a thread reaches `ready` only when
   `lede != null`, `dispatches.length == agent_count` (5 in v1), and `counts`
   matches the dispatches (`dissent` = count of `dissent: true`).
8. **Mandate coherence:** a `ready` thread's lede verdict, dispatch bodies and
   `portfolio.cap_status` were computed with the *current* mandate values. If
   the mandate changes, the thread moves to `re_briefing` until re-filed.

## 3. Mandate vocabulary (v1, fixed)

| Field | Values | Derived |
|---|---|---|
| `risk_band` | `conservative` (C) | `cap_pct = 10` |
| | `balanced` (B) | `cap_pct = 15` |
| | `active` (A) | `cap_pct = 22` |
| `horizon` | `5y` (5Y), `10y` (10Y), `20y` (15Y+) | affects commentary framing; no arithmetic |
| `coverage` | `us` (US), `usdm` (US+DM), `global` (GLOBAL) | affects commentary and ledger note |

- `summary` = `"{Label} · {cap_pct}% cap · {horizon.short} · {coverage.short}"`
  e.g. `Balanced · 15% cap · 10Y · US+DM`.
- `options` in the Mandate response mirrors this table; **the UI's select
  labels and cap values come from the server, never hardcoded**.

### Verdict policy per risk band (server-owned text)

For the demo scenario (AAPL 22.1%, $121,890.05 book):

| Band | Stance | Move | Window |
|---|---|---|---|
| Conservative (10%) | `CAP NOW` | `−12.1 pts to 10% · ≈ $14,750` | `before 06 Jan print` |
| Balanced (15%) | `HOLD & TRIM` | `−7.1 pts to 15% · ≈ $8,650` | `into strength, before 06 Jan` |
| Active (22%) | `HOLD THROUGH` | `no forced trim · cap 22%` | `re-check 07 Jan` |

Money approximation: `dollars = over_pts / 100 × total_value`, rounded to the
nearest **$50** and prefixed `≈ $` with thousands separators. Example:
`7.1 / 100 × 121,890.05 = 8,654.19 → ≈ $8,650`. Points are rounded to 1 dp
before display. (The backend, not the UI, owns these strings.)

For the drift scenario the numbers come from the same engine:
`equity_pct = equity_value / total_value × 100` rounded 1 dp; `drift_pts =
equity_pct − target_mix.equity_pct`. Demo: 93.2 − 84.0 = 9.2 pts;
`9.2% × 121,890.05 = $11,213.88 → ≈ $11,200`.

## 4. Agent roles (v1)

| Agent | Role | Reads | Produces |
|---|---|---|---|
| **ATLAS** | desk chief | all dispatches, ledger, mandate, book | the lede (verdict + synthesis), final rationale dispatch |
| **MARA** | macro strategist | FRED series (rates, policy odds, dollar) | macro dispatch |
| **VIGIL** | risk officer | local positions, price history, computed vol/beta | risk dispatch; may dissent |
| **QUILL** | research analyst | SEC filings, transcripts, consensus, news | research dispatch |
| **LEDGER** | data steward | source ledger, freshness, conflicts | provenance dispatch; ledger summary |

Agent status transitions during convening:
`ready` (idle) → `reading` (working, emits `agent.status`) → `ready` for
specialists, `dissent` for VIGIL when its dispatch is a dissent, `ready` for the
Chief after the lede. During re-brief: all → `reading` → back.

## 5. IDs, time, units

- **Session:** `NN-XXX` uppercase alphanumeric (`04-C7A`), generated once per
  process boot (e.g. day-of-year + 3 random base36 chars).
- **Thread:** `th_` + 8–32 lowercase alphanumeric; generated by the store
  (`th_` + 8 random chars). Must match `^th_[a-z0-9]{8,32}$`.
- **Dispatch:** `d_` + 4–32 lowercase alphanumeric, unique within the store.
- **Timestamps:** ISO 8601 UTC with `Z`; all stored in UTC; `filed_at` and
  `created_at` are the authoritative times; UI formats them (e.g. `22:41 UTC`).
- **Money:** numbers, 2 dp, currency from `Portfolio.currency` (USD in demo).
- **Weights/points/pct:** numbers, 1 dp, range 0–100 for weights.
- **Latency:** integer milliseconds; `convened_ms` integer or null.

## 6. Validation rules

| Input | Rule | Failure |
|---|---|---|
| `question` | 1–500 chars after trimming; non-empty | 422 `validation_failed` |
| `focus_agent` | uppercase agent id; must exist in roster | 422 (or ignore? — reject: 422) |
| `starter_id` | must exist in `/starters`; question must match its `question` in synthetic mode | 422 |
| `MandatePatch` | at least one field; values from vocabulary; no unknown fields | 422 |
| `limit` | 1–100; default 20 | 422 |
| `thread_id` | matches pattern, exists | 404 `not_found` |
| Idempotency-Key | ≤ 128 chars; same key + same body → replay; different body → 409 | 409 `idempotency_conflict` |

## 7. Synthetic mode data

Synthetic mode holds three authored scenarios exactly as in
`contracts/examples/`:

| starter_id | Question | Thread | Lede / counts |
|---|---|---|---|
| `aapl-earnings` | How exposed am I to AAPL into the earnings print? | `th_04c7a9f2` | HOLD & TRIM · 5 filed · 1 dissent |
| `portfolio-drift` | Where has the book drifted from the mandate? | e.g. `th_04c7d3b1` | REBALANCE · 5 filed · 1 dissent |
| `nvda-print` | Brief the desk on NVDA into Thursday's print. | e.g. `th_04c7e5aa` | HOLD THROUGH PRINT · 5 filed · 1 dissent |

- Scenario fixtures include full lede/dispatch/ledger payloads for **each risk
  band** (conservative/balanced/active) so a mandate PATCH is a deterministic
  re-brief, not a re-generation. The AAPL balanced variant is reproduced in
  `contracts/examples/thread-ready.json`.
- Unknown questions in synthetic mode route to the "convening scope sheet"
  fallback (five scope dispatches, `dissent: false`, `stance: SCOPE SHEET`).
- Timing fields (`latency_ms`, `convened_ms`) are fixture constants so golden
  tests are stable.
- Synthetic mode performs **zero network calls** and must not require API keys.

## 8. Out of scope (v1)

- Multiple portfolios/accounts per desk (book is a single aggregate).
- Concurrent active threads beyond the newest one (older threads remain
  readable via `GET /threads/{id}`).
- Position lots, tax-lot math, order execution.
- Multi-user auth/tenancy; watchlists separate from the book.
- Editing agents' prompts or roster from the API.
