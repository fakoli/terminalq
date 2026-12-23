## Ticket Review

**Use these tickets as design inputs, not an executable backlog for the new project.** The standalone rebuild supersedes the in-place migration, shared-code reuse, and Claude Code packaging assumptions.

- **TQ-023 identifies the right structural problems:** weak domain boundaries, missing provenance, unvalidated provider data, and workflows duplicated across prose. Preserve those lessons. Its proposed MCP surface, migration phases, and deletion-at-cutover acceptance criteria do not apply to a new repository. (`tickets/TQ-023-redesign-v2.md`, “Decisions required”; `docs/redesign.md` §§3, 8.)
- **TQ-024 is the strongest delivery baseline:** approved visual reference, explicit states, server-owned derived values, accessibility, responsive checks, and browser integration against a real synthetic backend. Extend its interaction model for rooms rather than treating the existing one-question wire as chat. (`tickets/TQ-024-web-ui-build.md`, “Acceptance criteria”; `frontend/docs/01-ui-spec.md` §§5–9.)
- **TQ-025 supplies useful service boundaries:** asynchronous work, durable revisions/events, replay, idempotency, safe errors, and synthetic/live separation. Its instruction to reuse `src/terminalq` is explicitly superseded. (`tickets/TQ-025-rest-backend.md`, “Phase 0 scope” and “Notes”.)
- **The product identity is worth preserving:** attributed specialists, visible dissent, source inspection, and configuration that affects results. However, the documented user profile was inferred, and the product remains a mockup specification—not validation of a general collaboration product. (`PRODUCT.md`, “Users”, “Product Principles”, “Capabilities and Constraints”.)

These documents describe planned behavior. This review does not establish implementation or test completion.

## Gaps & Risks

1. **A desk is not yet a room.** There are no room memberships, durable user identities, multi-turn messages, bot invitations, conversation routing, or memory permissions. Follow-ups and configurable agents are explicitly deferred. Singleton desk/mandate tables cannot represent independent rooms. (`backend/docs/02-domain-model.md` §§1, 8; `04-agent-orchestration.md` §10; `05-persistence.md` §2.)

2. **Agent participation is contradictory.** The domain requires five dispatches for readiness; the contract README describes four specialist dispatches plus a lede; orchestration promises an ATLAS rationale but omits its explicit persistence step. `focus_agent` sometimes narrows participation and sometimes merely filters presentation. Define participants, expected outputs, and routing separately. (`backend/docs/02-domain-model.md` §2.7; `04-agent-orchestration.md` §§1–3; `contracts/README.md`, “Ask a question”.)

3. **Failure policy is unresolved.** The contract matrix permits partial success, orchestration selects strict failure, and the gateway proposes deterministic fallback during live failures. A fallback must never present authored demo facts as live evidence. (`contracts/contract-matrix.md`, “Backend obligations (SHOULD)”; `backend/docs/04-agent-orchestration.md` §§2, 5, 9.)

4. **Concurrency needs explicit semantics.** Active-thread selection happens at creation in REST/persistence design but at completion in orchestration. Global mandate changes conflict with historical-thread coherence. Room work needs scoped run state, configuration snapshots, cancellation, and rejection of stale results. (`backend/docs/03-rest-api-design.md` §5; `04-agent-orchestration.md` §§3, 6; `02-domain-model.md` §2.8.)

5. **Privacy claims exceed the design.** “Holdings never leave the machine” conflicts with passing portfolio context to an arbitrary model endpoint. A single bearer token does not establish user ownership. Tool allowlists and write approvals are deferred, but become foundational when bots use user-connected services. (`backend/docs/06-security-and-config.md` §§2–5; `04-agent-orchestration.md` §§2, 10.)

6. **Provenance and schemas need strengthening.** `SourceRef` contains only display strings; checking whether a number appears in those strings does not prove support. Source arrays lack minimum lengths despite mandatory-source prose. Authentication errors remain outside the formal contract. (`contracts/openapi.yaml`, schemas `SourceRef`, `Lede`, `Dispatch`; `backend/docs/03-rest-api-design.md` §2; `04-agent-orchestration.md` §4.)

