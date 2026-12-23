# Ticket Review


Recommendation: build a standalone, local-first multi-bot application in a new repository. Night Wire should be its first fully realized room, not the architecture of every room. Preserve the product experience and engineering guarantees, not the plugin's implementation or deployment model.

- TQ-023 — Architecture. The strongest foundation is its diagnosis: missing domain models, unreliable provenance, uncontracted providers and orchestration duplicated in prose. The proposed pure domain core, structured storage, capability registry and provenance envelopes address those problems. Its MCP-first interface and in-place migration decisions are superseded by the standalone direction. (tickets/TQ-023-redesign-v2.md:8–11,35–50; docs/redesign.md §§1–3,8)

- TQ-024 — Experience. Night Wire has unusually good implementation guidance: approved visual reference, component boundaries, interaction states, accessibility expectations and browser-first verification. Preserve the attributed wire, visible dissent, configurable mandate and inspectable sources. The existing scaffold is explicitly a placeholder, not a foundation to migrate. (tickets/TQ-024-web-ui-build.md:14–40; frontend/README.md:6–8; frontend/docs/01–06)

- TQ-025 — Services. REST commands, SSE notifications, recoverable snapshots, transactional revisions, structured agent outputs and deterministic synthetic operation are sound choices. The backend is design-only. Its assumption that providers, storage and analytics can be reused must become explicit new-build scope. (tickets/TQ-025-rest-backend.md:15–48; backend/README.md:3–4; backend/docs/01-architecture.md §§2–6)

The product's enduring differentiator is a configured team that produces an auditable answer, including disagreement. The new room model should extend this promise rather than replace it with generic chat. (PRODUCT.md §§Product Purpose, Product Principles)

# Gaps & Risks


1. A thread is not a room. The current model has one question per thread, a fixed roster, one process-wide active thread and no follow-ups. It lacks membership, durable conversation, replies, participant identity and independent room state. These are new domain objects, not optional fields on Thread. (backend/docs/02-domain-model.md §§1,8; backend/docs/05-persistence.md:31–69)

2. Orchestration is underspecified for conversation. Parallel specialists reporting to a Chief is not bot-to-bot interaction. There is no turn arbitration, delegation policy, loop prevention, cancellation or shared execution budget. Per-agent tool allowlists and cross-turn memory are explicitly deferred. (backend/docs/04-agent-orchestration.md §§3,10)

3. Participation semantics conflict. The OpenAPI description says focus_agent narrows orchestration; the matrix describes client filtering. The contract walkthrough files four specialist dispatches, while the domain requires five including ATLAS. Define addressing, filtering, participation and completion separately. (contracts/openapi.yaml:213–214; contracts/contract-matrix.md rows 2,12; contracts/README.md:91–94; backend/docs/02-domain-model.md:47–49,93)

4. The golden fixtures are incomplete. I confirmed 11 operations, nine paths and 19 JSON examples, but only one complete ready-thread fixture, for balanced AAPL. The mock contains other scenarios, not a complete executable fixture matrix. The conservative AAPL stance is CAP NOW in the mock/domain but CAP, THEN REBALANCE in the backend test plan. Resolve before treating fixtures as authoritative. (contracts/examples/; frontend/mockups/night-wire.html:665,748; backend/docs/02-domain-model.md:75; backend/docs/07-testing-and-contracts.md:50–54)

5. Schema validity does not establish financial correctness. The largest-holding cap rule conflicts with the example flagging AAPL instead of the larger VTI holding; eligible securities need defining. SourceRef contains display text, not structured evidence linking individual claims to facts and timestamps. (backend/docs/02-domain-model.md:29–46; contracts/examples/portfolio.json:7–30,65–72; contracts/openapi.yaml:721–732)

6. Privacy assumptions change materially. Loopback plus a shared bearer token is not user identity or service authorization. The design promises holdings stay local while proposing model calls using portfolio context. Specify permitted data flows, model trust boundaries, memory access and revocation before live integration. (backend/docs/04-agent-orchestration.md §§2,5; backend/docs/06-security-and-config.md §§2–5)

