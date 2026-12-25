# 03 — REST API Design

The contract is `contracts/openapi.yaml`. This document explains the design
decisions behind it and the behaviours the spec cannot fully express.

## 1. Principles

- **Resource-oriented.** Endpoints are nouns under `/api/v1`: `desk`, `agents`,
  `portfolio`, `mandate`, `starters`, `threads`, `events`. Verbs are HTTP methods.
- **One obvious way.** `GET` reads, `POST /threads` creates, `PATCH /mandate`
  mutates; no RPC-style action endpoints in v1.
- **Server owns derived truth.** Weights, cap status, verdict text, summaries,
  target text are computed server-side; clients render verbatim.
- **Async where the work is async.** Convening and re-briefing are asynchronous;
  mutations return immediately and changes arrive via SSE (or polling).
- **Strict HTTP semantics.** Correct status codes, `Location` on created
  resources, `application/problem+json` on errors, `Cache-Control: no-store`.
- **Versioned path, additive evolution.** `/api/v1`; additive fields are safe,
  breaking changes go to `/api/v2`.
- **Local-first security posture.** Loopback bind by default; bearer token
  optional-but-recommended when exposed outside dev; no wildcard CORS.

## 2. Resource catalogue

| Resource | Method & path | Success | Errors | Notes |
|---|---|---|---|---|
| Liveness | `GET /api/v1/health` | 200 `Health` | — | Always unauthenticated |
| Desk | `GET /api/v1/desk` | 200 `DeskState` | 500 | `session_id`, `opened_at`, `mode`, `active_thread_id` |
| Agents | `GET /api/v1/agents` | 200 `AgentRoster` | — | Roster + live statuses; refreshed by SSE `agent.status` |
| Portfolio | `GET /api/v1/portfolio` | 200 `Portfolio` | 503 (store/provider unavailable in live) | Cap status computed from current mandate |
| Mandate | `GET /api/v1/mandate` | 200 `Mandate` | — | Includes `options` vocabulary |
| Mandate | `PATCH /api/v1/mandate` | 200 `MandateUpdateResponse` | 400, 422 | Triggers async re-brief when effective change |
| Starters | `GET /api/v1/starters` | 200 `Starters` | — | 3 demo starters in synthetic mode |
| Threads | `GET /api/v1/threads` | 200 `ThreadList` | 422 (bad cursor/limit) | `status`, `limit` (1–100, default 20), `cursor` |
| Threads | `POST /api/v1/threads` | 201 `Thread` + `Location` | 400, 409, 422, 503 | Returns `convening`; work continues async |
| Thread | `GET /api/v1/threads/{id}` | 200 `Thread` | 404 | Partial while convening/re-briefing |
| Events | `GET /api/v1/events` | 200 `text/event-stream` | 503 | `thread_id` filter, `Last-Event-ID` replay |

Headers:

- All responses: `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`.
- All success bodies: `Content-Type: application/json; charset=utf-8` except
  `GET /events` (`text/event-stream`) and problem responses
  (`application/problem+json`).
- `Location` on `POST /threads`: `/api/v1/threads/{thread_id}`.
- `Idempotency-Key` (optional header) on `POST /threads`; server stores
  `(key, request_hash) → response` for 10 minutes. Same key + same body →
  replay original 201 with same body. Same key + different body → 409
  `idempotency_conflict`.
- Auth (when enabled): `Authorization: Bearer <token>` on every route except
  `/health`. Missing/invalid → 401 `Problem(code=unavailable? no — see below)`.
  *OpenAPI note:* 401/`WWW-Authenticate` is not listed per operation because
  auth is deployment-specific in v1; the backend's auth middleware adds it. A
  future contract revision will declare `securitySchemes.bearerAuth`.

## 3. Flows

### 3.1 First paint

```
GET /desk → 200
if active_thread_id: GET /threads/{id} → 200 Thread
GET /agents, /portfolio, /mandate, /starters (parallel) → 200
GET /events (SSE) — open
```

The UI renders the shell from `/desk` + `/agents`, the book from `/portfolio`
+ `/mandate`, the chips from `/starters`, and the wire from the thread. If no
active thread exists the UI shows the empty/welcome state (no question, ask bar
focused). A missing `portfolio` (503) renders a degraded book panel with the
problem detail — it must not blank the screen.

### 3.2 Creating a thread (ask the desk)

