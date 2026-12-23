Architecture Review

Build a new, standalone, local-first application whose primary abstraction is a persistent room of participants, not a financial desk answering questions. Night Wire becomes the first application profile: five configured bots, financial tools, a mandate, a book, and a provenance-aware synthesis workflow. The underlying platform must work without any financial concepts.

Retain the design principles, not the implementation. The existing backend is explicitly unimplemented and single-user (backend/README.md:3,46–58). Reject the shared TerminalQ package and in-place migration decisions in backend/docs/01-architecture.md §10 and docs/redesign.md §4, D8. Author new code, contracts, fixtures, and migrations in the new repository.

Retain:

- FastAPI, Pydantic v2, SQLite WAL, Alembic, REST commands and SSE notifications.
- OpenAPI 3.1 as the interface authority, generated TypeScript types, RFC 9457 errors, UTC timestamps, server-owned derived facts.
- Asynchronous execution, transactional state changes, replayable events, structured provenance, deterministic synthetic mode.
- The mockup’s participant rail, attributed dispatches, expandable sources, activity indicators, and contextual panels.

Replace the singleton desk, fixed roster, global mandate, one-question thread, and mandatory chief with first-class resources. The limitations are explicit in backend/docs/02-domain-model.md §§1,8 and backend/docs/03-rest-api-design.md §§5,7.

Recommended resource model, under a fresh /api/v1:

    Room              Membership, policies, history, configuration
    Member            Human or bot identity, role, join/leave state
    Bot               Versioned definition, harness, capabilities
    Message           Author, content blocks, reply parent, visibility
    Turn              Trigger, execution plan, state, deadline
    BotRun            Individual bot execution within a turn
    ToolCall          Invocation, authorization, result, provenance
    Approval          Pending decision, approver, expiry, outcome
    MemoryItem        Scoped fact, source, lifecycle, permissions
    ServiceBinding    User-owned service connection and grants
    Presence          Ephemeral availability and activity
    Artifact          Versioned structured result or attachment

Expose /rooms/{id}/members, /messages, /turns, /events and /memory; /bots for definitions; /me/services and /me/approvals for personal resources. Keep room navigation and unread state per user, never process-global.

Separate the durable transcript from derived presentations. A financial lede becomes a synthesis message referencing contributing messages; dissent becomes a typed relationship. A mandate change creates a superseding analysis turn rather than rewriting historical answers. Preserve the original evidence and configuration version.

The current contract needs reconciliation before adaptation. contracts/openapi.yaml:213–214 says focus_agent narrows execution; contracts/contract-matrix.md rows 9 and 12 also describe filtering. Separate addressing from display filtering. The four-specialist flow in contracts/README.md:91–94 differs from the five-dispatch completeness rule in backend/docs/02-domain-model.md:47–49. Completion must derive from the execution plan, not roster size.


Room & Bot Runtime

A bot definition describes identity, prompt version, harness adapter, model preferences, tool requirements, and supported output types. Joining creates a room-specific membership with explicit grants; it does not automatically grant historical access, service credentials, or permission to speak indefinitely.

Support four routing policies:

- Mention: only explicitly addressed bots respond.
- Round-robin: a moderator assigns the next speaker.
- Parallel: selected bots respond independently to a common snapshot.
- Panel: specialists respond, then a synthesizer consumes their attributed results.

Default to mention-driven replies. Bot-to-bot handoffs are explicit scheduler requests with target, purpose, parent run, and remaining budget. Bound depth, fan-out, total calls, elapsed time, and token consumption. Ordinary bot messages must not recursively trigger every other bot.

POST /rooms/{id}/messages persists the message and scheduling intent atomically, returns 201 immediately, and starts asynchronous execution. Each turn records the triggering message, input sequence watermark, participant snapshot, and policy version. Parallel replies retain causal links regardless of completion order.

BotRun states: queued, running, awaiting_approval, completed, failed, cancelled, timed_out. Turns may finish partially; one unavailable specialist need not discard successful replies. Cancellation propagates to adapters and pending tool calls; execution-generation checks reject late results.

