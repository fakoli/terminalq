# 07 — Testing and Contracts

How the backend proves it fulfils `contracts/openapi.yaml`, and how the web UI
is built against the contract before the backend exists.

## 1. Contract-first workflow

1. Change `contracts/openapi.yaml` first. Run:
   `uv run --with openapi-spec-validator --with jsonschema --with pyyaml --with referencing python contracts/validate.py`
2. Update/add `contracts/examples/*.json` and the matrix row in
   `contracts/contract-matrix.md`. Examples must validate.
3. Regenerate front-end types (`openapi-typescript contracts/openapi.yaml …` —
   planned `frontend/app/src/api/schema.d.ts`). The UI compiles against the
   generated types; fixtures in `examples/` feed MSW.
4. Implement/adjust backend FastAPI models and handlers until contract tests
   pass. Backend Pydantic models are checked against the spec (a test compares
   OpenAPI schemas to generated JSON schema from Pydantic, or vice versa).
5. Never edit the contract in the backend code only; the spec is the source of
   truth. Additive changes → bump `info.version` (e.g. 0.1.0 → 0.2.0).

## 2. Test layers

| Layer | Tooling | What it proves | Speed |
|---|---|---|---|
| Contract static | `contracts/validate.py`, `openapi-spec-validator` | spec valid, examples conform, all mapped | <1 s |
| Contract dynamic | **`schemathesis`** against the FastAPI app (in synthetic mode) | every operation/response conforms; status codes correct; schemas honoured | seconds |
| Unit | pytest | domain math (weights sum, cap status, over_pts, verdict text, rounding), validators, id/clock injection, state machine | ms |
| Integration | pytest + `httpx.AsyncClient` (ASGITransport) + in-memory/temp SQLite | full flows: POST thread → SSE sequence → ready; PATCH mandate → re-brief; idempotency; 404/422 problems | seconds |
| SSE | pytest async client reading stream | framing, heartbeat, ordering by revision, `Last-Event-ID` replay, `stream.reset` | seconds |
| Determinism | pytest JSON snapshot | synthetic mode reproduces `contracts/examples/thread-ready.json` (ids/timestamps via fixed clock) and identical output across two runs | ms |
| E2E UI | Playwright against web UI + backend `TERMINALQ_MODE=synthetic` | the mockup's interactions: scenario chips, mandate re-brief, filter, chips, query toggle, fallback | minutes |
| Live smoke (opt-in) | pytest marked `live`, skipped in default CI | real providers + LLM gateway produce a valid thread; keys present | slow/network |
| Front-end component | Vitest + React Testing Library + MSW (fixtures from `examples/`) | components render states, keyboard, a11y roles; API client handles problems/SSE | seconds |

## 3. Contract tests detail

- **Static:** `contracts/validate.py` → 0 failures. Also assert every path has
  an `operationId`, and `GET /health` exists. (Already in validate.py.)
- **Dynamic (schemathesis):** run in synthetic mode; it generates requests from
  the spec. Stateful flows need seeding (create thread then GET). Configure:
  - checks: `all` (status codes, response schema, content-type)
  - `--hypothesis-max-examples 20` in CI for speed; nightly full
  - exclude `/events` from fuzzing (streaming) and test it explicitly.
- **Golden fixtures:** in synthetic mode, for each of the three starters:
  - `POST /threads` → id shape, status convening, Location header
  - collect SSE until `thread.status: ready` (with timeout)
  - `GET /threads/{id}` → deep-compare against a normalized golden (ignore
    server-assigned ids/timestamps or freeze clock/id generator)
  - `GET /agents`, `/portfolio`, `/mandate`, `/starters` → compare to fixtures
- **Mandate re-brief sequence test:**
  `PATCH {risk_band: conservative}` → assert response cap 10, summary; assert
  SSE order: `mandate.updated` → `thread.status(re_briefing)` → `lede.filed`
  with stance `CAP, THEN REBALANCE` + move `≈ $14,750` → `thread.status(ready)`.
  Then `GET /portfolio` → cap_status `10` and text `12.1 pts over`.
  No-op patch → `rebrief.status == "none"` (thread stays `ready`, no thread
  events).
- **SSE replay test:** open stream, record event ids; drop connection, reconnect
  with `Last-Event-ID`; assert no duplicates/gaps and ordering by revision.
  Simulate pruned log → assert `stream.reset`.
- **Error tests:** 404 thread; 422 question empty/too long; 409 idempotency
  conflict; 400 malformed JSON; 500 injected bug returns `problem+json` with
  `code: internal` and no stack trace.
- **Mode isolation test:** synthetic mode with all provider env vars unset and
  network blocked (monkeypatch socket) still works; live mode is not required
  for default test run.

## 4. Determinism details

- Injectables: `Clock` (now()), `IdGenerator` (thread/dispatch ids), `Latency`
  source (fixture constants in synthetic mode). Tests use a fixed clock so
  timestamps match `contracts/examples`.
- SSE test timing: use `await asyncio.sleep(0)` between steps or a fake event
  bus; no wall-clock sleeps in unit/integration tests beyond tiny timeouts.
- A determinism test runs the same synthetic question twice and asserts byte
  equality after normalizing ids (or exact equality with fixed generators).

## 5. CI matrix (planned)

```
# contract
uv run --with ... python contracts/validate.py
# backend
cd backend && uv run pytest -q                    # unit + integration + contract + SSE
uv run schemathesis run ../contracts/openapi.yaml --app=... --checks=all
# frontend
cd frontend/app && npm ci && npm run typecheck && npm run test && npm run build
npx playwright test                               # against terminalq-api --mode synthetic
# lint
ruff check src backend && ruff format --check
```

Live smoke is a separate opt-in job/local command (`pytest -m live`), not on
every PR; it requires keys and network.

## 6. Definition of done per phase

**Backend Phase 0 (synthetic, contract-complete):**
- [ ] FastAPI app exposes all 11 operations (9 paths) exactly as spec
- [ ] `contracts/validate.py` and schemathesis green
- [ ] synthetic determinism test reproduces the three starter threads (AAPL
      golden in `thread-ready.json`; drift/NVDA authored equivalents)
- [ ] SSE replay/heartbeat/ordering tests green; poll fallback works
- [ ] mandate PATCH re-brief sequence test green
- [ ] errors RFC 9457 with codes; 404/422/409 covered
- [ ] no network calls in synthetic mode (socket-blocked test)
- [ ] `GET /health` + local bind + Host allowlist + CORS tests
- [ ] Playwright web UI suite green against this backend

**Backend Phase 1 (live):**
- [ ] provider registry wired for quote/portfolio, macro, filings, news
- [ ] LLM gateway integration with structured outputs + TemplateGateway fallback
- [ ] validators enforced; provenance guaranteed; failures yield thread.failed
      or ledger warnings per matrix
- [ ] capability warnings in `/health` (additive contract change)
- [ ] live smoke green locally; no secrets in responses/logs

## 7. Traceability

`contracts/contract-matrix.md` is the bidirectional map: every UI capability row
names the endpoints/fields and a contract test. When implementing a backend
handler, its matrix rows must be covered by at least one automated test; when
adding a UI behaviour, add a matrix row and a fixture first. CI gap: a small
test can parse the matrix for uncovered row IDs (future).
