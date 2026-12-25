# TQ-025: Implement the REST backend (Phase 0 synthetic → Phase 1 live)

**Severity:** High (feature)
**Area:** backend
**Status:** Open — design complete in `backend/docs/`
**Files:** `backend/README.md`, `backend/docs/`, `contracts/openapi.yaml`, `backend/src/` (to create)

**Bottom line:** the backend design for the Night Wire desk is complete
(`backend/docs/01`–`07`): FastAPI + Pydantic v2 + SQLite (WAL) + SSE, five
agents behind an orchestrator with validators, deterministic synthetic mode,
live mode behind the same contract. Implement Phase 0 first — the full REST
surface against the three authored scenarios with zero network calls — then
Phase 1 (providers + LLM gateway).

## Phase 0 scope (synthetic, contract-complete)

- FastAPI app serving every operation in `contracts/openapi.yaml`
  (`/health`, `/desk`, `/agents`, `/portfolio`, `/mandate` GET/PATCH,
  `/starters`, `/threads` GET/POST, `/threads/{id}`, `/events` SSE).
- Deterministic synthetic orchestrator reproducing the three starter scenarios
  and the three risk-band re-brief variants (fixtures mirror
  `contracts/examples/`), including the fallback scope sheet.
- RFC 9457 problem handling, `Cache-Control: no-store`, `Host`/CORS allowlist,
  optional bearer token, idempotency keys, SSE replay (`Last-Event-ID`),
  heartbeat, revision ordering.
- SQLite models/migrations for live mode (threads, dispatches, ledger, events,
  mandate history); synthetic mode hermetic.

## Acceptance criteria

See `contracts/contract-matrix.md` §Definition of done — backend v0.1:

- [ ] All 11 operations (9 paths) implemented and schema-valid
- [ ] `contracts/validate.py` green; schemathesis contract suite green
- [ ] Synthetic determinism test reproduces `contracts/examples/thread-ready.json`
      (fixed clock/id injection) and identical output across two runs
- [ ] `PATCH /mandate` re-brief sequence test green (events ordered by revision;
      cap 10/15/22; no-op returns `rebrief.status=none`)
- [ ] SSE replay/heartbeat/ordering + `stream.reset` tests green
- [ ] Socket-blocked synthetic test passes (zero network)
- [ ] Playwright web UI suite (TQ-024 M3) green against this backend
- [ ] Live mode (Phase 1) behind `TERMINALQ_MODE=live`; opt-in live smoke green

## Notes

- Reuse `src/terminalq` providers/analytics/domain; do not re-implement core.
- Do not expose holdings/keys in responses or logs; default bind `127.0.0.1:8787`.
- Auth in dev is off; packaged/local-prod uses generated bearer token.
