# 04 — Data Requirements

What the front end needs from the backend, mapped to the REST contract. This
is the bridge between the UI spec and `contracts/openapi.yaml`; the obligation
matrix is `contracts/contract-matrix.md`.

## 1. Reads vs writes

| Endpoint | Used by | When |
|---|---|---|
| `GET /api/v1/health` | app boot, diagnostics | boot / retry |
| `GET /api/v1/desk` | masthead, session footer, active thread | boot; on `session.updated` |
| `GET /api/v1/agents` | desk rail roster | boot; updated by `agent.status` |
| `GET /api/v1/portfolio` | book table, cap flag, target line | boot; after `mandate.updated`; manual refresh |
| `GET /api/v1/mandate` | mandate panel (values + options), header | boot; after `PATCH` or `mandate.updated` |
| `GET /api/v1/starters` | scenario chips | boot |
| `GET /api/v1/threads` | optional history view (not in v1 UI) | not required for the mockup |
| `GET /api/v1/threads/{id}` | the wire (question, lede, dispatches, ledger) | boot if active; polling fallback; force refresh |
| `POST /api/v1/threads` | ask bar, scenario chips | user asks |
| `PATCH /api/v1/mandate` | mandate selects | user changes a mandate field |
| `GET /api/v1/events` | live updates | app boot, one connection |

## 2. Field-by-field requirements

### DeskState (masthead, session footer)
| Field | UI use | Required |
|---|---|---|
| `session_id` | `SESS {id}` in masthead; desk footer | MUST |
| `opened_at` | `opened HH:MM UTC` (static) | MUST |
| `mode` | badge text (`SYNTHETIC DEMO` vs `LIVE`), hint right text | MUST |
| `active_thread_id` | which thread to load into the wire; null → idle state | MUST (nullable) |
| `updated_at` | cache freshness only | MUST |

### AgentRoster (desk rail)
| Field | UI use |
|---|---|
| `agents[]` (id, callsign, role, mark, status, activity) | mark tile, callsign, italic role, status dot, activity line |
| `updated_at` | cache freshness |

Constraints the UI relies on: 5 agents in v1 (order as returned), ids match
dispatch `agent` values, `activity` short enough for one line (the server
guarantees ≤ 40 chars; the UI truncates only as a safety net). Status mapping:
`ready` green, `reading` amber pulsing, `dissent` red, `watching` dim.

### Portfolio (book panel)
| Field | UI use |
|---|---|
| `as_of` (date) | header `22 Dec` formatting |
| `currency` | prefix for money (USD → `$`) |
| `total_value` | header `$121,890.05` |
| `holdings[].symbol` | row label; click fills ask |
| `holdings[].weight_pct` | `WEIGHT` cell `22.1%` |
| `holdings[].last` | `LAST` cell; null → `—` |
| `holdings[].change_pct` | `CHG` cell with sign; null → `—`; positive green, negative red |
| `cap_status.text` | the amber/green flag line verbatim |
| `cap_status.status` | class (`over` amber / `inside` green) |
| `target_mix.text` | target line verbatim |

The UI must **not** compute weights, totals, cap overage or text: those are
server outputs derived from the current mandate. On mandate change the client
re-fetches `/portfolio` to get the updated `cap_status`.

### Mandate (mandate panel)
| Field | UI use |
|---|---|
| `risk_band`, `horizon`, `coverage` | selected values of the three selects |
| `cap_pct` | header `Balanced · 15%` (with label from options) |
| `summary` | summary line verbatim |
| `options.risk_bands[]` (`value`,`label`,`short`,`cap_pct`) | Risk band select options; header label lookup |
| `options.horizons[]` (`value`,`label`,`short`) | Horizon select options |
| `options.coverages[]` (`value`,`label`,`short`) | Coverage select options |
| `updated_at` | cache freshness |

Options MUST be server-driven: the app must render labels/caps from this
payload, not from a hardcoded table. `MandatePatch` sends only the changed
field; response `rebrief.status` tells whether a re-brief was queued.

### Starters
`starters[].id` (active chip + `starter_id` on create), `label` (chip text),
`question` (sent to `POST /threads`). Max 6; three in synthetic mode. If empty,
hide chips.

