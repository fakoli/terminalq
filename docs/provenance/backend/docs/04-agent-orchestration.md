# 04 — Agent Orchestration

How the five-agent desk produces a thread, and how the same machinery behaves
in synthetic and live modes. Design goals from `docs/research/05-ai-design-patterns-and-critique.md`:
grounded, attributed, validated, low-autonomy.

## 1. Roster and contracts

| Agent | Role | Tools / context | Output type |
|---|---|---|---|
| **ATLAS** | desk chief | all dispatches, ledger, mandate, portfolio snapshot, source refs | `Lede` + chief rationale `Dispatch` |
| **MARA** | macro strategist | FRED series (rates, policy odds, dollar); mandate horizon/coverage | `Dispatch` |
| **VIGIL** | risk officer | positions, weights, 1y price history, volatility/beta/correlation, mandate cap | `Dispatch` (may be `dissent: true`) |
| **QUILL** | research analyst | SEC filings/transcripts, consensus, news; source citations | `Dispatch` |
| **LEDGER** | data steward | source table, freshness/staleness, conflicts, confidence | `Dispatch` + `Ledger` summary |

Every agent output is structured (Pydantic): `headline`, `body`, `sources[]`
(label + detail), optional `query` string, `dissent` flag. Agents never emit
free-form HTML; the UI renders structured fields.

## 2. Python interfaces (proposed)

```python
class AgentContext(BaseModel):
    question: str
    mandate: Mandate
    portfolio: Portfolio          # server-computed, incl. cap_status
    starters: list[Starter]
    thread_id: str
    mode: Mode

class Agent(Protocol):
    id: str
    role: str
    async def file(self, ctx: AgentContext) -> DispatchDraft: ...

class Chief(Protocol):
    async def write_lede(self, ctx: AgentContext, dispatches: list[Dispatch]) -> LedeDraft: ...
```

- `DispatchDraft` is validated and persisted as `Dispatch`; ids, timestamps and
  latency are assigned by the orchestrator (not the model).
- A `LLMGateway` protocol provides `complete_structured(prompt, schema,
  context)` returning a validated Pydantic object. Implementations:
  - `RouterLLMGateway` — the household/Anvil router or any OpenAI-compatible
    endpoint; temperature low; JSON-schema structured output.
  - `TemplateGateway` — deterministic authoring used in synthetic mode and as a
    fallback when the live model is unavailable or output fails validation.

## 3. Convening pipeline

```
POST /threads
  │
  ├─ 1. Validate question (1–500 chars), starter, focus_agent
  ├─ 2. Create Thread row: status=convening, revision=0, agent_count=5
  │      emit thread.created
  ├─ 3. Roster -> reading: emit agent.status (reading) for each participating agent
  │      (all five unless focus_agent narrows the roster)
  ├─ 4. Specialists file in parallel (MARA, VIGIL, QUILL, LEDGER)
  │      as each completes: persist Dispatch (revision++), emit dispatch.filed
  │      VIGIL may return dissent=true
  ├─ 5. Validate specialist outputs (section 4); reject/repair invalid drafts
  ├─ 6. Chief writes lede from: question, mandate, portfolio, dispatches, ledger
  │      persist Lede (revision++), emit lede.filed
  ├─ 7. Ledger assembled (source_count, conflicts, entries, note)
  │      persist (revision++), emit ledger.updated
  ├─ 8. Mark thread ready: convened_ms, revision++, emit thread.status(ready)
  │      update agent statuses to final (ready / dissent for VIGIL if dissent)
  └─ 9. Update desk.active_thread_id; emit session.updated
```

- Steps 4–7 run in a background task started after the 201 response is sent.
- Filing order in synthetic mode is fixed: MARA → VIGIL → QUILL → LEDGER →
  ATLAS. In live mode, order is completion order with a deterministic tie-break
  by roster order; tests in synthetic mode rely on the fixed order.
- On any unrecoverable failure after step 2: thread → `failed`, `error`
  `Problem(code=thread_failed)`, emit `thread.status(failed)`.
- **No money-moving actions, no writes to the book** — agents are advisory and
  read-only in v1 (low-autonomy ceiling from the research).

## 4. Validators (run before persisting anything user-visible)

| Validator | Rule | On failure |
|---|---|---|
| `schema` | Draft matches Pydantic schema; non-empty headline/body | reject draft; retry once (live); else fail thread |
| `provenance` | Every dispatch has ≥ 1 `SourceRef`; every number-like token in body appears in a source `detail`/`label` or a computed value with its own source (cap, weights) | mark dispatch `warnings`, or reject in strict live mode; synthetic fixtures always pass |
| `mandate_coherence` | For the current cap: if `cap_status.status == over`, the lede stance/move must reflect the cap (synthetic fixtures are authored per band; live uses prompt constraint + check) | reject lede; retry with constraint; else fail thread |
| `dissent_rule` | If any dispatch `dissent == true` → `lede.dissent` references it; if `lede.dissent` present → matching dispatch exists | fix by constructing `lede.dissent` from the dissent dispatch |
| `completeness` | `dispatches.length == agent_count`; counts computed from dispatches | fail thread if not met |
| `freshness` | Sources carry `label` and `detail`; ledger conflict count = flagged entries | fix ledger aggregation |

