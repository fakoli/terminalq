# 03 — States and Interactions

State machines, event handling, keyboard behaviour, motion and every non-happy
path. The web UI must implement all of these; the mockup demonstrated most of
them with local state.

## 1. Desk bootstrap state machine

```
idle ──app mounts──▶ loading ──all GETs ok──▶ ready
                       │
                       ├──any GET fails (non-blocking panels)──▶ partial (render available, ProblemCard per failed panel)
                       └──auth/network failure at session level────▶ offline (full-screen problem + retry)
```

- Requests on boot (parallel): `GET /desk`, `GET /agents`, `GET /portfolio`,
  `GET /mandate`, `GET /starters`; then if `desk.active_thread_id` →
  `GET /threads/{id}`.
- `GET /events` opens in parallel; SSE is additive: if it fails, polling
  fallback engages (see §3.5).
- No blocking spinner page: the shell renders immediately with skeletons
  (`aria-hidden` bars); panels fill as data arrives.
- Boot failure copy: `ProblemCard` per panel — `title` as heading, `detail`
  body; a `Retry` button re-issues that panel's GETs.

## 2. Thread lifecycle (server-driven)

```
                  POST /threads
                        │
                   ┌────▼────┐
                   │convening│──(lede + all dispatches persisted)──▶ ready
                   └────┬────┘
                        │ orchestrator fails
                        ▼
                     failed ◀──(nothing further; error = Problem)
ready ──PATCH /mandate (effective change)──▶ re_briefing ──(re-filed lede+dispatches)──▶ ready
```

UI state per thread:

| `status` | Lede | Dispatches | Agents | Ask bar | Notes |
|---|---|---|---|---|---|
| `convening` | skeleton (`ConveningState`) | arriving one by one via `dispatch.filed`; header counts update | `reading` dots; activity lines update | enabled | question meta shows `convening…` |
| `ready` | full card | full stack | final (ready/dissent) | enabled | meta shows convened seconds |
| `re_briefing` | retained, gets `is-rebriefing` fade/blur when re-filed; a thin `re-briefing…` hint in meta | retained; refiled with new revision as events arrive | `reading` dots again | enabled | mandate selects disabled while the PATCH is in flight only |
| `failed` | replaced by `ThreadErrorCard` | last received kept or hidden | as last known | enabled | error card shows `error.title`/`detail`; user re-asks |

Revision guard: the client stores `lastRevision` per thread and ignores any
event whose `revision <= lastRevision`; `GET /threads/{id}` sets it.

### Event → state handlers

| Event | Payload | UI action |
|---|---|---|
| `session.updated` | `DeskState` | update desk state; if `active_thread_id` changed → fetch thread + switch wire |
| `agent.status` | `Agent` | upsert agent in roster cache (status/activity) |
| `thread.created` | `Thread` | if active thread, set thread cache to it (revision guard applies) |
| `dispatch.filed` | `thread_id`, `revision`, `Dispatch` | insert/replace dispatch by `id` in order; bump counts from `counts` when it arrives? counts update via `thread.status`; locally count from dispatches for immediate header accuracy |
| `lede.filed` | `thread_id`, `revision`, `Lede` | replace lede; trigger re-brief/reveal animation; mark lede present |
| `ledger.updated` | `thread_id`, `revision`, `Ledger` | replace ledger panel data |
| `thread.status` | `thread_id`, `revision`, `status`, `counts`, `convened_ms` | update status/counts; on `ready` stop polling & show meta; on `re_briefing` arm animation; on `failed` fetch thread for `error` |
| `mandate.updated` | `Mandate`, `rebrief` | update mandate cache; refetch `GET /portfolio` for cap flag; update header summary; if `rebrief.status=queued` expect thread re-brief events |
| `stream.reset` | `{reason}` | refetch all state (`desk`, `agent`, `portfolio`, `mandate`, active thread) and reset `lastRevision` |

## 3. Interactions

### 3.1 Ask a question
1. User types + submits (or clicks scenario chip, or presses Enter).
2. Client trims; empty ignored; local validation: ≤500 chars (inline hint if
   too long, no request).
3. Client sets `submitting`, disables button, sends `POST /threads` with
   `{question, starter_id?, focus_agent?}` and optional `Idempotency-Key`
   (UUID per submit; reused on retry of the same attempt).
4. On `201`: clear input, set thread cache from response, set active chip,
   enter `convening` UI, rely on SSE for events; if SSE is unavailable, poll
   `GET /threads/{id}` every 1s.
5. On `422`: show `Problem` inline under the ask bar (`title`/`detail`),
   re-enable; keep input text.
6. On network error: show inline error with `Retry` (same Idempotency-Key).
7. While a thread is convening and the user asks another: allowed; new thread
   becomes active (server updates `active_thread_id` → `session.updated`).

### 3.2 Scenario chips
- Click a chip → same as ask with that starter's `question` + `starter_id`.
- Active chip = current thread's `starter_id`; when an arbitrary question is
  answered via fallback scope sheet, no chip is active.
- Chips come from `GET /starters`; if the list is empty, hide the row.

### 3.3 Agent filter (client-side + focus)
- Clicking an agent in the roster sets `filterAgent`; all dispatches not from
  that agent are hidden; the lede remains.
