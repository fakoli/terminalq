# TQ-023: Redesign TerminalQ v2 (architecture, tools, data layer, workflows)

**Severity:** High (epic)
**Area:** architecture
**Status:** Open — design draft at `docs/redesign.md`, awaiting owner decisions
**Files:** `docs/redesign.md`; phases touch every module

**Bottom line:** the live review (TQ-001 … TQ-022) showed the defects share structural causes:
no domain model (markdown-as-live-store), no provenance in data returns
(hand-written freshness tables), no schema contract at the provider seam, and
workflow logic duplicated in prose across commands and skills.

## Research input

Background research on the Bloomberg Terminal — origin, business model,
product anatomy, design language, AI history/systems, critique, competition,
and implications for TerminalQ — is recorded in `docs/research/` (8 files,
sources indexed in `docs/research/README.md`). Read that before phase 4
(tool surface / prompts / UI language).

## Design prototype

Multi-agent desk mockup (Night Wire): `frontend/mockups/night-wire.html` — three
authored scenarios, mandate re-briefing, agent filtering, source chips and
query toggles. Visual system recorded in `DESIGN.md`; product truth in
`PRODUCT.md`. Screenshots in `.impeccable/review/`.

Full design in `docs/redesign.md`:

- Front-end documentation, REST contract and backend design for Night Wire:
  `frontend/` (UI spec, components, states, data requirements, web UI plan,
  app scaffold), `contracts/` (OpenAPI 3.1 + 19 validated fixtures + matrix),
  `backend/` (REST/agent/persistence/security design). Next steps: TQ-024, TQ-025.

- Domain core (positions/accounts/securities/RSU/targets) + SQLite store with
  migrations; `tq ingest` CLI owns writes; markdown/CSV are import formats.
- Provider capability registry with ordered fallback chains, one shared HTTP
  client, schema-contracted adapters (Pydantic) backed by recorded fixtures.
- 9 intent-shaped MCP tools returning a uniform `Envelope` (data + provenance +
  warnings + server-rendered freshness/disclaimer); 6 workflows as MCP prompts;
  3 resources; operator tools (`audit`, `usage`) move to the CLI.
- Hooks fixed: SessionStart reads settings/store; Stop hook either reads the
  transcript or is dropped in favour of server-rendered footers.
- Phased migration (0–5) with all existing tickets mapped to phases.

## Decisions required

See `docs/redesign.md` §4 (D1–D8) and §10 open questions. Recommended defaults:
client-agnostic MCP core, SQLite store, 9 hybrid tools + prompts, FRED releases
for the calendar, in-place rewrite on a `v2` branch.

## Acceptance criteria

- [ ] D1–D8 decided or defaults accepted
- [ ] Phase 1 (domain + store + ingest) merged with tests
- [ ] `tq verify --live` green on the v2 tool surface
- [ ] v1 modules deleted at cutover; docs match registry