Validators are pure functions over drafts + context; unit-tested without a model.

## 5. Prompting (live mode)

- Prompts live in `agents/prompts/` as versioned files with a header comment
  (agent, schema version, last reviewed date).
- Each specialist prompt receives: question, mandate (labels/cap), its tool
  results (numbered, with `SourceRef` details), output schema, and the rule
  "every number must come from the provided facts; cite the source index;
  do not invent data; if facts are missing, say so and lower confidence."
- ATLAS receives all dispatches with their source refs, the mandate, the book
  summary, and the verdict policy table for the current band (from doc 02).
- Structured output is enforced by JSON schema; a repair retry is allowed once
  with the validation error appended. After a second failure:
  - if the Chief fails → `thread.failed`
  - if a specialist fails → thread may become `ready` without that dispatch only
    in live mode if `agent_count` is adjusted and `ledger.note` records the
    gap; in synthetic mode (strict) it fails. **Decision:** v1 strict — fail the
    thread; partial results are future work.
- Prompt versions and model ids are stored on threads (`agent_meta` JSON, not
  in the API contract) for audit/reproducibility.

## 6. Mandate re-brief semantics

Triggered by `PATCH /mandate` when an effective value changes:

1. Persist mandate; recompute `Portfolio.cap_status`; emit `mandate.updated`.
2. Mark active thread `re_briefing` (revision++), emit `thread.status`.
3. Recompute mandate-dependent content:
   - **Synthetic:** select the scenario fixture for the new risk band
     (conservative/balanced/active) from the authored set; the manifest-driven
     template gateway returns the pre-authored lede/dispatches unchanged except
     for band-dependent fields. Horizon/coverage changes: fixture has those
     variants too (or a note that disclaimer/summary changes only; authoring
     matrix in fixtures).
   - **Live:** re-run the Chief lede and the mandate-dependent dispatches
     (typically all five receive the updated mandate context); reuse cached
     source facts so only synthesis changes; validators run again.
4. Emit updated `agent.status`, `dispatch.filed` ×5, `lede.filed`,
   `ledger.updated`, `thread.status(ready)` with incremented revisions.
5. If the PATCH is a no-op: no re-brief, `rebrief.status = none`.

Coalescing: if a second PATCH arrives during a re-brief, cancel the in-flight
re-brief (after its current await point) and run once with the latest mandate;
revision numbers remain monotonic (cancelled work is not persisted).

## 7. Synthetic mode: the template desk

- Fixtures live in the backend (e.g. `src/terminalq_api/agents/fixtures/`)
  mirroring `contracts/examples/`; they include the three scenarios × risk
  bands + the fallback scope sheet.
- No network, no model, no keys. Latency fields are fixture constants; the
  orchestrator can still emit events with short `await asyncio.sleep(0)` to
  exercise SSE.
- Determinism is a hard requirement: same input (question/starter + mandate)
  → identical thread content (ids/timestamps may be injected via a fixed test
  clock in tests; the API example fixtures pin them).
- Fallback question (unknown text) → the five-dispatch scope sheet, status
  ready, `stance: SCOPE SHEET`, no dissent.

## 8. Agent lifecycle states

| State | Meaning | Where seen |
|---|---|---|
| `ready` | agent idle / has filed its work | roster dot green |
| `reading` | agent is researching (convening/re-brief) | amber pulsing dot; activity "reading …" |
| `dissent` | VIGIL filed a dissent (thread ready) | red dot; ledger/lede dissent |
| `watching` | idle/not participating (e.g. focused agent filter state) | dim dot |

The orchestrator maps final states after the lede is filed; roster events are
emitted on each transition.

## 9. Failure and degraded modes (live)

- Provider outage on a specialist: retry per provider policy; if still
  failing, thread becomes `failed` (strict v1) or future partial mode.
- LLM gateway timeout (e.g. 60 s per agent, 90 s Chief): retry once; then fail
  thread. `convened_ms` reflects actual wall time.
- Store failure: 503 problem before or during work; thread left in `convening`
  with error; logs carry request id.
- Never include provider payloads or keys in `Problem.detail`; log them
  separately with redaction.

## 10. Future extensions (not v1)

- Per-agent tool allowlists and live web search.
- Structured streaming of agent progress ("reading p.14").
- Follow-up questions in a thread (memory across turns).
- User-configured agent prompts / roster.
- Multi-model routing with per-agent models.
- Approval gates for any write action (none exist in v1).