7. Reliability rules need reconciliation. Strict specialist failure versus partial success, replacement of historical answers during re-briefing, and active-thread selection at creation versus completion can produce inconsistent histories. Synthetic fixtures served without a database also leave persistence and replay insufficiently exercised. (contracts/contract-matrix.md §§Backend obligations; backend/docs/03-rest-api-design.md §5; backend/docs/04-agent-orchestration.md §§3,5,9; backend/docs/05-persistence.md §6)

# Carry-over vs Rebuild


Carry over as specifications:

- Night Wire's amber masthead, dispatch rail, editorial hierarchy, keyboard interaction, responsive layouts and visible provenance. (DESIGN.md §§Overview, Layout, Do's and Don'ts)
- Server-owned calculations and verdicts, structured evidence, explicit dissent, synthetic labeling and no silent example-data substitution.
- Contract-first development, generated types, shared fixtures, RFC 9457 problems, replayable SSE, polling recovery, SQLite transactions and browser-based acceptance tests.

Rebuild from scratch:

- Application lifecycle, identity, room membership, message/event contracts, orchestration, tool execution, user services, memory, storage, financial analytics, provider integrations and UI.
- Treat the current OpenAPI as a requirements baseline. Establish a new room-native contract and map each existing matrix obligation to retained, revised or retired behavior.

Do not carry over:

- Claude Code dependency, MCP stdio as the application boundary, slash-command catalogues, lifecycle hooks, markdown as live storage, legacy migration phases or tool-count parity.
- Mock JavaScript arithmetic, keyword routing, hardcoded demo values as live policy, global active-thread state, fixed five-agent invariants or automatic access to the user's entire book.

# Proposed PRDs


    ID      Title                           Scope                              Depends on
    NW-01   Standalone Harness              Runtime, contract, store, test rig  —
    NW-02   Rooms and Bot Runtime           Persistent multi-party conversation NW-01
    NW-03   Personal Services and Memory     User-bound capabilities and policy NW-01, NW-02
    NW-04   Night Wire Finance Room         Approved experience and domain     NW-01, NW-02
    NW-05   Live Intelligence               Real models, data and verification NW-03, NW-04

NW-03 and NW-04 can proceed in parallel once room and identity contracts stabilize. Synthetic operation is a release requirement throughout, not a final testing project.

NW-01 — Standalone Harness

- R001: Launch a self-contained local web application and API without Claude Code, MCP clients, provider keys or the old repository.
- R002: Specify room-native REST/SSE resources, errors, authentication, idempotency, revisions, replay and snapshot recovery in OpenAPI.
- R003: Provide migrated SQLite storage, explicit ownership, transactional event persistence and interrupted-run recovery.
- R004: Inject clock, IDs, scheduling, model and tool adapters. Isolate synthetic and live stores.

Acceptance: fresh installation reaches a working synthetic room; identical scripted runs reproduce events and snapshots with outbound network blocked; restart, duplicate submission, replay expiry and polling recovery pass integration tests. Validate schemas and generated-client drift in CI.

Non-goals: desktop packaging, hosted tenancy, legacy compatibility.

Risk/decision: avoid designing a distributed platform before proving the local application. Confirm deployment model and implementation stack.

NW-02 — Rooms and Bot Runtime

- R001: Create, reopen and archive rooms; invite, remove and inspect bots with stable identities, roles and membership history.
- R002: Persist attributed user and bot messages, replies, mentions, tool activity and run status in an ordered room timeline.
- R003: Support direct addressing, open discussion, bot-to-bot replies and optional Chief-led synthesis. Filtering never changes execution.
- R004: Enforce bounded turns, time and tool budgets, cancellation, duplicate suppression and explicit terminal outcomes.

