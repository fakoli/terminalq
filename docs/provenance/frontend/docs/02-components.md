# 02 — Component Inventory

The component model for the web UI (React). Each entry: data inputs from the
contract, local UI state, variants, behaviour. Component names are proposed so
tests/code can use a consistent vocabulary; the mockup's CSS classes are the
visual reference.

## 1. App shell

| Component | Inputs (contract) | Local state / props | Variants / notes |
|---|---|---|---|
| `App` | — | route, providers | Composes data hooks; mounts shell |
| `Shell` | — | — | CSS grid `desk/wire/side`; breakpoints from DESIGN.md |
| `Masthead` | `DeskState.session_id`, `opened_at`, `mode` | — | `mode=synthetic` → badge `SYNTHETIC DEMO`; `live` → `LIVE`; `opened_at` formatted `opened HH:MM UTC` |
| `EnvironmentBadge` | `mode` | — | outlined 11px mono badge |
| `SessionClock` | `opened_at` | — | static mark + `opened HH:MM UTC` (no live tick) |
| `ProblemBanner` | `Problem` | — | inline error card; uses `title` + `detail`; optional `retry_after` |

## 2. Desk rail (left)

| Component | Inputs | Local state | Notes |
|---|---|---|---|
| `DeskRail` | `AgentRoster.agents`, `activeThread.counts`, `session` | — | left column; header counts agents |
| `AgentRow` | `Agent` (`id`, `callsign`, `role`, `mark`, `status`, `activity`) | `selected: bool` | button; `aria-pressed`; click toggles filter; status dot class by status |
| `StatusDot` | `status` | — | 6px square: ready/reading/dissent/watching; reading pulses (disabled under reduced motion) |
| `AllDispatchesRow` | `Thread.counts.filed` | `selected` (no agent filter) | mark `all`, label, `{filed} filed` |
| `RosterLegend` | — | — | static copy: ready/reading/dissent dots |
| `SessionFooter` | `session_id`, `opened_at` | — | `SESSION` + `{id} · opened HH:MM UTC` |

## 3. Wire

| Component | Inputs | Local state | Notes |
|---|---|---|---|
| `WireTopBar` | `thread_id`, `filterAgent` | — | `THE WIRE · THREAD {id}`; right filter label (`Filter · All agents` / `Agent filter · VIGIL`) |
| `QuestionBlock` | `Thread.question`, `created_at`, `agent_count`, `convened_ms`, `status` | — | meta copy rules in UI spec §5.2 |
| `LedeCard` | `Thread.lede` (nullable), `status` | `openSourceChips: Set<number>` | absent while convening (skeleton); amber frame; re-brief animation class |
| `LedeSlug` | `Lede.agent`, `filed_at`, `confidence` | — | agent display name from roster (fallback `Atlas`), role, `the lede`, stamp |
| `LedeHeadline` | `Lede.headline` | — | Spectral display |
| `VerdictStrip` | `Lede.verdict` | — | three columns: Stance / The move (amber) / Window; non-breaking spaces for money |
| `DissentLine` | `Lede.dissent` | — | renders only when non-null; tag + italic text; flat red tint |
| `SourceChips` | `SourceRef[]` | `expandedIndex` | shared by lede and dispatch; chips toggle a detail box after the chip row; detail split on ` · ` into lines |
| `SourceChip` | `label`, `detail` | `expanded` | button; `aria-expanded`; 11px mono bordered |
| `QueryToggle` | `query` (nullable) | `expanded` | hidden if query null; label `Show query` / `Hide query`; toggles `QueryBlock` |
| `QueryBlock` | `query` | — | `<pre>` mono 11px, dark ground, `overflow-x:auto` |
| `DispatchStack` | `Thread.dispatches[]`, `filterAgent` | — | rail hairline + nodes via CSS; hides dispatches not matching filter |
| `DispatchCard` | `Dispatch` | `filed` animation state, `openSourceChips` | node mark from roster, slug, dissent flag/tint, latency formatting |
| `DispatchNode` | `agent`, `dissent`, `filed` | — | square detent; amber / red / outline |
| `DispatchMeta` | `filed_at`, `latency_ms` | — | `filed HH:MM:SS UTC · {n}s` |
| `ScenarioChips` | `Starters.starters[]`, `activeStarterId` | — | label `SCENARIO`; buttons; active amber; click → create thread with starter_id |
| `ScenarioChip` | `id`, `label` | `active` | button |
| `AskBar` | — | `value`, `submitting`, `error` | form; placeholder; submit disabled while submitting; `/` focus; `@mention` parsing → `focus_agent` |
| `AskButton` | `submitting` | — | green `File ↵`; disabled state |
| `AskHint` | `mode` | — | static left hint; right `authored demo scenarios` (synthetic) / `live desk` |
| `WireSkeleton` | — | — | first paint skeleton for question/lede |
| `ConveningState` | `agent_count` | — | skeleton lede card: `THE DESK IS READING…` + pulsing detents; shown while `lede == null && status == convening` |
| `EmptyDesk` | — | — | welcome block when no active thread |
| `ThreadErrorCard` | `Thread.error` (`Problem`) | — | replaces lede when `status == failed` |

