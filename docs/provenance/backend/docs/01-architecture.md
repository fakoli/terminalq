# 01 — Architecture

## 1. Goals

1. Fulfil `contracts/openapi.yaml` exactly (REST resources + SSE).
2. Serve the web UI locally with low latency and strong determinism for testing.
3. Reuse the TerminalQ core: portfolio data, providers, analytics already
   specified in `docs/redesign.md`.
4. Keep the desk's intelligence (agent orchestration, provenance, validation)
   behind services so the REST layer stays thin.
5. Make the live/synthetic switch a configuration detail, not a code fork.

## 2. Constraints and assumptions

| Constraint | Consequence |
|---|---|
| Single-user, local-first | Bind `127.0.0.1:8787`; SQLite; no distributed queue; one process |
| Web UI first, desktop app later | Plain HTTP + SSE; no native IPC; token auth works for both browser and packaged sidecar |
| Deterministic tests | Synthetic mode has authored scenarios and no network; clock/id generators injectable |
| Reuse existing Python core | Same uv workspace, Python 3.11, Pydantic v2 |
| Contract-first | OpenAPI drives DTOs and tests; UI can be built before backend |
| Provenance is mandatory | Every dispatch/lede carries source refs; ledger persisted and replayable |

## 3. Stack (recommendation)

| Concern | Choice | Why |
|---|---|---|
| HTTP framework | **FastAPI** | Canonical Python REST, Pydantic v2, OpenAPI, async, SSE via `StreamingResponse` |
| ASGI server | **Uvicorn** | Standard with FastAPI; single process, one worker |
| Validation / DTOs | **Pydantic v2** | Mirrors the OpenAPI schemas; same models used for contract tests |
| Persistence | **SQLite (WAL)** via **SQLAlchemy 2.0 Core** + **Alembic** | Zero-dependency single-file store; proper migrations; sync DB in threadpool is sufficient for local workload |
| Streaming | SSE (`text/event-stream`) via `StreamingResponse` + in-process event bus | Contract requires SSE; no WebSocket dependency; works through browsers and test clients |
| HTTP client | existing `httpx` providers (live mode) | Already rate-limited, cached, schema-contracted in the redesign |
| Agents (live) | thin `LLMGateway` around the configured model provider (existing Anvil router / local model) with **structured output** + deterministic templates fallback | Model-agnostic; testable; keeps prompts versioned in code |
| Tests | `pytest`, `httpx.AsyncClient`, `openapi-spec-validator`, `schemathesis`, Playwright (UI) | Contract + property + E2E coverage |
| Packaging | `uv` package `terminalq-api` importing `terminalq` | Same toolchain as the rest of the repo |

Alternatives considered: Django REST Framework (heavier, sync-first, admin not
needed), Node/Fastify (splits language from core providers), Litestar (fine but
less familiar). FastAPI is the canonical fit.

## 4. Container view

```
┌──────────────────────────┐        ┌────────────────────────────┐
│ Browser / packaged app   │        │  MCP clients (Claude Code, │
│ Night Wire web UI        │        │  CLI, ...)                 │
└───────────┬──────────────┘        └───────────────┬────────────┘
            │ REST + SSE                          │ stdio MCP
            ▼                                     ▼
┌──────────────────────────────────┐    ┌──────────────────────────┐
│  terminalq_api (FastAPI)         │    │  terminalq.server (MCP)  │
│  api/ → services/ → domain/      │    │  thin tool adapters      │
│  agents/ (orchestrator)          │    └─────────────┬────────────┘
│  events/ (bus + SSE)             │                  │
└───────────┬──────────────────────┘                  │
            │                                         │
            ▼                                         ▼
┌──────────────────────────────────────────────────────────────────┐
│  Shared core (src/terminalq)                                     │
│  domain (positions, mandate, verdict rules)                      │
│  store (SQLite: book, mandate, threads, events, audit)           │
│  providers (finnhub, fred, edgar, yahoo, polygon, coingecko,     │
│            search; capability registry, cache, rate limit)       │
│  analytics (valuation, allocation, drift, risk, RSU)             │
└──────────────────────────────────────────────────────────────────┘
```

The REST service adds: resource/HTTP semantics, SSE, agent orchestration, and
its own persistence for threads/dispatches/events (in the same SQLite database
as core, namespaced by tables). It does **not** re-implement provider logic or
portfolio math.

## 5. Module responsibilities

### `api/` (transport)
- Routers per resource: `health.py`, `desk.py`, `agents.py`, `portfolio.py`,
  `mandate.py`, `starters.py`, `threads.py`, `events.py`.
- Request/response Pydantic models in `schemas/` generated/mirrored from
  `contracts/openapi.yaml` (CI checks drift).
- Error handlers produce RFC 9457 `Problem`; validation errors map to
  `code=validation_failed` with `errors[]`.
- Middleware: request id, `Cache-Control: no-store`, `X-Content-Type-Options:
  nosniff`, optional bearer auth, CORS allowlist.

