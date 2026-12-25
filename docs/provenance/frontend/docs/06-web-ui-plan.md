# 06 — Web UI Plan (and the path to an app)

The front end ships first as a **web UI** — a browser app served locally — so
we get maximum testability (Playwright, component tests, network mocking,
deterministic synthetic backend, visual regression) before packaging it as a
desktop application. This document is the build plan for that web UI.

## 1. Scope of the web UI milestone

**In scope (M1–M3):** the complete Night Wire desk against the REST+SSE
contract: three authored scenarios (synthetic mode), ask bar, scenario chips,
agent filter, source chips, query blocks, ledger toggle, mandate selects and
re-brief, book rows, all loading/empty/error/re-briefing states, responsive
layouts at 1440 / 960 / 390, keyboard shortcuts, reduced-motion, accessibility.

**Out of scope for the web UI phase:** live market data/LLM integration (backend
Phase 1), follow-up questions, multi-user, auth UX (dev mode), offline PWA
install, desktop packaging. Those follow once the UI is proven against the
synthetic backend.

## 2. Stack

| Concern | Choice | Notes |
|---|---|---|
| Build/dev | **Vite 7** | fast HMR, canonical React toolchain |
| UI | **React 19 + TypeScript 5** | functional components, hooks; strict TS |
| Server state | **TanStack Query v5** | caching/refetch/invalidations for REST reads; mutations for POST/PATCH |
| Contract types | **`openapi-typescript`** → `src/api/schema.d.ts` | generated from `contracts/openapi.yaml`; CI re-runs codegen and fails on diff |
| HTTP client | **`openapi-fetch`** (typed fetch) or a 60-line typed wrapper | small, typed by generated schema; errors parsed as RFC 9457 `Problem` |
| SSE | **fetch-based SSE reader** (`ReadableStream` + line parser) | browser `EventSource` cannot send `Authorization` headers; a ~60-line reader supports bearer tokens, `Last-Event-ID`, `retry`, abort, and is testable |
| Styling | **plain CSS + tokens** (`tokens.css` from `DESIGN.md`; component classes ported from the mockup) | no utility framework; the design language is bespoke (fonts, hairlines, sharp edges); CSS Modules optional per component |
| Fonts | self-hosted: copy `assets/fonts/*.woff2` (Spectral 400–700 + italics, Archivo, Azeret Mono) into `app/public/fonts/` with `@font-face` (latin subsets, variable for Archivo/Azeret) | no Google Fonts runtime fetch; same faces as `DESIGN.md` |
| Component tests | **Vitest + React Testing Library + `@testing-library/jest-dom`** | render each component with fixture data; keyboard/a11y assertions |
| Network mocking | **MSW 2** | handlers built from `contracts/examples/` + a small in-memory scenario engine for POST/PATCH/SSE |
| E2E | **Playwright** | runs against the real web UI + the synthetic backend (`terminalq-api --mode synthetic`) or MSW-less test server; screenshots at 1440/960/390 |
| A11y | `@axe-core/playwright` + contrast test over `DESIGN.md` tokens | every state scanned |
| Lint/format | ESLint 9 flat config + Prettier (or Biome) | CI gate |

## 3. App structure

```
frontend/app/
  index.html
  package.json                  scripts: dev, build, preview, typecheck, test, test:e2e, lint, codegen, codegen:check
  tsconfig.json
  vite.config.ts                React plugin + Vitest config (jsdom)
  .env.example                  VITE_API_BASE_URL, VITE_API_TOKEN
  public/fonts/                 self-hosted woff2 (copied from assets/fonts at build time or committed)
  src/
    main.tsx                    mount + QueryClientProvider
    App.tsx                     Shell + data bootstrapping (placeholder in scaffold)
    styles/
      tokens.css                CSS custom properties from DESIGN.md
      global.css                reset, scrollbars, focus ring, typography classes
      components.css            or per-component modules
    api/
      schema.d.ts               GENERATED — do not edit
      client.ts                 typed fetch wrapper, Problem error class, base URL/token
      sse.ts                    fetch SSE reader -> async iterator or callbacks
      queries.ts                TanStack Query hooks: useDesk/useAgents/usePortfolio/useMandate/useStarters/useThread
      mutations.ts              useCreateThread, useUpdateMandate
      events.ts                 useDeskEvents (maps SSE events to query cache updates + live region)
    components/
      Masthead.tsx, DeskRail.tsx, WireTopBar.tsx, QuestionBlock.tsx, LedeCard.tsx,
      DispatchStack.tsx, ScenarioChips.tsx, AskBar.tsx, MandatePanel.tsx, BookPanel.tsx,
      LedgerPanel.tsx, skeletons/, ProblemCard.tsx, LiveRegion.tsx, ...
    lib/
      format.ts                 time/latency/money formatting (display only), a11y helpers
      agents.ts                 mention parsing → agent id, mark lookup
      motion.ts                 reduced-motion check + animation classes
    state/
      uiStore.ts                filterAgent, open chips/queries, ledger expanded (React context/useReducer)
  tests/
    unit/                       formatting, mention parsing, reduced-motion guard
    components/                 RTL tests per component with fixtures
    mocks/                      MSW handlers + scenario state machine
    e2e/                        Playwright specs + screenshots
```

