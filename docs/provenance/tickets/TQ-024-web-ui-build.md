# TQ-024: Build the Night Wire web UI against the REST contract (M1–M3)

**Severity:** High (feature)
**Area:** frontend
**Status:** Open — spec, contract and scaffold ready
**Files:** `frontend/docs/`, `frontend/app/`, `frontend/mockups/night-wire.html`, `contracts/`

**Bottom line:** the Night Wire mockup is approved and fully specified in
`frontend/docs/01-ui-spec.md`–`06-web-ui-plan.md`; the REST/SSE contract is
`contracts/openapi.yaml` (19 validated fixtures). Build the real Vite + React +
TypeScript web UI against that contract, backed by the deterministic synthetic
backend (TQ-025) before any desktop packaging.

## Scope

- **M1 — contract plumbing:** generated `src/api/schema.d.ts` (exists; regenerate
  with `npm run codegen`), typed `client.ts` + fetch-based SSE reader (bearer
  header support), TanStack Query hooks, MSW handlers built from
  `contracts/examples/`, component skeleton tree.
- **M2 — complete UI (mock-backed):** port tokens/classes from `DESIGN.md` and
  `frontend/mockups/night-wire.html`; implement every component in
  `frontend/docs/02-components.md`, every state/interaction in `03`, every
  field mapping in `04`, keyboard/a11y in `05`; responsive at 1440 / 960 / 390.
- **M3 — synthetic backend integration:** run against `terminalq-api --mode
  synthetic` (no MSW); SSE, polling fallback, mandate re-brief, idempotency,
  error states all green in Playwright.

## Acceptance criteria

- [ ] `npm run typecheck && npm run test && npm run build` green in `frontend/app`
- [ ] UI renders no domain arithmetic; cap status, weights, verdict, summaries
      come verbatim from the API
- [ ] Mandate change re-briefs the active thread and updates the book cap flag
- [ ] All states implemented: idle desk, first-paint skeleton, convening,
      ready, re-briefing, failed, degraded book, 422/404 problems, SSE fallback
- [ ] Keyboard map (`/`, `Escape`, Enter, book-row activation) and focus ring
      work; axe checks pass; reduced motion respected
- [ ] Responsive parity with mockup at 1440/960/390 (screenshots reviewed)
- [ ] Playwright e2e suite green against synthetic backend (M3)
- [ ] No `fetch`/`EventSource` in components — only hooks (testable seams)

## Notes

- Mockup currently at `frontend/mockups/night-wire.html`; the scaffold in
  `frontend/app` already compiles, tests and hits `/api/v1/health`.
- Do **not** open upstream PRs; work stays on `fakoli/*` unless owner asks.