### Thread (wire)
| Field | UI use |
|---|---|
| `thread_id` | wire top bar `THREAD {id}`; route/refresh key |
| `question` | question block |
| `status` | convening/ready/re_briefing/failed states, animations, meta copy |
| `created_at` | meta `filed HH:MM:SS UTC` |
| `agent_count` | meta `{n} agents convened` |
| `convened_ms` | meta elapsed seconds (`ms/1000`, 1 dp); null → `convening…` |
| `revision` | event staleness guard (ignore ≤ last revision) |
| `focus_agent` | initial filter when the thread is loaded (UI may still clear it) |
| `starter_id` | active scenario chip |
| `counts.filed` / `counts.dissent` | stack header, all-dispatches row |
| `ledger` | ledger panel (nullable while convening) |
| `disclaimer` | available for export/footer use (v1 UI shows `ledger.note`; disclaimer retained for future copy) |
| `error` (Problem\|null) | `ThreadErrorCard` when failed |
| `lede` (Lede\|null) |lede card; null while convening |
| `dispatches[]` | dispatch stack; ordered by server |

### Lede
`agent`, `filed_at`, `confidence` → slug row; `headline`, `body`; `verdict`
{stance, move, window} → verdict strip; `dissent` → dissent line;
`sources[]` → source chips; `foot_note` → footer. All text rendered verbatim
(escaped as text); money values include non-breaking opportunities the UI must
not break inside (the UI inserts `\u00A0` between `≈` and `$` if not already
present — purely typographic, not data change).

### Dispatch
`id` (React key + replace-by-id), `agent` (node mark lookup + filter),
`role` (slug), `filed_at` + `latency_ms` (meta), `headline`, `body`,
`sources[]` (chips), `query` (nullable; toggle hidden when null), `dissent`
(flag, tint, node colour).

### Ledger
`source_count` + `conflicts` (header), `entries[]` (tag, text, status; first 3
visible by default, flagged entries guaranteed in first three), `note` (rail
bottom).

### Events (SSE)
The UI needs the event names/payloads listed in `contracts/README.md` §Event
stream. All state must also be recoverable by GET (polling fallback); events
are a change notification layer, not the only source of truth.

## 3. Not needed from the backend (client-side only)

- Agent filter state (unless optionally reflected by `focus_agent`).
- Expanded/collapsed source chips, query blocks, ledger list.
- Ask input value, submitting spinner state, inline validation message.
- Animation and flash flags.
- Triggering a re-brief is server-side; the client only sends `PATCH`.
- Any arithmetic (weights, cap points, move dollars, totals, elapsed seconds
  is the only derived display value the UI formats from `convened_ms` /
  `latency_ms`, which are provided).

## 4. Non-functional requirements the UI depends on

| Requirement | Why |
|---|---|
| Responses < 150 ms p95 on loopback (synthetic) | first paint should feel instant; skeletons < 50 ms flash undesirable |
| `POST /threads` returns within 500 ms (before orchestration) | the ask bar should confirm immediately; the wire then animates |
| SSE event latency < 250 ms after persistence | filing animation tracks actual work |
| Deterministic synthetic mode | Playwright + MSW expectations, screenshot parity |
| Stable IDs across GET/SSE | keying/replacement without flicker |
| `Cache-Control: no-store` | no stale book/thread on refresh |
| RFC 9457 with safe `detail` | every panel's error copy |
| CORS allowlist for dev origin | Vite dev server at :5173 |
| Auth token optional via `VITE_API_TOKEN` | dev without auth; packaged with bearer |
| `mode` in desk/health | badge and hint text, synthetic vs live |

## 5. Missing-capability handling

| Situation | API signal | UI response |
|---|---|---|
| Portfolio read fails (live provider outage) | `503 Problem(code=unavailable/upstream_failure)` | Book panel shows ProblemCard; rest of shell works; retry button |
| Mandate PATCH validation fails | `422 Problem(code=validation_failed)` | inline problem, revert select |
| Thread cannot be produced | `Thread.status=failed`, `Thread.error=Problem(code=thread_failed)` | ThreadErrorCard; ask bar usable |
| SSE drops | connection error / `stream.reset` | silent polling fallback / full refetch |
| No active thread | `desk.active_thread_id=null` | Empty desk state |
| Unknown starter | `422` on POST | inline problem in ask zone (chips highlight is cleared) |

## 6. Traceability

`contracts/contract-matrix.md` carries the ID-level map (capability → endpoint
→ fields → obligation → test). This document is the front-end view of the same
mapping; if a field is needed that is not in `contracts/openapi.yaml`, add it
to the spec + example first (additive change), then to this table.
