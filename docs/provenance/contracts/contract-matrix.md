# Contract Matrix — UI capability → API → obligation → test

Every capability in the Night Wire mockup (`frontend/mockups/night-wire.html`)
is traced to the REST surface that must fulfil it. If a row is not green, the
corresponding UI behaviour cannot ship.

## Feature matrix

| # | UI capability (front end) | Endpoint(s) / events | Schema fields | Server-owned rules | Contract test |
|---|---|---|---|---|---|
| 1 | Masthead: `TerminalQ`, environment badge (`SYNTHETIC DEMO` vs live), session id, "opened" time | `GET /desk`; SSE `session.updated` | `DeskState.session_id`, `opened_at`, `mode`, `active_thread_id`, `updated_at` | session id format `NN-XXX`; `mode=synthetic` implies deterministic data + synthetic badge | `desk.json`; synthetic run twice → identical |
| 2 | Desk roster: 5 agents, mark, callsign, italic role, status dot, activity line, legend | `GET /agents`; SSE `agent.status` | `AgentRoster.agents[]`: `id`, `callsign`, `role`, `mark`, `status`, `activity` | v1 roster is exactly ATLAS, MARA, VIGIL, QUILL, LEDGER; `activity` ≤ 40 chars (no wrap); `VIGIL.status=dissent` while a dissent dispatch exists | `agents.json`; state transition events |
| 3 | Question line + meta (`filed … · 5 agents convened … · 0.9s`) | `GET /threads/{id}`; SSE `thread.created` | `Thread.question`, `created_at`, `agent_count`, `convened_ms`, `status` | `convened_ms` null until ready; `agent_count` = agents convened (5 in v1); question 1–500 chars | `thread-convening.json` → `thread-ready.json` |
| 4 | Lede card: slug (agent/role/confidence/stamp), headline, body, verdict strip (stance/move/window), foot note | `GET /threads/{id}`; SSE `lede.filed` | `Thread.lede`: `agent`, `filed_at`, `confidence`, `headline`, `body`, `verdict{stance,move,window}`, `sources[]`, `foot_note` | lede is `null` until filed; `verdict` recomputed for the active mandate; all numbers trace to a source; no lede without sources | `thread-ready.json`; schema + required fields |
| 5 | Dissent line in the lede (red tag + text + "VIGIL dissents") | `Thread.lede.dissent` | `Dissent.agent`, `text`, `thread_dispatch_id` | when any dispatch has `dissent: true`, lede `dissent` MUST be non-null and reference that dispatch; dissent agent is VIGIL in v1 | `thread-ready.json` cross-check |
| 6 | Dispatch stack: rail node, agent/role slug, filed time + latency, optional DISSENT flag, headline, body, source chips, `Show query` | `Thread.dispatches[]`; SSE `dispatch.filed` | `Dispatch`: `id`, `agent`, `role`, `filed_at`, `latency_ms`, `headline`, `body`, `sources[]`, `query`, `dissent` | dispatch ids unique; order = filing order; `dissent: true` ⇒ agent VIGIL; `query` may be null; each dispatch has ≥1 source; body uses mandate-resolved numbers | `thread-ready.json`; ordering + uniqueness checks |
| 7 | Source chips (expand detail), provenance ledger, conflict flag, synthetic note | `Thread.ledger`; SSE `ledger.updated`; `SourceRef` on lede/dispatch | `Ledger.source_count`, `conflicts`, `entries[{tag,text,status}]`, `note`; `SourceRef{label,detail}` | flagged (`status: "flag"`) entries MUST appear within the first three entries; `conflicts` = count of flagged entries; `note` appears in synthetic mode | `thread-ready.json` ledger checks |
| 8 | Scenario chips (3) | `GET /starters` | `Starters.starters[]`: `id`, `label`, `question` | synthetic mode returns the 3 demo starters exactly (aapl-earnings, portfolio-drift, nvda-print); label ≤ 24 chars | `starters.json`; deterministic |
| 9 | Ask bar: submit question, `/` focus, Esc clears filter, `@agent` mention | `POST /threads`; SSE; `GET /threads/{id}` | `ThreadCreateRequest{question, focus_agent?, starter_id?}` → `201` `Thread` | 201 + `Location`; body status `convening`; validation 422 problem; duplicate Idempotency-Key returns original; `starter_id` must exist (404/422) | `thread-create-request.json`, `thread-convening.json`, `problem-validation.json` |
| 10 | Mandate panel: three selects populated from server, summary line, change re-briefs | `GET /mandate`, `PATCH /mandate`; SSE `mandate.updated` | `Mandate{risk_band,horizon,coverage,cap_pct,summary,options,updated_at}`; `MandatePatch`; `MandateUpdateResponse{mandate,rebrief}` | options + labels MUST come from server; cap mapping fixed: conservative 10 / balanced 15 / active 22; PATCH with real change ⇒ `rebrief.status="queued"`, `thread.status="re_briefing"`, re-filed lede/dispatches, `revision` increments; no-op PATCH ⇒ `status="none"` and no re-brief events | `mandate.json`, `mandate-patch.json`, `mandate-update-response.json`; event sequence |
| 11 | Book table: weight/last/change, cap flag line, target mix | `GET /portfolio` (re-fetch after `mandate.updated`) | `Portfolio{as_of,currency,total_value,holdings[],cap_status,target_mix}`; `Holding{symbol,weight_pct,last,change_pct,flags}`; `CapStatus{...text}`; `TargetMix{...text}` | weights sum to 100 ±0.1; `cap_status` derived from current mandate; `over_pts = weight_pct - cap_pct`; `status=over` iff `over_pts > 0`; null `last`/`change_pct` for CASH; text returned verbatim | `portfolio.json`; arithmetic invariant tests |
| 12 | Agent filter (click roster / @mention) | none (client-side filter of `Thread.dispatches`) + `focus_agent` on create | `Thread.focus_agent`; dispatch `agent` | server echoes `focus_agent`; filtering itself is a pure client interaction | UI test; optional `GET /threads/{id}?agent=` is future work |
| 13 | Re-brief animation / status | SSE `thread.status` (`re_briefing` then `ready`), `lede.filed`, `dispatch.filed` | `Thread.revision`, `status`, `updated_at` | `revision` increases by 1 on every persisted change; per-thread event order = ascending revision | event-order contract test |
| 14 | SSE connection, reconnect, fallback polling | `GET /events`, `Last-Event-ID` | Event schemas `Event*` | monotonic `id:`; `: ping` ≤ 15s; replay from `Last-Event-ID`; `stream.reset` when replay unavailable | SSE integration test (connect, drop, reconnect) |
| 15 | Error handling in every panel | any endpoint | `Problem{type,title,status,detail,code,errors?,retry_after?}` | `application/problem+json`; `code` from fixed enum; `detail` user-safe; no secrets/stack traces | `problem-not-found.json`, `problem-validation.json` |
| 16 | Synthetic vs live mode | `GET /health`, `GET /desk` | `mode` enum; `Health.status` | synthetic: no network, identical outputs; live: provider errors surface as warnings/`status: degraded` or thread `failed` with `Thread.error` | deterministic replay test; live smoke (opt-in) |