## 4. Side rail

| Component | Inputs | Local state | Notes |
|---|---|---|---|
| `MandatePanel` | `Mandate` (`risk_band`, `horizon`, `coverage`, `cap_pct`, `summary`, `options`) | `dirty`/`submitting`, `error`, `flash` | header `{label} · {cap}%`; note; three selects; summary; disables during PATCH |
| `MandateSelect` | label, `options`, `value` | `onChange` | options server-provided (`value`, `label`); no hardcoded labels/Cap |
| `BookPanel` | `Portfolio` | — | header date/total; table; cap flag; target line |
| `BookTable` | `Portfolio.holdings[]` | — | rows focusable buttons; click fills ask input |
| `BookRow` | `Holding` | — | symbol, weight, last, change; `null` → `—`; `change_pct` sign/colour |
| `CapFlag` | `Portfolio.cap_status` | — | renders `CapStatus.text`; class `warn` when `status=over`; absent if cap_status null |
| `TargetLine` | `Portfolio.target_mix` | — | renders `TargetMix.text` |
| `LedgerPanel` | `Thread.ledger` | `expanded` | header counts; first 3 entries; toggle; note |
| `LedgerRow` | `LedgerEntry` | — | tag (ok/flag/warn) + text |
| `LedgerToggle` | `expanded` | `onToggle` | `Show full ledger` / `Collapse ledger` |
| `SyntheticNote` | `Ledger.note` | — | small note at rail bottom |

## 5. Shared primitives

| Component | Notes |
|---|---|
| `Micro` | 11px mono uppercase label class |
| `SquareDot` | 6px square, colour by state |
| `LetterMark` | 28px square (agent) / 21px (node) / mono `all` |
| `Hairline` | 1px rules via CSS (no component needed in JSX) |
| `SkeletonBar` | placeholder bar for first-paint loading, `aria-hidden` |
| `ProblemCard` | title/detail/code rendering of RFC 9457 Problem |
| `useSSE` | hook (see 06-web-ui-plan) exposing events + connection state |
| `useDeskData` | query hooks: desk, agents, portfolio, mandate, starters, thread |

## 6. State ownership rules (front end)

| State | Owner |
|---|---|
| Active thread content (question, lede, dispatches, ledger, counts, status, revision) | Server (`Thread`) + SSE; UI caches per thread id |
| Agents roster and statuses | Server (`AgentRoster`) + SSE `agent.status` |
| Book, cap status, target mix | Server (`Portfolio`) |
| Mandate + options + cap | Server (`Mandate`) |
| Starters | Server (`Starters`) |
| Selected agent filter | Client (UI state); optional `focus_agent` sent on create |
| Expanded source chips / query blocks | Client |
| Ledger expanded/collapsed | Client |
| Ask input value | Client |
| Active/selected chip | Derived from `Thread.starter_id` (or request) |
| Flash/re-brief animation flags | Client, triggered by SSE/status transitions |
| Counts, verdict text, derived numbers | **Server only** — never recomputed in UI |

## 7. Mapping to the mockup

| Mockup CSS/JS construct | Web UI component |
|---|---|
| `.mast`, `.wordmark`, `.badge`, `.sess`, `.clock` | `Masthead`, `EnvironmentBadge`, `SessionClock` |
| `.desk`, `.rail-head`, `.roster`, `.agent`, `.legend`, `.desk-foot` | `DeskRail`, `AgentRow`, `AllDispatchesRow`, `RosterLegend`, `SessionFooter` |
| `.wire-top`, `#filterLabel` | `WireTopBar` |
| `.question`, `.q-text`, `.q-meta` | `QuestionBlock` |
| `.lede`, `.lede-slug`, `.lede-head`, `.lede-body`, `.verdict`, `.dissent-line`, `.lede-foot` | `LedeCard` + subcomponents |
| `.stack-head`, `.dispatch-stack`, `.dispatch`, `.node`, `.d-slug`, `.d-head`, `.d-text`, `.d-src` | `DispatchStack`, `DispatchCard`, `DispatchNode` |
| `.query-block`, `.src-details` | `QueryBlock`, `SourceChips` detail |
| `.ask-zone`, `.chips`, `.ask`, `.ask-input`, `.ask-send`, `.ask-hint` | `ScenarioChips`, `AskBar`, `AskHint` |
| `.panel.mandate`, `.field select`, `.mndt-status` | `MandatePanel`, `MandateSelect` |
| `.panel.book`, `#bookBody`, `#bookFlag`, `.book-foot` | `BookPanel`, `BookTable`, `CapFlag`, `TargetLine` |
| `.panel.ledger`, `#ledgerList`, `#ledgerToggle`, `.synth-note` | `LedgerPanel`, `LedgerRow`, `LedgerToggle`, `SyntheticNote` |

Every component above has a testable data boundary: feed it a fixture from
`contracts/examples/` and assert the rendered states. No component calls the
network directly — hooks own fetching.