```
POST /api/v1/threads
{"question": "How exposed am I to AAPL into the earnings print?", "starter_id": "aapl-earnings"}

→ 201 Created
Location: /api/v1/threads/th_04c7a9f2
{
  "thread_id": "th_04c7a9f2",
  "question": "...",
  "status": "convening",
  "revision": 0,
  "agent_count": 5,
  "lede": null,
  "dispatches": [],
  "counts": {"filed": 0, "dissent": 0},
  "ledger": null,
  "disclaimer": "...",
  "error": null
}
```

Then the server runs the convening pipeline and emits, in order:

1. `thread.created` (rev 0) — optional if the 201 already delivered it; emit for
   other connected clients.
2. `agent.status` × agents (`reading`), statuses per roster.
3. `dispatch.filed` for each specialist (rev increments; filing order:
   MARA → VIGIL → QUILL → LEDGER → ATLAS rationale in synthetic mode; live mode
   order = completion order, tie-break by roster order).
4. `lede.filed` (rev), `ledger.updated` (rev).
5. `thread.status` `ready` with `convened_ms` (rev = final).

`GET /threads/{id}` returns the same state at any point. The response to
`POST /threads` is complete enough for the client to render the question and
start the convening animation without an extra GET.

**Failures:** if the orchestrator cannot produce a lede, the thread becomes
`failed` with `error` a `Problem` (`code=thread_failed`), event
`thread.status` `failed`, and the UI shows a retry affordance: `POST
/threads/{id}/retry` is **future work**; in v1 the user re-asks.

### 3.3 Mandate change and re-brief

```
PATCH /api/v1/mandate
{"risk_band": "conservative"}

→ 200 MandateUpdateResponse
{"mandate": {...cap_pct: 10...}, "rebrief": {"thread_id": "th_04c7a9f2", "status": "queued"}}
```

Server rules:

1. Validate against vocabulary; unknown field → 422; invalid value → 422.
2. If values unchanged → `rebrief: {thread_id: null, status: "none"}` (or active
   thread id with status none? contract allows null) and emit `mandate.updated`
   only. **Use `status: "none"` with `thread_id: null`** for no-op.
3. If changed: persist, recompute cap/portfolio cap_status, emit
   `mandate.updated` with updated mandate + queued rebrief, set active thread
   `status: re_briefing` (rev++), emit `thread.status`. Then re-brief:
   - The server re-runs the Chief's synthesis and the mandate-dependent parts of
     the affected dispatches (synthetic: swap scenario fixture for the new band;
     live: re-invoke agents with the new mandate context and the same sources
     unless a source is stale).
   - It emits new `agent.status` (`reading` then final), `lede.filed`,
     `dispatch.filed` (for re-filed dispatches only; dispatches not affected by
     mandate may be re-emitted with new revision or omitted — **decision**:
     re-emit all five so clients can replace the thread atomically and revisions
     stay simple), `ledger.updated`, `thread.status` `ready`.
   - `revision` continues from the previous value (no reset).
4. Client behaviour: on `mandate.updated`, re-fetch `GET /portfolio` (cap flag
   text changes) and `GET /mandate` (or use event payload); on `thread.status`
   `re_briefing`, show re-brief animation; on `lede.filed`/`thread.status`
   `ready`, render new content.

Ordering guarantee: for a given `thread_id`, events arrive in ascending
`revision`. A client that has seen revision N can ignore any event with
revision ≤ N.

### 3.4 Events stream

Request:

```
GET /api/v1/events?thread_id=th_04c7a9f2
Accept: text/event-stream
Last-Event-ID: 418
```

Frame format:

```
id: 419
event: dispatch.filed
data: {"thread_id":"th_04c7a9f2","revision":4,"dispatch":{...}}

: ping
```

- `id` is a monotonically increasing integer persisted with the event row.
- Heartbeat: `: ping` every ≤ 15 s.
- Reconnect: client sends `Last-Event-ID`; server replays events with
  `seq > Last-Event-ID` (filtered by `thread_id` if given, but always including
  `mandate.updated`/`session.updated`? Contract says mandate/session events are
  unfiltered — so with `thread_id` they still arrive). Replay window ≥ 24 h /
  10,000 events. If replay can't be satisfied, send
  `event: stream.reset` + `{"reason":"replay_unavailable"}` and continue live;
  client re-fetches state.