## Backend obligations (MUST)

1. **Contract conformance.** Every operation, header, status code, content type
   and schema in `openapi.yaml` is implemented and validated in CI.
2. **One source of derived truth.** Cap status, weights, over-points, verdict
   numbers/text, mandate summary and target text are computed server-side and
   returned verbatim. The UI performs no domain arithmetic.
3. **Async convening.** `POST /threads` returns `201` in `convening` state; the
   desk files dispatches and the lede asynchronously; `status` reaches `ready`
   (or `failed` with a `Problem` in `Thread.error`). Every persisted change
   bumps `Thread.revision` and emits an event in revision order.
4. **Mandate re-brief.** A real `PATCH /mandate` re-briefs the active thread:
   events `mandate.updated` → `thread.status(re_briefing)` → re-filed lede and
   affected dispatches (recomputed for the new cap) → `thread.status(ready)`,
   with incremented revisions. A no-op patch returns `rebrief.status="none"`.
5. **Deterministic synthetic mode.** `mode=synthetic` reproduces the three
   authored scenarios exactly (text, order, timing fields may be fixture
   constants), with zero network calls. `GET /starters` returns those three.
6. **Provenance.** Every dispatch and lede carries ≥ 1 source chip with label
   and detail; every thread carries a ledger whose flagged entries appear in
   the first three entries; the lede carries a `dissent` whenever a dissent
   dispatch exists.
7. **Errors.** RFC 9457 `application/problem+json` with a `code` from the enum;
   422 includes per-field `errors`; 404 for unknown threads/starters; 409 for
   Idempotency-Key conflicts on a different body.
8. **SSE.** Heartbeat ≤ 15s; monotonic event ids; `Last-Event-ID` replay (≥ 24h
   / 10,000 events); `event: stream.reset` on unavailable replay; optional
   `thread_id` filter; mandate/session events unfiltered.
9. **Privacy & local binding.** Default listen `127.0.0.1:8787`; no holdings,
   keys or chat text in logs; no secrets in API responses or URLs; when auth is
   enabled every request (except `/health`) requires `Authorization: Bearer`.
10. **Response hygiene.** `Cache-Control: no-store`, `X-Content-Type-Options:
    nosniff`; JSON UTF-8; timestamps UTC `Z`.

## Backend obligations (SHOULD)

- Idempotency-Key honoured for `POST /threads` (10-minute window), optional
  for `PATCH /mandate`.
- Cursor pagination on `GET /threads`; stable ordering newest-first.
- Structured logs with request id + thread id; per-thread timing metrics.
- Provider failures in live mode degrade rather than crash: affected dispatch
  missing + `Thread.error`/`ledger` note; thread still reaches `ready` if the
  lede can be written, `failed` otherwise.
- OpenAPI 3.1 served at `/api/v1/openapi.json` and Swagger UI at `/api/v1/docs`
  in dev builds.

## Definition of done — backend v0.1 (synthetic)

- [ ] `GET /health`, `/desk`, `/agents`, `/portfolio`, `/mandate`, `/starters` implemented and schema-valid
- [ ] `PATCH /mandate` re-brief flow with events; cap recomputation verified
- [ ] `POST /threads` + `GET /threads/{id}` + `GET /threads` implemented for the three authored scenarios
- [ ] `GET /events` SSE with replay, heartbeat, thread ordering
- [ ] All `contracts/examples/` payloads reproduced exactly by the synthetic backend
- [ ] `contracts/validate.py` green in CI; schemathesis contract suite green
- [ ] Web UI Playwright suite passes against `TERMINALQ_MODE=synthetic`