- Header label reads `Agent filter · {AGENT}`.
- Clicking the active agent or `ALL DISPATCHES` clears it.
- `Escape` clears it when focus is not in an input/select.
- An `@mention` in a question maps to an agent id (`risk→VIGIL`, `macro→MARA`,
  `research/quill→QUILL`, `ledger→LEDGER`, `atlas/chief→ATLAS`) and sets
  `focus_agent` in the create request; after the thread is created the filter
  is set to that agent. If the mention is ambiguous, no filter is set and the
  question is sent as typed.
- Filtering does not change counts in the stack header (full thread counts) —
  the header shows `counts.filed · counts.dissent` from the thread.

### 3.4 Mandate change
1. Any select change builds a `MandatePatch` containing only that field and
   calls `PATCH /mandate` (no Apply button).
2. Controls disabled during flight; response replaces mandate cache.
3. On success, apply new summary/options and refetch `GET /portfolio`
   (cap flag). Expect SSE `mandate.updated` + thread re-brief events; if SSE is
   down, poll the active thread and re-fetch portfolio when status returns
   `ready`.
4. On `422`: revert the select to the previous value; show the problem under
   the summary; re-enable.
5. If the PATCH returns `rebrief.status = none`: no animation; just updated
   summary (values unchanged).
6. If multiple changes are made quickly: disable controls until request
   resolves; queue at most the latest pending selection? **Rule:** one request at
   a time; edits during flight are held in the select until enabled (no queue).

### 3.5 Source chips, query toggle, ledger toggle
- Source chip: click toggles a detail box immediately after its chip row;
  multiple chips may be open; the detail box shows the raw `detail` text split
  on ` · ` into lines; clicking the chip again closes it.
- `Show query`/`Hide query`: one per dispatch; opening inserts the pre block
  after the source row; toggling again removes it. If `query` is null, no
  button.
- Ledger `Show full ledger` reveals entries beyond the first three; toggles
  back to `Collapse ledger`. State is local and resets when the thread changes.

### 3.6 Book row
- Click/Enter/Space on a row: sets the ask input to `Brief the desk on {SYM}.`
  and focuses it; does not submit. The row is a focusable button
  (`role="button"`, `tabindex=0`).

### 3.7 Keyboard map

| Key | Where | Action |
|---|---|---|
| `Enter` | ask input | submit |
| `/` | page (not typing) | focus ask input |
| `Escape` | page (not typing) / input | clear agent filter (if active); blur input if focused? (do not clear text) |
| `Enter` / `Space` | book row focused | prefill ask input and focus it |
| `Tab` / `Shift+Tab` | everywhere | standard focus order (masthead → desk rail → wire controls → ask → side rail) |
| `Ctrl/Cmd+K` (future) | page | optional command palette (not in v1) |

Focus order must follow visual order. Focus ring: 2px amber outline, 2px offset,
on every interactive element.

### 3.8 Polling fallback
- If SSE is unavailable or `error` fires twice within 10s, switch to polling:
  - active thread in `convening`/`re_briefing`: GET thread every 1s until
    `ready`/`failed` (exponential to 5s after 30s);
  - other panels: refetch on mandate mutation or every 60s.
- UI exposes a small connection indicator? Not in v1 markup; log to console
  and keep silent (no UI noise).
- On reconnect success, stop polling and refetch state once.

## 4. Empty, loading, error, degraded states (copy)

| State | Where | Rendering |
|---|---|---|
| First paint loading | all panels | skeleton bars (question line, lede block, 2 dispatch rows, book rows, ledger rows); micro `Loading…` not shown to avoid noise (`aria-busy` on containers) |
| No active thread | wire | `THE DESK IS IDLE` micro; serif line `Ask the desk a question, or pick a scenario below.`; ask input autofocused |
| Convening | wire | skeleton lede card with `THE DESK IS READING…`; dispatch stack fills as events arrive; roster dots reading |
| Thread failed | wire | `ThreadErrorCard`: monospaced `DESK ERROR` + `error.title` + `error.detail`; small note `Ask the question again, or adjust the mandate.` |
| Ledger pending | side | `Ledger pending…` in place of rows |
| Empty ledger (no sources) | side | `No sources recorded.` (contract requires ≥1 for ready; this is defensive) |
| Portfolio unavailable | side | book panel header stays, body shows ProblemCard `Book unavailable` + `detail`; ask bar still works (thread results may be stale) |
| Mandate PATCH error | side | inline problem line under summary; select reverted |
| Ask 422 | ask zone | inline problem line under hint (`title`/`detail`), input kept |
| SSE down | — | silent fallback to polling; no banner in v1 |
| Mode synthetic | masthead | badge `SYNTHETIC DEMO`; hint right `authored demo scenarios` |
| Mode live | masthead | badge `LIVE`; hint right `live desk` |

## 5. Motion inventory (one authored system)

| Moment | Motion | Timing |
|---|---|---|
| Dispatch files in | opacity 0→1, translateY(7px)→0, blur(2px)→0 | 0.55s cubic-bezier(.16,1,.3,1); delay = 140ms + 180ms×index on convene, 60ms×index on filter/re-brief |
| Node fills | background/colour transition | 0.2s ease |
| Lede re-brief | opacity .35→1, blur(2px)→0 | 0.5s cubic-bezier(.16,1,.3,1) |
| Status reading | dot pulse (steps) | 1s infinite |
| Mandate summary | brief amber flash | 0.7s cubic-bezier(.16,1,.3,1) |
| Hover / selection | colour transitions | 0.15s ease |

Rules: exactly these moments; no decorative parallax/glow; everything disabled
under `prefers-reduced-motion: reduce` (dispatches render immediately, dots
stop pulsing); no motion conveys state changes alone (status text/colour/labels
also carry it).
