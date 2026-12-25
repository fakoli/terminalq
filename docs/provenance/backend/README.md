# TerminalQ Backend — REST service design

**Status:** design complete (v0.1), implementation not started.
The REST contract this backend must fulfil is `contracts/openapi.yaml`.

## Read in this order

| # | Doc | What it settles |
|---|---|---|
| 1 | [docs/01-architecture.md](docs/01-architecture.md) | Stack, modules, runtime modes, request lifecycle, reuse of `src/terminalq` |
| 2 | [docs/02-domain-model.md](docs/02-domain-model.md) | Entities, invariants, mandate tables, derivations, IDs, rounding |
| 3 | [docs/03-rest-api-design.md](docs/03-rest-api-design.md) | Resource model, flows, SSE, errors, concurrency, versioning |
| 4 | [docs/04-agent-orchestration.md](docs/04-agent-orchestration.md) | The five agents, the filing pipeline, validators, LLM use, synthetic mode |
| 5 | [docs/05-persistence.md](docs/05-persistence.md) | SQLite schema sketch, event log, migrations, retention |
| 6 | [docs/06-security-and-config.md](docs/06-security-and-config.md) | Local binding, token auth, CORS, privacy, configuration table |
| 7 | [docs/07-testing-and-contracts.md](docs/07-testing-and-contracts.md) | Contract-first workflow, test layers, CI gates, traceability |

Related:

- `contracts/` — OpenAPI 3.1 spec, 19 validated example payloads, contract matrix
- `frontend/docs/` — UI spec, component model, data requirements, web UI plan
- `docs/redesign.md` — product/architecture direction (domain core, provenance envelope, provider registry)
- `docs/research/` — Bloomberg research that informed the design language and AI design patterns

## Proposed layout

```
backend/
  docs/                        this design
  src/terminalq_api/
    main.py                    FastAPI app factory, middleware, lifecycle
    settings.py                typed settings (env + config file)
    api/                       routers: health, desk, agents, portfolio, mandate, starters, threads, events
    schemas/                   Pydantic DTOs mirroring contracts/openapi.yaml
    services/                  desk_service, portfolio_service, mandate_service, thread_service
    agents/                    roster, orchestrator, prompts, validators, llm gateway
    events/                    in-process event bus, SSE streaming, replay
    store/                     SQLite schema, migrations, repositories
  tests/
    contract/                  spec conformance, schemathesis, golden fixtures
    unit/                      domain math, validators, state machines
    integration/               API + SSE + store in synthetic mode
  pyproject.toml               (implementation phase)
```

## What this service is — and is not

- **Is:** the local REST+SSE backend for the Night Wire web UI (and, later, the packaged desktop app). It owns the domain state (book, mandate, threads, dispatches, ledger), runs the five-agent desk, and exposes exactly the contract in `contracts/openapi.yaml`.
- **Is not:** the MCP stdio server (`src/terminalq/server.py`) — both share the same core (store, providers, analytics, domain), but the MCP tooll surface and the REST surface are separate adapters over that core.
- **Is not:** a public multi-tenant service. v1 is single-user, loopback-bound, with token auth when enabled. Multi-user/hosted is explicitly out of scope.

## Phase 0 (synthetic backend) goal

Implement the full REST surface against the three authored scenarios with **no
network calls**, deterministic output that reproduces `contracts/examples/`
byte-for-byte (modulo ids/timestamps in the fixture set), serving the web UI
end-to-end. Live mode (providers + LLM) is Phase 1 and swaps the synthetic
orchestrator for real agents behind the same contract.
