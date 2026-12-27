# Design Review Outputs (Provenance)

Prior to PRD authoring, three read-only design reviews evaluated the TerminalQ
tickets, UX mockups, and system architecture:

1. **Ticket review** — `01-ticket-review.md`: critique of TQ-023/TQ-024/TQ-025
   and the Night Wire docs, gaps and risks, carry-over vs rebuild boundary,
   proposed PRD set and open decisions.
2. **Room product/UX** — `02-room-ux.md`: product thesis for rooms, membership
   and journeys, multi-bot conversation/orchestration UX, how Night Wire
   artifacts adapt, tools/memory/services UI, risks and acceptance themes.
3. **Architecture** — `03-architecture.md`: systems/security review of the
   existing REST/SSE + backend design, room/bot runtime, tools, memory/user
   service scoping, isolation, testability, proposed requirements and decisions.

These review documents are preserved as design provenance; implementation source
from the former repository is not carried into this project, and no
implementation is reused. Paths referenced by these reviews (`backend/docs/…`,
`frontend/docs/…`, `frontend/mockups/…`, `DESIGN.md`, `PRODUCT.md`,
`contracts/…`, `tickets/…`) are preserved under `docs/provenance/` with
checksums; verify with `./scripts/verify-design-provenance`.