7. **Synthetic coverage is incomplete as a specification.** The listed examples include one ready-thread golden; the full scenario/risk-band matrix and horizon/coverage behavior still need authoring. Bypassing persistence entirely in synthetic mode would also leave the browser acceptance path unable to prove restart durability. (`backend/docs/02-domain-model.md` §7; `05-persistence.md` §6; `07-testing-and-contracts.md` §§3, 6.)

## Carry-over vs Rebuild

| Carry over as requirements/design references | Rebuild in the new repository | Do not carry over |
|---|---|---|
| Night Wire palette, typography, dispatch rail, source inspection, visible dissent | Room navigation, membership controls, conversational timeline, bot activity and service controls | Mockup JavaScript, CSS implementation, existing React scaffold |
| REST/SSE conventions, safe problems, revisions, replay, idempotency | Room/user/message/run contracts and authorization-scoped events | Exact old endpoint completeness as the new product’s definition of done |
| Server-owned calculations, provenance, capability-based providers | Domain services, adapters, persistence, harness execution and validation | Existing Python modules or presumed shared core |
| Synthetic-first delivery, fixture traceability, browser/a11y gates | New fixtures, validators, generated clients and tests | Plugin manifests, lifecycle hooks, slash-command counts, MCP compatibility obligations |
| Local-first operation and private data boundaries | Protected credential storage, user grants, memory lifecycle | Shared `~/.env` loading, baked frontend tokens, automatic paid-provider activation |

Preserve source references and attribution for adopted specifications. The mock remains a visual reference, not code to port. (`DESIGN.md`, “Overview”–“Components”; `frontend/docs/06-web-ui-plan.md` §§7–10; `docs/redesign.md` §§3.5, 3.9.)

## Proposed PRDs (table + bullets)

Suggested IDs are provisional. Number requirements within each document and reference them as, for example, `NW-002/R003`.

| ID / title | One-line scope | Dependencies/order |
|---|---|---|
| **NW-001 — Standalone Night Wire Foundation** | Independently runnable local application, new contract and durable service foundation | First; incorporate NW-004 ownership/security requirements immediately |
| **NW-002 — Rooms and Multi-Bot Conversation** | Persistent rooms where users and participating bots exchange messages | NW-001; ownership model agreed with NW-004 |
| **NW-003 — Bot Harness and Grounded Execution** | Bounded bot collaboration, tool execution, provenance and recovery | NW-001/002 plus NW-004 authorization boundaries |
| **NW-004 — User Services, Memory and Privacy** | User-owned connections and memory with explicit sharing and revocation | Design alongside NW-001; required before real service access |
| **NW-005 — Deterministic Qualification and Release** | Reproducible synthetic acceptance and separately gated live qualification | Begins with NW-001; gates every increment |

### NW-001 — Standalone Night Wire Foundation

- **R001:** Create an independently installable application in a new repository, with no imported implementation from this repository and no Claude Code dependency.
- **R002:** Define the new OpenAPI/SSE baseline before implementation; document retained, changed, and removed old-contract obligations.
- **R003:** Implement durable domain state, migrations, transactional state/event writes, safe errors, and replay recovery.
- **R004:** Recreate Night Wire’s visual language with server-owned derived facts, responsive layouts, keyboard access, and reduced motion.
- **R005:** Provide short supported setup/start/diagnostic commands and explicit synthetic/live selection.

**Acceptance/verification:** Clean installation starts synthetic mode without keys; browser flows pass against the actual backend; restart preserves durable state; screenshots at 1440/960/390 and accessibility checks pass. Trace to TQ-024 and `backend/docs/01-architecture.md` §§5–7.

**Non-goals:** Desktop packaging, plugin compatibility, old-code migration, distributed deployment.  
**Risk/open decision:** Finance-first product versus general-purpose room platform; establish which existing financial panels remain launch requirements.

### NW-002 — Rooms and Multi-Bot Conversation

- **R001:** Define users, rooms, memberships, bot identities, room-specific bot participation, messages, replies, and runs as distinct entities.
- **R002:** Support room creation/reopening, authorized bot join/remove actions, user follow-ups, direct mentions, and attributed bot-to-bot replies.
- **R003:** Specify who may trigger a bot, which history joining bots receive, and when conversation stops or awaits the user.
- **R004:** Scope timelines, activity, unread state, events, and configuration to the room; switching views must not redirect ongoing work.
- **R005:** Preserve prior messages; revised conclusions identify the run and configuration that superseded them.