Acceptance: a user invites two bots; one responds, the other challenges it, and the user follows up without losing context. Verify simultaneous rooms, removal during execution, interrupted runs, bounded reciprocal replies and reconnect without duplicate messages.

Non-goals: autonomous background conversations, public chat federation, unrestricted bot self-invitation.

Risk/decision: runaway conversation and unclear participation. Decide default speaking policy and whether multiple humans share rooms at launch.

NW-03 — Personal Services and Memory

- R001: Bind service connections to authenticated users; authorize each invocation against user, room, bot, capability and permitted scope.
- R002: Separate conversation history, room-shared memory, bot-private memory and user preferences. Record provenance, retention and visibility.
- R003: Provide inspect, correct, forget, disconnect and revoke controls; enforce them during retrieval and execution.
- R004: Keep secrets outside model context and transcripts; minimize outbound data, redact logs and record auditable authorization outcomes.

Acceptance: isolated test identities cannot retrieve one another's memories or service data; revoked access stops subsequent calls; deletion removes eligible retained context; synthetic services exercise the same authorization path.

Non-goals: arbitrary executable plugins, unrestricted external writes, implicit cross-room memory sharing.

Risk/decision: information disclosed through bot replies cannot be undone by later revocation. Decide sharing defaults, retention and approved model destinations.

NW-04 — Night Wire Finance Room

- R001: Recreate the approved desktop and mobile experience with room navigation, persistent conversation, participant controls and the existing finance panels.
- R002: Configure ATLAS, MARA, VIGIL, QUILL and LEDGER as a room preset, not mandatory platform identities.
- R003: Implement server-owned book valuation, mandate policy, sourced dispatches, linked dissent, conflict ledger and versioned re-briefs preserving prior answers.
- R004: Author complete synthetic scenarios for AAPL, drift and NVDA across risk bands, plus scope fallback, missing data and failure cases.

Acceptance: Playwright against the real synthetic service reproduces the approved interactions at 1440/960/390; keyboard, axe, reduced-motion and reflow checks pass. Domain tests verify cap eligibility, rounding, evidence links and no-op mandate changes.

Non-goals: trading, brokerage connectivity, exhaustive financial terminal parity.

Risk/decision: chat growth can overwhelm the editorial hierarchy. Approve a revised room mock and decide whether mandate changes affect only the latest analysis or selected historical analyses.

NW-05 — Live Intelligence

- R001: Implement an approved model gateway and independently authored, schema-validated provider adapters with bounded retries, caching, budgets and provenance.
- R002: Support validated local portfolio ingestion and read-only live analysis; never substitute synthetic holdings or invented facts.
- R003: Validate structured bot outputs before publication; identify missing evidence, stale data and degraded results explicitly.
- R004: Preserve identical application contracts across modes and provide opt-in live verification.

Acceptance: recorded provider fixtures cover schema changes and outages; approved live smoke demonstrates a sourced, multi-turn financial discussion. Verify privacy policy enforcement, cancellation and degraded operation without exposing private data.

Non-goals: every legacy provider, paid-service dependencies, money-moving actions.

Risk/decision: agree the minimum useful provider set, model routing and partial-result policy before expanding coverage.

# Open Decisions


1. Is launch single-human/multiple-bot, or genuinely shared across authenticated human users? Recommend the former with explicit ownership from day one.
2. Is Night Wire the primary product or the first preset of a general-purpose harness? Recommend the latter architecturally, finance-first commercially.
3. Which bot interactions require invitation, explicit mentions or user approval? Recommend bounded, user-initiated discussion.
4. Which memories may persist or cross rooms, and which services may receive private context? Recommend private-by-default, explicit grants and revocable access.
5. Should the new project preserve API compatibility? Recommend a clean room-native contract with traceability to the old matrix, not a compatibility server.
6. What constitutes first release? Recommend a complete offline multi-bot Night Wire experience with tested privacy boundaries, followed by a separately gated live release.
