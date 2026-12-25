# TerminalQ Front End

Everything that defines, documents and builds the **Night Wire** front end —
the multi-agent desk UI — from the approved mockup to the testable web UI.

**Status:** mockup complete and reviewed; docs + contracts complete; web UI app
scaffold in place (Vite + React + TypeScript, placeholder shell); backend
design complete (`backend/`), implementation not started.

## Index

| Path | What it is |
|---|---|
| `mockups/night-wire.html` | The approved, self-contained design mockup (fonts embedded, synthetic demo data, 3 scenarios, all interactions) |
| `mockups/screenshots/` | Desktop (1440×900) and mobile (390×844) captures |
| `docs/01-ui-spec.md` | Full UI specification: shell, panels, content, exact copy, responsive rules |
| `docs/02-components.md` | Component inventory, data inputs, variants and behaviour |
| `docs/03-states-and-interactions.md` | State machines, event handling, keyboard, motion, loading/error/empty states |
| `docs/04-data-requirements.md` | What the backend must provide, mapped field-by-field to the REST contract |
| `docs/05-accessibility.md` | Accessibility requirements and verification checklist |
| `docs/06-web-ui-plan.md` | How we build the web UI for maximum testability, then convert to an app |
| `app/` | Web UI scaffold (Vite + React + TS); placeholder shell wired to `/api/v1/health` |
| `../DESIGN.md` | Visual system tokens and rules (single source of truth) |
| `../PRODUCT.md` | Product truth (users, purpose, constraints) |
| `../contracts/` | REST contract (OpenAPI 3.1), fixtures, contract matrix — **the backend must fulfil this** |
| `../backend/` | Backend design that fulfils the contract |

## Open the mockup

```bash
cd frontend/mockups && python3 -m http.server 8765 --bind 127.0.0.1
# then http://127.0.0.1:8765/night-wire.html
```

or open `frontend/mockups/night-wire.html` directly in a browser (single file).

## Run the web UI scaffold

```bash
cd frontend/app
npm install
npm run dev        # Vite dev server, default http://localhost:5173
npm run build      # type-checks and builds
```

The scaffold reads `VITE_API_BASE_URL` (default `http://127.0.0.1:8787`) and
calls `GET /api/v1/health` to prove the contract boundary. See
`docs/06-web-ui-plan.md` for the implementation plan and milestones.

## What "turn the front end into documentation" produced

- A complete, build-ready UI specification (`01`–`04`) with every behaviour of
  the mockup, including states the mockup only implies (loading, empty, error,
  degraded, re-briefing).
- A shared REST/SSE contract (`contracts/`) derived from the UI, with 19
  golden payloads validated against OpenAPI 3.1.
- A front-end-requirements traceability matrix (`contracts/contract-matrix.md`)
  that maps every UI capability to endpoints, fields, server obligations and
  tests.
- A web UI application plan designed for testability (contract fixtures, MSW,
  Vitest, Playwright) before any app packaging.
- A backend design (`backend/`) for the REST service that will fulfil the
  contract, including the agent orchestration and synthetic/live modes.

## Decisions made in this pass

| # | Decision | Why |
|---|---|---|
| F1 | Web UI stack: **Vite + React + TypeScript** | canonical, fast, maximal ecosystem for contract codegen (`openapi-typescript`) and test tooling (Vitest, RTL, Playwright, MSW) |
| F2 | Contract-first with **OpenAPI 3.1 + SSE** (not WebSocket) | simple, standard, testable; SSE is enough for one-way desk updates |
| F3 | **Server owns derived text and numbers** | UI renders verbatim; avoids cap/verdict arithmetic drift between clients |
| F4 | **Synthetic mode is deterministic** and drives demo, tests and dev | lets the web UI be built and tested before live providers/agents exist |
| F5 | Web UI first; app (Tauri/Electron/PWA) later | maximum testability in browser + Playwright before packaging |
| F6 | Design system stays in root `DESIGN.md`; front end references it | one source of truth for tokens (the mockup and documenter already aligned to it) |