**Acceptance/verification:** A user and two bots complete a multi-turn exchange; a bot addresses another bot; removal prevents subsequent participation; concurrent rooms and reconnects preserve correct attribution and ordering.

**Non-goals:** Public discovery, federation, unlimited autonomous chatter.  
**Risk/open decision:** Single human owner with several rooms, or multiple human participants at launch; chief-led versus peer conversation.

### NW-003 — Bot Harness and Grounded Execution

- **R001:** Configure bot identity, instructions, model selection, tool permissions, and room participation independently.
- **R002:** Enforce bounded turns, time, concurrency, tool calls, and retries; provide user stop and visible terminal run states.
- **R003:** Execute tools through authorization-checked services and validate outputs before publication.
- **R004:** Link factual claims to structured evidence identifiers, source times, tool runs, and derivations; preserve dissent without requiring unanimity.
- **R005:** Record model/configuration versions and define partial success, unavailable capabilities, interrupted work, and stale-result handling. Never silently substitute demo content or another model.

**Acceptance/verification:** Scripted bots demonstrate collaboration and termination; unavailable tools and invalid outputs produce defined states; cancellation blocks late publication; every displayed financial calculation traces to deterministic service output.

**Non-goals:** Trading, arbitrary shell execution, unrestricted bot installation.  
**Risk/open decision:** Initial supported model/harness and tools; strict versus partial completion. Sources: `backend/docs/04-agent-orchestration.md` §§3–9.

### NW-004 — User Services, Memory and Privacy

- **R001:** Authenticate users and enforce ownership/membership on every resource, tool invocation, memory retrieval, and event replay.
- **R002:** Bind connections to their owner; grant narrowly scoped bot/room access without exposing credentials in prompts, messages, bundles, or logs.
- **R003:** Separate conversation history from durable memory; specify consent, visibility, provenance, correction, deletion, retention, and export.
- **R004:** Make external data disclosure explicit; enforce approved destinations and permitted data classes.
- **R005:** Keep paid AI calls disabled by default; require explicit run authorization. Require approval for any supported consequential write.
- **R006:** Enforce local binding, protected storage, safe rendering, redaction, and fail-closed revocation.

**Acceptance/verification:** Controlled isolation tests cover users, rooms, tools, memory and SSE; revoked grants stop subsequent access; deletion covers derived memory and documented backup limits; synthetic runs access neither real credentials nor private stores.

**Non-goals:** Enterprise SSO, organization administration, public multi-tenancy.  
**Risk/open decision:** Memory backend and retention defaults; initial service connections and read-only/write scope.

### NW-005 — Deterministic Qualification and Release

- **R001:** Use the production service/persistence path with synthetic adapters and isolated temporary storage.
- **R002:** Pin clocks, identifiers, bot outputs, tool results and scheduling inputs; prohibit external network/model calls.
- **R003:** Author fixtures for room membership, bot interaction, service grants, memory visibility, failures, cancellation, replay and restart.
- **R004:** Maintain requirement → contract → fixture → test traceability; gate schema/type drift, browser flows, accessibility and visual review.
- **R005:** Separate synthetic correctness from live capability evidence; live qualification uses approved providers without implicit billing.

**Acceptance/verification:** Two clean scripted runs produce equivalent state/events; blocked outbound access passes; real-backend browser tests pass without MSW; release evidence identifies build, configuration, checks and remaining gaps.

**Non-goals:** Claims of investment quality from fixtures, exhaustive benchmarks.  
**Risk/open decision:** Supported platforms and measured latency targets; adapt `frontend/docs/04-data-requirements.md` §4 rather than inheriting unmeasured promises.

## Open Decisions

1. **Launch audience:** one local owner, multiple local profiles, or shared human rooms?
2. **Product boundary:** finance-first Night Wire, or general rooms with finance as one bot/service collection?
3. **Conversation control:** invited bots only; mention-triggered, chief-orchestrated, or bounded peer replies?
4. **Initial integrations:** which model/harness, user services, and memory store constitute the smallest complete product?
5. **Disclosure and actions:** what may leave the host, and are all initial service tools read-only?
6. **Compatibility:** adopt a fresh contract baseline in the new product, or preserve any external consumers? No compatibility requirement should be inferred from the old tickets.