Define a harness adapter protocol supporting capability discovery, start, streamed output, tool requests, cancellation, health, and normalized errors. Implement synthetic and local-model adapters first. Codex-, Pi-, and Hermes-style harnesses are optional adapters, not architectural dependencies. Use supported integration interfaces and require adapters to disclose autonomous capabilities. A harness that cannot submit to platform authorization cannot receive privileged tools or data.

Assemble context centrally: versioned system policy, bot instructions, authorized room history, selected memories, relevant artifacts, and tool schemas. Record input references, prompt/model versions, and truncation decisions. Treat retrieved content as evidence, not instructions.

This generalizes backend/docs/04-agent-orchestration.md §§2–7 without hardcoding specialist roles or synthesis order.


Tools

Create a versioned capability registry inspired by docs/redesign.md §§3.3,3.6. A manifest declares tool identity, input/output schemas, required scopes, effect classification, service dependencies, permitted destinations, resource limits, and approval policy.

All calls pass through a broker. Effective authority is the intersection of user grants, room policy, bot grants, service scopes, and invocation-specific approval. A model proposes calls; the broker authorizes and executes them.

Separate read-only, private-data access, external disclosure, and state-changing actions. Require explicit approval for sensitive disclosure and consequential writes. Bind approvals to the exact normalized arguments, acting identity, destination, resource, and expiry. Changed arguments require another decision. Bots cannot approve their own requests.

Run external tools in isolated workers with restricted filesystem access, bounded resources, and deny-by-default network access. Do not inherit the application’s environment or credential store.

Represent tool activity as expandable chat blocks: requested, awaiting approval, running, progress, completed, failed. Stream sanitized progress rather than unrestricted subprocess output. Persist structured results with source identifiers, observation and retrieval times, cache status, warnings, confidence, and originating call ID.

Maintain a separate redacted audit trail recording actor, authorizer, tool version, policy decision, outcome, and correlation IDs. Preserve the original design’s prohibition on money-moving operations for the initial financial profile (backend/docs/04-agent-orchestration.md §3).


Memory & User Services

Memory is an authorized resource, not unlimited transcript injection.

Define distinct scopes:

    User-private         Personal preferences and facts
    User–bot             Relationship-specific continuity
    Room-shared          Explicitly shared knowledge
    Room–bot             Bot working knowledge within one room
    Run-local            Temporary execution context

Each MemoryItem records owner, scope, visibility, source message or artifact, capture method, confidence, creation time, expiry, and supersession history. Start with explicit saves and suggested memories requiring confirmation. Use SQLite full-text retrieval initially; embeddings are optional and inherit identical access rules.

Authorize candidates before ranking or context assembly. Cite recalled memories through permission-checked references. Never expose private citation titles through a shared ledger.

Support inspection, correction, export, expiration, and forgetting. Forgetting removes active records, search indexes, cached summaries, and derived retrieval entries. Explain separately what remains in historical messages, audit metadata, and expiring backups.

A ServiceBinding belongs to a user, not a bot. Portfolio/book, market data, watchlists, and notifications are service adapters with independent grants and revocation. Store account references and scopes in SQLite; retain tokens in the OS credential store through a dedicated credential broker.

A bot may privately analyze Alice’s holdings without permission to publish them into a shared room. Reading and disclosing are separate authorizations. Default sensitive results to a private response; sharing requires an explicit audience decision.

Partition caches by account and authorization context. Revocation invalidates pending grants, cached access, and future execution immediately.


Security, Privacy & Isolation

Replace the optional shared bearer-token assumption in backend/docs/06-security-and-config.md §§1–3 with authenticated principals and resource-level authorization, even when the initial deployment has one human. Enforce membership and visibility on REST, SSE replay, artifacts, search, exports, and tool results.

Retain loopback binding, strict Host/origin allowlists, CSP, no-store responses, redacted logs, and restrictive file permissions. Use short-lived application sessions; never embed service credentials in browser bundles. Remote hosting is a separate security milestone.

Use SQLite WAL with one serialized writer, concurrent readers, foreign keys, and short transactions. Persist messages, execution jobs, revisions, idempotency records, and outbound events atomically. Publish only committed events. Introduce durable job leases and recovery rather than relying solely on in-process tasks.

