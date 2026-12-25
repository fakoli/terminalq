# GPT-6.3 Astra review outputs (design provenance)

On 2026-12-22, five read-only **GPT-6.3 Astra** (`gpt-6.3-astra`, through
Hermes's `openai-codex` provider) subagents reviewed the TerminalQ tickets and
designs before PRD authoring:

1. **Ticket review** — `01-ticket-review.md`: critique of TQ-023/TQ-024/TQ-025
   and the Night Wire docs, gaps and risks, carry-over vs rebuild boundary,
   proposed PRD set and open decisions.
2. **Room product/UX** — `02-room-ux.md`: product thesis for rooms, membership
   and journeys, multi-bot conversation/orchestration UX, how Night Wire
   artifacts adapt, tools/memory/services UI, risks and acceptance themes.
3. **Architecture** — `03-architecture.md`: systems/security review of the
   existing REST/SSE + backend design, room/bot runtime, tools, memory/user
   service scoping, isolation, testability, proposed requirements and decisions.

The same model (`gpt-6.3-astra`) then drafted the five PRDs; the coordinator
reconciled the drafts into `prds/` and parsed them into Anvil State. An earlier
pass used GPT-6 Astra (`gpt-6-astra`); those revisions remain in Anvil history
but are superseded by the current GPT-6.3 Astra revisions. Reviews are included
as provenance; implementation source from the former repository is not carried
into this project, and no implementation is reused. Paths referenced by these
reviews (`backend/docs/…`, `frontend/docs/…`, `frontend/mockups/…`, `DESIGN.md`,
`PRODUCT.md`, `contracts/…`, `tickets/…`) are preserved under
`docs/provenance/` with checksums; verify with `./scripts/verify-design-provenance`.
