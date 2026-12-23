## Architecture Review

**Build a new standalone application, using the existing documents as design references, with no inherited implementation.** Retain FastAPI/Pydantic, REST mutations plus SSE notifications, SQLite, provenance, and contract-first development. Replace the singleton financial desk with rooms, identities, messages, and durable execution records. The existing backend is explicitly unimplemented (`backend/README.md`, status).

The reusable foundations are asynchronous creation, server-owned derived facts, transactional revisions/events, replay, polling fallback, and RFC 9457 errors (`contracts/README.md`; `backend/docs/01-architecture.md` §§5–8). Portfolio, mandate, lede, and dissent become optional financial workflow features.

Resolve these design conflicts before writing PRDs:

- Partial success is allowed by `contracts/contract-matrix.md`, backend SHOULD obligations, but strict failure is selected in `backend/docs/04-agent-orchestration.md` §5.
- Synthetic mode bypasses SQLite in `backend/docs/05-persistence.md` §6, undermining persistence and recovery coverage promised by doc 07.
- Authentication and authorization are absent from the OpenAPI security model; 401/403 need first-class contracts.
- `SourceRef` contains only display strings; it cannot establish durable evidence identity. Required nonempty sources are also not enforced by `minItems` (`contracts/openapi.yaml`, `SourceRef`, `Dispatch`, `Lede`).
- Global agent status and unfiltered session/mandate events cannot safely represent multiple rooms.

Start the independent product’s own `/api/v1`; do not claim compatibility with TerminalQ’s API.

## Room & Bot Runtime

Use these resources:

| Resource | Responsibility |
|---|---|
| `User`, `Bot` | Human identity; versioned bot definition, owner, adapter, capabilities |
| `Room`, `Member` | Conversation policy; human/bot membership, role, granted history access |
| `Message` | Author, content blocks, reply reference, visibility, revision, citations |
| `Turn` | One bot execution, trigger, parent turn, input checkpoint, policy version, outcome |
| `ToolCall`, `Approval` | Requested operation, execution state, authorization decision |
| `MemoryItem`, `ServiceBinding` | Scoped knowledge; user-owned service connection |
| `Presence` | Expiring connection/activity state, separate from durable execution |

Expose room/member CRUD, paginated messages, turn creation/read/cancellation, tool-call inspection, approval decisions, memory operations, and service bindings. Human messages and bot executions remain separate: accepting a message does not mean every bot must respond.

A room owner invites a bot through membership creation. The server checks ownership, capabilities, history visibility, and room policy. Joining grants neither private memory nor service credentials.

Default scheduling: explicit mentions or a selected bot, one active turn per bot per room. An explicit fan-out request permits parallel replies against the same message checkpoint. Each bot gets its own message and outcome; a failed participant does not erase successful replies. Optional synthesis is another turn.

Bot-to-bot handoffs create child turns with explicit recipients and causal links. Bound hops, elapsed time, generated messages, and tool calls; bot messages do not automatically trigger every bot.

Adapters expose capability discovery, start, normalized public events, cancellation, and terminal outcome. Implement a synthetic adapter first, then one local-model adapter; add Codex/Pi/Hermes-style adapters against this contract. Record actual harness/model versions and unsupported capabilities. Never silently substitute models.

Context assembly records the room checkpoint, bot/policy version, selected messages, authorized memory, and tool definitions. Retrieval filters precede ranking. Treat retrieved content as evidence, not authority; context summaries retain source references. Private harness reasoning is excluded from chat and replay.

Use queued/running/awaiting-approval/completed/failed/cancelled/interrupted states. Persist scheduling intent before acknowledging requests. Deadlines and cancellation propagate to child work; generation fencing rejects late output. Cancellation cannot undo completed external effects.

This replaces the fixed pipeline and mutable re-brief in `backend/docs/04-agent-orchestration.md` §§3,6: policy changes create new, linked turns without rewriting historical answers.

## Tools

Use versioned manifests declaring input/output schemas, side effects, scopes, service requirements, timeouts, output limits, and network/filesystem needs. Registry admission requires operator approval; model-generated text cannot register executables.

Authorize every invocation using the intersection of:

- User delegation and service ownership.
- Room policy and membership.
- Bot capabilities.
- Tool-specific grants and approval requirements.

An approval binds the exact tool version, arguments, target service/account, requesting principal, expiration, and permitted execution count. Recheck authorization at execution; changed arguments require a new decision. Bots cannot approve themselves.

Run executable tools in isolated workers with scoped directories, restricted egress, resource limits, and minimal environments. Broker service credentials outside the model context. A subprocess alone is not a sandbox.

Stream bounded `tool.started`, `tool.output`, and terminal events into chat, with larger artifacts referenced separately. Validate and sanitize output before rendering. Record actor, turn, tool version, authorization decision, timings, outcome, and evidence references without duplicating sensitive payloads into operational logs.

Extend the provenance envelope from `docs/redesign.md` §§3.3,3.6 with stable evidence IDs, source/version, retrieval time, locator, and visibility. Citations support inspection; they do not prove factual correctness. External writes require durable operation identities; uncertain outcomes must be reconciled rather than blindly retried.

## Memory & User Services

Separate three scopes:

- **User:** private preferences and facts; sharing requires an explicit grant.
- **Room:** deliberately shared knowledge, governed by membership and history policy.
- **Bot:** operational memory partitioned by owner and room; never a global cross-user store.