### `services/` (use cases)
- `DeskService`: session identity/opened_at, active thread pointer, mode.
- `PortfolioService`: load book from store, compute weights/total/cap_status
  using the current mandate, attach target mix.
- `MandateService`: read/patch mandate; recompute derived values; queue a
  re-brief of the active thread; emit events.
- `ThreadService`: create thread, orchestrate convening, persist dispatches/
  lede/ledger, bump revision, emit events; handle re-brief; list/get.
- Services own transactions; they never touch HTTP types.

### `agents/` (desk intelligence)
- `roster.py`: the five v1 agents with ids, roles, marks, tool scopes.
- `orchestrator.py`: convene pipeline (see doc 04).
- `prompts/`: versioned prompt templates per agent and for the Chief synthesis.
- `validators.py`: number-provenance check, mandate/verdict coherence, dissent
  enforcement.
- `llm.py`: `LLMGateway` protocol + router-backed implementation + deterministic
  template gateway for synthetic mode.

### `events/` (change notification)
- `EventBus`: in-process pub/sub with monotonic sequence assigned at persist
  time; write-through to `events` table; subscriber queues per SSE connection.
- `sse.py`: formats frames, heartbeats, `Last-Event-ID` replay, `stream.reset`.

### `store/` (persistence)
- SQLite connection management (one writer, WAL), migrations (Alembic),
  repositories for desks, holdings, mandates, threads, dispatches, ledger,
  events, idempotency keys.
- Owns UTC timestamps and transaction boundaries.

## 6. Modes

| Mode | Value | Behaviour |
|---|---|---|
| Synthetic (default for dev/CI) | `TERMINALQ_MODE=synthetic` | Authored scenarios from `contracts/examples/`-equivalent fixtures. No network. Deterministic order/text/timing fields. `/starters` returns the three demo starters. UI shows `SYNTHETIC DEMO`. |
| Live | `TERMINALQ_MODE=live` | Providers + analytics + agents produce real content. `/starters` derived from current book. UI shows `LIVE`. Same contract. Missing capability degrades per matrix. |

A `Mode` enum in `settings.py`; services receive the orchestrator for the mode
through dependency injection. Tests run synthetic; live has opt-in smoke.

## 7. Request lifecycle (example: POST /threads)

```
Client            FastAPI router        ThreadService          Orchestrator          Store/EventBus
  │──POST /threads──▶│ validate body ───▶│ create thread row ─────│                        │
  │◀──201 Thread ────│◀─ convening state─│─ emit thread.created ─▶│                        │
  │                  │                   │─ spawn background ─────▶│ run desk pipeline      │
  │                  │                   │                        │ dispatch.filed × n     │──persist + event──▶│
  │◀────────────────── SSE events (same connection /events) ──────│ lede.filed             │
  │                  │                   │                        │ thread.status ready    │
  │──GET /threads/id─▶│ read model ──────▶│ assemble Thread ───────│                        │
```

- `POST /threads` must respond **without waiting** for agents. The background
  task runs in the app's event loop (or a bounded threadpool); on shutdown,
  unfinished threads are marked `failed` with `code=thread_failed` (or resumed
  on next boot — design choice: mark failed once, UI can retry).
- Revision discipline: every persisted change to a thread increments
  `revision` in the same transaction as the write, then publishes the event
  carrying that revision. SSE guarantees per-thread ascending revision.

## 8. Error handling

- Domain/service exceptions map to `Problem` via a small exception hierarchy:
  `NotFound`, `ValidationProblem`, `Conflict`, `Unavailable`, `UpstreamFailure`,
  `ThreadFailed`.
- Unhandled exceptions → 500 `Problem(code=internal)`; log stack + request id;
  never leak internals.
- Provider failures in live mode are recorded on the thread's ledger/warnings
  and can downgrade confidence; the thread only becomes `failed` if no lede can
  be produced.

## 9. Observability

- Structured JSON logs to stderr (MCP stdio hygiene rule applies only to the
  MCP server; this process logs to stderr/files): request id, route, latency,
  thread id, agent, provider call outcome. No holdings/keys.
- Health endpoint reports `status: ok|degraded`, version, mode. Optional
  extension (future): capability warnings.
- Metrics (optional): per-thread convene time, event lag, provider calls.

## 10. Decisions log

| # | Decision | Rationale |
|---|---|---|
| B1 | FastAPI + Pydantic v2 | canonical Python REST, contract alignment, SSE support |
| B2 | SQLite (same DB as core), sync via threadpool | local single-user; zero ops; WAL concurrency adequate |
| B3 | REST resources + SSE (no WebSocket) | contract, simplicity, testability |
| B4 | Synthetic mode as first-class deterministic backend | web UI built/tested before live providers exist |
| B5 | Agents behind a service-level orchestrator with validators | keep narrative/provenance trustworthy; swappable LLM |
| B6 | No auth in dev; bearer token generated for packaged/local-prod runs | local-first while safe to expose to one browser |
| B7 | Same Python package tree (`src/terminalq` + `backend/src/terminalq_api`) | reuse core, single toolchain |
