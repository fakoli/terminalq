# Design provenance archive

This directory preserves the approved design, mockup, research, and legacy
contract documentation from the former TerminalQ repository for reference while
building and reviewing TerminalQ Standalone. These files are **provenance only**;
they are not implementation source and do not override the current PRDs or the
fresh contract.

Snapshot source: former TerminalQ repository at commit
`841c50c703cd4aa6717299984700ac58a64067fa` (the design documents and mockup were
untracked working-tree files in that snapshot). Files are byte-for-byte copies;
no implementation code, test code, package configuration, legacy fixture
examples, or legacy validator code was imported.

## Authority and conflict resolution

When provenance documents disagree with the new project, this order wins:

1. Owner-approved PRDs in `prds/` (foundation and qualification; draft PRDs
   describe later scope).
2. The fresh authoritative REST/SSE contract at `contracts/openapi.yaml`,
   `contracts/events.yaml`, `contracts/v1-baseline.json`, `contracts/examples/`,
   and `contracts/validate.py`.
3. Current implementation and its contract/traceability gates.
4. These provenance documents, which record the original product intent,
   approved visual reference, and the limitations of the former design.

The legacy contract files below describe the retired single-desk/thread model.
They are preserved for design rationale only and must not be used as the
current interface contract or copied into new code.

## Contents

| Provenance area | Paths under `docs/provenance/` | Purpose |
|---|---|---|
| Visual system and product truth | `DESIGN.md`, `PRODUCT.md` | Night Wire tokens/rules and original product purpose/principles |
| Architecture direction and research | `docs/redesign.md`, `docs/research/` | v2 architecture rationale, Bloomberg/product/design research |
| Browser UI design | `frontend/README.md`, `frontend/docs/01-ui-spec.md`–`06-web-ui-plan.md` | UI specification, components, states/interactions, data requirements, accessibility, web UI/test/packaging plan |
| Approved pixel reference | `frontend/mockups/night-wire.html`, `frontend/mockups/screenshots/night-wire-desktop.png`, `night-wire-mobile.png` | Self-contained approved Night Wire mockup and desktop/mobile captures |
| Backend design | `backend/README.md`, `backend/docs/01-architecture.md`–`07-testing-and-contracts.md` | Original REST/SSE service design, domain limits, orchestration, persistence, security, contract testing |
| Legacy contract design | `contracts/README.md`, `contracts/contract-matrix.md`, `contracts/openapi.yaml` | Original thread-oriented contract rationale/matrix/spec (superseded) |
| Original design tickets | `tickets/README.md`, `tickets/TQ-023-redesign-v2.md`, `tickets/TQ-024-web-ui-build.md`, `tickets/TQ-025-rest-backend.md` | Ticket-level rationale cited by the Astra design review |

Intentionally not archived here: former implementation (`src/`, commands,
skills, hooks), plugin/package configuration, Python tests, provider/operator
docs tied to the retired MCP interface, legacy JSON example fixtures, legacy
validator code, embedded fonts under the old scaffold, and tool-generated
scratch/review state. The current project owns fresh code, fixtures, contracts,
and tests.

## Integrity verification

`MANIFEST.sha256` records SHA-256 digests for every archived file plus this
index. Verify the archive from the repository root:

```bash
./scripts/verify-design-provenance
```

The verifier fails if any archived file is missing, altered, or if the manifest
itself is unhealthy. Keep the manifest in sync whenever a provenance file is
deliberately updated; do not edit provenance files to match new implementation
without recording the reason.

*Provenance maintenance note:* Internal workflow/preview wording in
`PRODUCT.md`, `backend/docs/01-architecture.md`,
`backend/docs/04-agent-orchestration.md`, `docs/redesign.md`, and
`tickets/TQ-024-web-ui-build.md` was generalized for release and
`MANIFEST.sha256` regenerated (`DESIGN.md` and visual artifacts untouched).