## 4. Data layer design

- **Generated types** are the single type surface; no hand-written duplicate
  interfaces. `npm run codegen` regenerates `src/api/schema.d.ts` from
  `../../contracts/openapi.yaml`; CI fails on diff.
- **Query keys:** `['desk']`, `['agents']`, `['portfolio']`, `['mandate']`,
  `['starters']`, `['thread', id]`. Mutations invalidate/refetch `portfolio`
  after mandate success; thread cache is patched by SSE events.
- **Thread cache updates from SSE** are revision-guarded (ignore ≤ last
  revision) and applied immutably by dispatch id; ledger/lede replace whole.
  A hook `useThreadEvents` subscribes to `/events?thread_id=...` and dispatches
  to the right query cache; on `stream.reset`/reconnect refetch all.
- **Polling fallback** lives in `useThread`: when status is convening or
  re-briefing, `refetchInterval` 1000 ms while SSE is disconnected; disabled
  when SSE is healthy. Implemented with a small `sseStatus` context.
- **Error model:** the client throws `ProblemError` carrying the parsed
  `Problem`; TanStack Query surfaces it; components render `ProblemCard`.
  Network failures map to a synthetic `Problem` `{code:"unavailable",
  title:"Can't reach the desk", detail:"Is the local API running on …?"}`.
- **Data fetching policy:** no component fetches directly; only hooks.
  Components take plain props (see `02-components.md`) so they are
  fixture-testable without network or MSW.

## 5. SSE client (why not EventSource)

Browser `EventSource` cannot set an `Authorization` header (it only supports
cookies/URL), which conflicts with the bearer-token posture. Use a tiny fetch
reader:

```ts
async function* streamSse(url, { token, lastEventId, signal }) {
  const res = await fetch(url, { headers: { Accept: "text/event-stream", ...(token ? { Authorization: `Bearer ${token}` } : {}), ...(lastEventId ? { "Last-Event-ID": lastEventId } : {}) }, signal });
  if (!res.ok || !res.body) throw await ProblemError.fromResponse(res);
  // parse lines: id:, event:, data:, blank line -> dispatch {id, event, data: JSON.parse}
  // ignore ": ping" comments; honour retry:; update lastEventId
}
```
Wrap in a hook that reconnects with exponential backoff (1s, 2s, 4s… max 30s),
passes `Last-Event-ID`, and yields typed events. Unit-test the parser with a
mock `ReadableStream` (multiline data, comments, reset events).

## 6. MSW synthetic mock (dev + component tests)

- Handlers for every endpoint in the contract, seeded from
  `contracts/examples/`.
- A small in-memory scenario engine implements: `POST /threads` → returns
  convening thread, then emits scripted SSE events on a timer (or immediate in
  tests) reproducing the example thread for the starter's scenario and current
  risk band; `PATCH /mandate` → recompute + rebrief events; `GET /portfolio` →
  derived cap text for current band; 404/422 cases.
- MSW 2 SSE handler (`sse()` from `msw`) serves `/events` in the browser
  mock; in tests, a fake event source can be injected instead.
- This mock is the front end's **executable interpretation of the contract**:
  if the UI passes its tests against MSW and the real backend passes the same
  contract tests, integration risk is small. The real end-to-end gate stays
  Playwright against the synthetic backend.

## 7. Testability plan

| Test | Tool | Scope | Gate |
|---|---|---|---|
| Contract static | `contracts/validate.py` | spec + 19 examples | CI |
| Types drift | `npm run codegen:check` + `tsc --noEmit` | generated types vs spec | CI |
| Unit | Vitest | formatting, mention parsing, SSE parser, cap text consumers (no arithmetic) | CI |
| Component | Vitest + RTL + MSW | every component state per `02`/`03` (convening, ready, failed, filter, expanded, empty, error) | CI |
| Accessibility | axe in component + E2E; contrast test | all states | CI |
| E2E synthetic | Playwright vs `terminalq-api --mode synthetic` | full flows: load, ask, chips, mandate rebrief, filter, toggles, book click, polling fallback, error states, keyboard | CI (backend Phase 0) |
| E2E visual | Playwright screenshots 1440/960/390 | parity with approved mockup (tolerance review) | CI review |
| Live smoke | Playwright/pytest `-m live` | real backend Phase 1 | manual/opt-in |
| Contract backend | schemathesis + backend tests | backend fulfils spec | backend CI |