Capture is explicit or enabled through a visible policy. Store origin message/evidence, subject, scope, author, timestamps, confidence, retention, and supersession links. Model inferences remain distinguishable from user-confirmed facts.

Recall returns authorized items with citations and records which versions entered a turn. Permission revocation invalidates retrieval caches and pending context; already disclosed information cannot be recalled from recipients.

Provide export, correction, deletion, and retention controls. Forgetting covers source content, embeddings, summaries, caches, artifacts, and replay payloads. Keep only non-content deletion markers where needed. Disclose backup expiry and prevent restored backups from resurrecting deleted knowledge.

A `ServiceBinding` identifies owner, provider, account, granted scopes, expiry, status, and an opaque credential reference. Portfolio/book, market data, watchlists, and notifications become service adapters rather than global resources. Cache keys include authorization scope.

Connection authorization and disclosure are separate: permission to read a user’s portfolio does not authorize publishing it to a room. Require an audience decision before retrieval into shared context.

## Security, Privacy & Isolation

Retain loopback binding, Host/origin allowlists, safe errors, restricted file permissions, and local-first packaging (`backend/docs/06-security-and-config.md` §§1–5). Require authentication by default; fixture-only tests may explicitly disable it. User-bound services require distinguishable principals, not one shared bearer identity.

Enforce object authorization on REST reads, writes, artifacts, SSE replay, and live delivery. Membership revocation terminates access immediately. Presence is advisory and never an authorization source.

Do not inherit global `~/.env` loading or build-time `VITE_API_TOKEN` delivery. Keep service tokens in an OS credential store or protected broker; never expose them to browser bundles, chat, model prompts, or runner environments. OAuth integrations use established libraries and narrowly scoped grants.

Local storage does not imply local processing. Before external execution, show the selected destination and permitted data categories. Pay-per-token execution remains disabled unless explicitly authorized for that run.

Use one application service and SQLite WAL initially. Short transactions commit state, revisions, durable work, and events together. Network/model calls occur outside transactions. Parallel bots submit independent results; database constraints and optimistic concurrency protect mutations. Require `If-Match` for conflicting edits.

Idempotency keys are scoped by principal, operation, and room, claimed atomically, and bound to request content. Specify retention and retry behavior. Do not promise exactly-once external effects.

SSE envelopes carry event ID, room sequence, resource revision, actor, turn, and causal reference. Provide:

- At-least-once delivery with client deduplication.
- A snapshot watermark and gap-free replay-to-live transition.
- Persisted, ordered message chunks and a canonical final message.
- Authorized replay, bounded queues, heartbeat, reset, and polling fallback.

Tail committed events so a crash between commit and notification does not strand connected clients. Presence may be ephemeral and refreshed after reconnect.

Version migrations, take consistent SQLite backups, protect artifacts and backups, and test restoration. Restore credentials separately. Ship a supported start/backup/restore CLI and bundled browser UI first; desktop packaging follows browser acceptance (`frontend/docs/06-web-ui-plan.md` §§8–10).

## Testability & Synthetic Mode

Preserve the spec → examples → matrix → generated types → implementation workflow (`backend/docs/07-testing-and-contracts.md` §§1–3).

Synthetic mode must exercise the **real database, migrations, scheduler, authorization, event log, and SSE path**. Replace only external models/services, time, IDs, and scheduling decisions. Use a separate temporary/demo database, no credentials, and blocked outbound networking.

Script scenarios for parallel replies, handoffs, approvals, failures, cancellation, expired membership, service revocation, duplicate submissions, and restart recovery. Determinism means identical initial state plus ordered inputs produces identical results—not that repeated identical messages collapse into one identity.

Playback reconstructs recorded public events without executing tools. Sensitive recordings retain authorization and deletion controls.

“Done” requires schema-valid fixtures; generated-type drift checks; contract tests; transactional idempotency/concurrency tests; isolation and revocation tests; reconnect/reset/crash tests; migration/restore tests; and Playwright against the real synthetic backend. Cover keyboard access, reduced motion, responsive layouts, citations, approvals, and polling fallback. This extends the existing matrix and UI plan §§4–7; no tests were executed for this document-only review.

## Proposed Requirements (R###)

- **R001:** New repository, independent package/configuration, no inherited implementation.
- **R002:** Specify every resource, lifecycle, event, authorization rule, and error in contracts.
- **R003:** Persist messages, turns, scheduling intent, and events transactionally.
- **R004:** Support bounded parallel replies and explicit causal handoffs.
- **R005:** Enforce tool grants, exact-operation approvals, and worker isolation.
- **R006:** Partition memory/services and enforce audience-specific disclosure.
- **R007:** Provide replay, deduplication, snapshot watermarks, cancellation, and recovery.
- **R008:** Provide retention, forget/export, migrations, backup, and verified restore.
- **R009:** Exercise production control paths in deterministic, network-blocked synthetic mode.
- **R010:** Gate delivery on contract, isolation, recovery, accessibility, and browser acceptance.
- **R011:** Require explicit external-processing selection and run-specific paid-API authorization.

## Open Decisions

1. Single local owner initially, or authenticated multi-human rooms at launch?
2. Which live harness is first, and can its tool paths enforce broker policy?
3. Does joining expose prior history, and can rooms contain private messages?
4. Which service writes and memory capture policies are permitted initially?
5. What replay, content, and backup retention periods apply?

Shared Hindsight recall was unavailable in this session; this review relies on the supplied repository documents.