External writes require provider-supported idempotency or reconciliation. An interrupted operation with uncertain outcome must not be blindly retried.

Require Idempotency-Key on retriable creation operations, scoped by actor and operation. Reusing a key with different input returns 409. Use ETags and If-Match for competing policy, membership, and configuration changes.

Every durable event carries event ID, room ID, room sequence, entity ID/version, type, timestamp, and causation ID. Define message.created, message.finalized, member.joined, member.left, turn.status, bot_run.status, tool_call.status, approval.requested, approval.resolved, memory.updated, and artifact.created.

Use authenticated fetch-based SSE, Last-Event-ID replay, bounded subscriber queues, heartbeat, and stream.reset followed by a consistent snapshot with watermark. Guarantee ordered, at-least-once delivery; clients deduplicate. Keep presence, typing, and token deltas ephemeral, with final content durable. Private events require separate authorized delivery, not client-side filtering.

Use tested Alembic upgrades, consistent SQLite backup snapshots, encrypted backups, documented restoration and retention. Exclude credentials from backups. Package the proven web application later as a desktop shell with a loopback sidecar, following frontend/docs/06-web-ui-plan.md §§8–10.


Testability & Synthetic Mode

Retain the contract-first workflow in backend/docs/07-testing-and-contracts.md §§1–7 and the UI testing strategy in frontend/docs/06-web-ui-plan.md §§4–7.

Author golden REST payloads and complete, schema-validated SSE transcripts. The existing contracts/validate.py:86–112 validates JSON examples but not the illustrative events.stream.txt; the new validator must cover both framing and payloads.

Synthetic mode runs the real scheduler, authorization broker, persistence, and event stream using scripted adapters, fixed clocks, deterministic IDs, and controlled completion order. Block external network access and isolate the synthetic database. Playback reconstructs recorded outcomes without repeating side effects.

Required scenarios include parallel replies, handoff limits, approval denial and expiry, cancellation, conflicting writes, restart recovery, reconnect after pruning, private-service access, memory deletion, member removal, and mandate re-analysis.

Done means OpenAPI validation, generated-type drift checks, Schemathesis, state-machine tests, migration/restore tests, SSE replay tests, and Playwright against the real synthetic backend all pass. Include two independent user sessions, accessibility checks, and responsive visual regression. Live integrations remain opt-in.


Proposed Requirements (R###)

R001. The application shall build and run independently of TerminalQ and its repository.

R002. Rooms shall support multiple human and bot memberships with independently enforceable permissions.

R003. Every bot response shall identify its author, triggering turn, and relevant evidence.

R004. The scheduler shall support addressed, sequential, parallel, and synthesized responses with bounded handoffs.

R005. Every harness shall implement the common execution lifecycle and enforce cancellation.

R006. Every privileged invocation shall pass through centralized authorization and audit.

R007. Sensitive disclosure and consequential writes shall require an authorized, invocation-bound decision.

R008. Private memory and service data shall remain inaccessible outside their granted scope.

R009. Concurrent mutations shall preserve committed messages, reject stale configuration writes, and suppress duplicate submissions.

R010. Reconnecting clients shall converge on authoritative state without duplicate visible messages.

R011. Interrupted external operations shall recover without uncontrolled duplicate effects.

R012. Users shall be able to inspect, revoke, export, and forget scoped memory and service connections.

R013. Synthetic scenarios shall reproduce identical durable outcomes without external dependencies.

R014. Every shipping capability shall map to a contract operation or event, fixture, automated test, and acceptance criterion.


Open Decisions

- Initial deployment: one human with multiple bots, or multiple authenticated humans from launch? Design for both; release local single-human first.
- Bot autonomy: permit unsolicited participation and scheduled activity, or require explicit triggers? Default to explicit triggers.
- Third-party harnesses: trusted built-ins only, or independently installed extensions? Start with reviewed adapters.
- Data residency: which model destinations may receive private context? Default to local processing.
- Memory policy: explicit saves only, or automatic capture with review? Start with explicit consent.
- Financial positioning: primary branded application or optional room profile? Keep finance as the first complete profile, not the platform’s core schema.