- Backpressure: drop oldest queued events per connection? No — bound per-client
  queue; if a slow client overflows, close connection (client reconnects with
  `Last-Event-ID`).
- Server sends `retry: 3000` at connect to set client reconnect delay.

### 3.5 Polling fallback

Every SSE consumer must keep a polling fallback: while a thread is `convening`
or `re_briefing`, poll `GET /threads/{id}` every 1 s (or per event lag); on
`ready`/`failed`, stop. The front end can ship polling first and add SSE in the
same milestone; both are in the contract.

## 4. Error model (RFC 9457)

```json
{
  "type": "about:blank",
  "title": "Request validation failed",
  "status": 422,
  "detail": "1 field failed validation.",
  "instance": "/api/v1/threads",
  "code": "validation_failed",
  "errors": [
    {"loc": ["body", "question"], "msg": "String should have at least 1 character", "type": "string_too_short"}
  ]
}
```

Rules:

- `type` may be `about:blank` in v1; future custom URIs allowed.
- `title` is a short human title; `detail` is user-safe (no internals).
- `code` is the stable machine discriminator; the UI maps codes to messages.
- `status` matches the HTTP status.
- Validation errors include `errors` with JSON-Pointer-ish `loc` arrays
  (`body`/`path`/`query`/`header`, then field).
- Never include stack traces, file paths, provider payloads or secrets.
- Status mapping:

| HTTP | `code` | When |
|---|---|---|
| 400 | `bad_request` | malformed JSON / missing body |
| 401 | — (future) | auth required/invalid |
| 404 | `not_found` | unknown thread or starter |
| 409 | `idempotency_conflict` | key reused with different body |
| 422 | `validation_failed` | schema/business validation |
| 503 | `unavailable` / `upstream_failure` | store unavailable, provider outage in live mode preventing a required read |
| 500 | `internal` | unexpected |
| (in thread) | `thread_failed` | orchestrator could not produce a lede |

## 5. Concurrency and state

- **Single active thread:** `desk.active_thread_id` points at the newest
  created/opened thread; older threads stay readable. Creating a new thread
  switches the active pointer and emits `session.updated`.
- **One in-flight convening per thread.** Re-brief requests are coalesced: if a
  second `PATCH /mandate` arrives while re-briefing, the latest mandate wins and
  a single re-brief runs with it; revisions keep increasing.
- **Concurrent POSTs** are allowed; each gets its own thread. The UI's active
  pointer follows the latest `session.updated`.
- **Idempotency** as above; **optimistic concurrency** is not needed in v1
  (single user), but `revision` gives clients a cheap staleness check.
- **Transactions:** a thread mutation + revision bump + event insert are one
  SQLite transaction; the event bus publishes only after commit.

## 6. Versioning and compatibility

- Path prefix `/api/v1`; OpenAPI `version: 0.1.0` evolves independently.
- **Additive-only within v1:** new optional response fields, new event types,
  new endpoints under `/api/v1`. Clients MUST ignore unknown fields and unknown
  event names.
- Removing/renaming fields, changing enums, changing required fields → `/api/v2`.
- Deprecation: `Deprecation`/`Sunset` headers in headers? (optional, HTTP
  standard RFC 8594) for deprecated operations; at least one minor version
  notice in `contracts/CHANGELOG.md` (add when v1.1 exists).

## 7. What is intentionally not REST-queryable in v1

- **Agent filter** (`?agent=VIGIL`): the UI filters `Thread.dispatches`
  client-side; adding server-side filtering is additive later.
- **Follow-up questions:** a thread = one question. A follow-up creates a new
  thread in v1; future `POST /threads/{id}/followups` will append.
- **Writes to the book / mandate targets:** ingest stays in the CLI/store layer
  for now; a future `POST /portfolio/imports` would be additive.
- **Token streaming / partial prose:** dispatches arrive whole; streaming
  tokens is not in the contract.

## 8. Live mode differences (same contract)

| Area | Synthetic | Live |
|---|---|---|
| Sources | authored fixtures | provider registry + cache, provenance |
| Timing | constant | real (agents may take seconds) |
| Starters | 3 demo starters | suggested from the current book (backend-defined) |
| Failure | none (except deliberate tests) | partial failures in ledger/warnings; `thread.failed` if no lede |
| `/health` | ok | degraded if required provider/store is down |
| Network | none | calls providers with existing rate limits/caching |

The contract surface does not change between modes; only data and timing do.