Test seams that make this possible:

1. **Contract fixtures** (`contracts/examples`) are the single source for
   component and MSW data — no hand-written fixtures.
2. **Components take props**; hooks own I/O; no component imports `fetch`.
3. **Deterministic synthetic backend/mock** — ids/timestamps fixed per fixture;
   animations testable with `prefers-reduced-motion` and fake timers.
4. **Polling fallback + SSE** both tested; the UI never depends on a single
   transport.
5. **Problem-first errors** render through one `ProblemCard` component.
6. **Mode switch** is a prop from `DeskState.mode` — the same UI covers
   synthetic and live; only badge/hint copy changes.

## 8. Milestones

| # | Milestone | Deliverable | Exit criteria |
|---|---|---|---|
| M0 | Scaffold (this pass) | Vite+React+TS app in `frontend/app`, tokens.css, typed health client, placeholder shell | `npm run build` + `npm run typecheck` green; dev server renders shell and hits `/health` (or mock) |
| M1 | Contract plumbing | generated `schema.d.ts`, `client.ts`, hooks, MSW handlers from examples, component skeleton tree | components render from fixtures; unit tests for formatting/mention/SSE parser; codegen check in CI |
| M2 | Web UI complete (mock-backed) | all components + states + interactions per docs 01–03; responsive; a11y | RTL tests + axe green; visual parity checks at 1440/960/390 against mockup using MSW |
| M3 | Backend Phase 0 integration | run against `backend` synthetic API | Playwright suite green end-to-end (SSE, rebrief, polling fallback, error states); no MSW in e2e |
| M4 | Live mode + polish | real providers/agents (backend Phase 1), performance, visual QA | live smoke green; a11y audit; p95 targets met |
| M5 | App conversion | package web UI in a desktop shell (Tauri recommended: small binary, webview; Electron alternative) with the FastAPI backend as a loopback sidecar on a random port + bearer token | packaged app installs and runs offline against local store; same Playwright/contract tests pass in webview |

## 9. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Contract drift between UI and backend | generated types + CI codegen check + shared examples + contract tests both sides |
| SSE auth (EventSource limitation) | fetch SSE reader with bearer support + polling fallback |
| Fonts/weights drift from mockup | tokens/classes ported from mockup; screenshot parity check; fonts self-hosted |
| Mock and real backend diverge | MSW engine implements the same contract; e2e always runs against real synthetic backend |
| Animation flakiness in tests | reduce-motion for functional tests; deterministic fixture timings; screenshot tests allowed to disable animations |
| Dense UI accessibility | contrast test over tokens, 11px floor, keyboard map, axe in CI, manual SR pass at M4 |
| Scope creep into live mode | M1–M3 locked to synthetic fixtures; live is M4 behind the same contract |

## 10. App conversion notes (M5)

- Keep the UI as a static SPA build (`dist/`) with no server-side rendering; the
  desktop shell loads it from local files and starts the REST backend as a
  sidecar bound to `127.0.0.1:<random>` with `TERMINALQ_AUTH=token`; the shell
  injects the token into the webview (preload) and passes the base URL via
  config.
- No browser-only APIs beyond `fetch`, `ReadableStream`, `ResizeObserver`,
  `matchMedia`; all available in modern webviews.
- CSP: `default-src 'self'`; `connect-src 'self' http://127.0.0.1:*`;
  fonts from `self`; no remote origins.
- Packaging is deliberately **after** the web UI is fully covered by Playwright
  and contract tests — the app shell is a thin, replaceable layer.

## 11. How to start (for the implementer)

1. Read `contracts/openapi.yaml`, `frontend/docs/01–05`, and `DESIGN.md`.
2. Port CSS tokens + component styles from `frontend/mockups/night-wire.html`
   into `src/styles/` (the mockup is the pixel reference).
3. Generate `src/api/schema.d.ts`; implement `client.ts` + `sse.ts`.
4. Build MSW handlers from `contracts/examples/` and wire `App` to hooks.
5. Build components in the order: Shell/Masthead → DeskRail → Question/Lede →
   DispatchStack → Ask/Scenario → Mandate → Book → Ledger → states.
6. Write RTL tests alongside; gate on `npm run typecheck && npm test && npm run build`.
