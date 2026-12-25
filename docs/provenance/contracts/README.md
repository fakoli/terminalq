# TerminalQ API Contracts

**The contract between the TerminalQ web UI and the TerminalQ REST backend.**

This directory is the source of truth for the interface. The backend MUST fulfil
it; the front end is developed and tested against it before the backend exists
(see `frontend/docs/06-web-ui-plan.md`).

| File | Purpose |
|---|---|
| `openapi.yaml` | OpenAPI 3.1 spec: 11 operations on 9 paths, 43 schemas, SSE event payloads, RFC 9457 errors. |
| `examples/` | 19 golden payloads, each validated against its component schema; usable as MSW/Playwright fixtures. |
| `examples/events.stream.txt` | Example SSE framing (`id`, `event`, `data`, heartbeat). |
| `contract-matrix.md` | UI capability → endpoints → fields → obligations (MUST/SHOULD) → test. |
| `validate.py` | Validates the spec and every example against it (run in CI). |

## Validate

```bash
uv run --with openapi-spec-validator --with jsonschema --with pyyaml --with referencing \
  python contracts/validate.py
```

Current state: OpenAPI 3.1.0 valid; 19/19 examples validate; 0 failures.

## Surface at a glance

Base URL `/api/v1` (default `http://127.0.0.1:8787`). All timestamps UTC ISO
8601 with `Z`. Errors are `application/problem+json` (RFC 9457) with a stable
`code`. Every response sets `Cache-Control: no-store`.

| Method | Path | Purpose |
|---|---|---|
| GET | `/health` | liveness, version, mode (`synthetic` \| `live`) |
| GET | `/desk` | session id, opened time, active thread |
| GET | `/agents` | roster: 5 agents, status dot + activity line |
| GET | `/portfolio` | book, weights, cap status, target mix |
| GET | `/mandate` | mandate in force + select options + cap |
| PATCH | `/mandate` | change mandate; queues re-brief of active thread |
| GET | `/starters` | scenario-chip questions |
| GET | `/threads` | recent threads (cursor paginated) |
| POST | `/threads` | ask a question; 201 + Location, convenes async |
| GET | `/threads/{thread_id}` | thread: lede, dispatches, counts, ledger |
| GET | `/events` | SSE stream; `Last-Event-ID` replay, 15s heartbeat |

Not in v1 (documented in backend design as future): auth flows (local token only
at deployment), follow-up questions in one thread, portfolio ingest/write APIs,
agent configuration, exports.

## Event stream (SSE)

`GET /api/v1/events` — `text/event-stream`. Each frame has `id:` (monotonic
sequence), `event:`, `data:` (JSON), blank line; `: ping` heartbeat ≤ 15s.

| Event | Data schema | Emitted when |
|---|---|---|
| `session.updated` | `EventSessionUpdated` | active thread changes, session opens |
| `agent.status` | `EventAgentStatus` | an agent moves ready/reading/dissent/watching |
| `thread.created` | `EventThreadCreated` | `POST /threads` creates a thread |
| `dispatch.filed` | `EventDispatchFiled` | a specialist dispatch is persisted |
| `lede.filed` | `EventLedeFiled` | the Chief files/re-files the lede |
| `ledger.updated` | `EventLedgerUpdated` | the thread's source ledger changes |
| `thread.status` | `EventThreadStatus` | convening → ready / re_briefing / failed |
| `mandate.updated` | `EventMandateUpdated` | `PATCH /mandate` accepted |

Ordering: per-thread events arrive in ascending `revision`. On reconnect with
`Last-Event-ID`, the server replays missed events (≥ 24h or 10,000 events
retained) then resumes live; if replay is unavailable it sends
`event: stream.reset` with `{"reason":"replay_unavailable"}` and the client
re-fetches state. Clients may always fall back to `GET /threads/{id}` polling.

## Example flows

### First paint

```
GET /desk        -> 200 DeskState (active_thread_id = th_04c7a9f2 or null)
GET /agents      -> 200 AgentRoster
GET /portfolio   -> 200 Portfolio
GET /mandate     -> 200 Mandate
GET /starters    -> 200 Starters
GET /threads/th_... (if active_thread_id) -> 200 Thread
GET /events      -> SSE connection opened
```

### Ask a question

1. `POST /threads` `{"question": "...", "starter_id": "aapl-earnings"}`
   → `201 Created`, `Location: /api/v1/threads/th_04c7a9f2`, body `Thread`
   with `status: "convening"`, `lede: null`, `dispatches: []`, `revision: 0`.
2. SSE: `thread.created` → `agent.status` ×5 (`reading`) → `dispatch.filed` ×4
   (MARA, VIGIL, QUILL, LEDGER; order may vary; VIGIL has `dissent: true`) →
   `lede.filed` → `ledger.updated` → `thread.status` `ready` with
   `convened_ms`.
3. The client can also poll `GET /threads/{id}`; the ready state is identical to
   `examples/thread-ready.json`.

### Change the mandate

1. `PATCH /mandate` `{"risk_band": "conservative"}`
   → `200` `MandateUpdateResponse`: `mandate.cap_pct` becomes 10, `summary`
   updates, `rebrief: {"thread_id": "th_04c7a9f2", "status": "queued"}`.
2. SSE `mandate.updated` → client re-fetches `GET /portfolio` (cap_status text
   changes) → `thread.status` `re_briefing` → `lede.filed` / `dispatch.filed`
   with incremented `revision` → `thread.status` `ready`.
3. Re-briefed lede reflects the new cap (`CAP, THEN REBALANCE`, `≈ $14,750`),
   and the book flag reads `AAPL 22.1% — 12.1 pts over the 10% single-name cap`.

## Conventions

- **Money** numbers rounded to 2 dp; **weights** 0–100 rounded to 1 dp;
  **points** = percentage points rounded to 1 dp. Server owns all derived text
  (`CapStatus.text`, `TargetMix.text`, `Mandate.summary`, `Verdict.*`,
  `Lede.foot_note`); the UI must render them verbatim.
- **IDs:** session `NN-XXX` (e.g. `04-C7A`); thread `th_` + 8–32 lowercase
  alphanumerics; dispatch `d_` + 4–32 lowercase alphanumerics; agent uppercase
  callsign (`ATLAS`, `MARA`, `VIGIL`, `QUILL`, `LEDGER`).
- **Synthetic mode is deterministic.** Same question + starter → same thread,
  same dispatch order, same text, no network. Web-UI tests run against it.
- **Problem details.** 400/404/409/422/503/500 all return `Problem` with
  `code` in `validation_failed | bad_request | not_found | conflict |
  idempotency_conflict | unavailable | upstream_failure | thread_failed |
  internal`. `detail` is safe to show to the user; stack traces stay in logs.
- **Versioning.** Additive fields are allowed in v1; removals/renames require
  `/api/v2`. Generated client types are checked into the front end.

## How the backend uses this

1. Generate/validate Pydantic models from `openapi.yaml` (or hand-write and
   test equivalence in `backend/tests/contract/`).
2. Serve every operation; `GET /health` first.
3. Run `contracts/validate.py` in CI and property-based contract tests
   (schemathesis) against the app.
4. Run the web UI's Playwright suite against `TERMINALQ_MODE=synthetic`; the
   suite reuses `contracts/examples/` as expectations.
