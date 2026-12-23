# Project: TerminalQ Standalone — Bot Harness, Tools & Grounded Execution

## Summary

Build the execution layer for TerminalQ’s new standalone application. Identifiable bots use authorized room context, memory, and tools to produce attributable answers with inspectable evidence. Users can see what is running, approve specific actions, stop work, and distinguish complete, partial, failed, and interrupted outcomes. This PRD depends on foundation persistence/contracts, room identities/routing, and services/privacy authorization; qualification validates their integration.

Implement a deterministic synthetic adapter first, followed by one explicitly selected local-model adapter. All implementation is new. Night Wire specifications, the previous REST/SSE contract, and backend designs provide provenance, not inherited code or compatibility obligations.

## Problem Statement & Why Now

The previous design describes a fixed specialist desk rather than persistent rooms with independently configured bots. Its strict-failure policy conflicts with partial-result guidance, its live fallback can substitute authored examples, and its display-only source references cannot establish evidence lineage.

Multiple bots accessing user-owned services make execution authorization foundational. Room membership cannot confer service ownership, retrieved content cannot grant permissions, and a model’s proposed action cannot authorize itself. These boundaries must precede live integrations.

## Target Users & Journeys

- A room participant asks selected bots to investigate a question, observes attributable progress, and inspects the evidence supporting each answer.
- A service owner reviews a proposed operation, its destination and disclosure, then approves or rejects that exact request without granting unrelated access.
- A user stops a run and sees which work stopped, which external effects already occurred, and which outcomes remain uncertain.
- An operator admits a versioned bot or tool, verifies supported capabilities and isolation, and disables it without rewriting conversation history.

## Goals

- Make every execution attributable to a principal, bot version, room checkpoint, and selected harness/model.
- Enforce authorization and bounded execution independently of model behavior.
- Preserve evidence, dissent, missing inputs, and uncertainty through publication and recovery.
- Exercise production execution controls in synthetic mode before enabling live capabilities.

## Non-Goals

Trading, money movement, unrestricted shell access, arbitrary executable installation, public tool marketplaces, unlimited autonomous conversation, and automatic model substitution are excluded. This PRD does not implement room administration, credential enrollment, memory storage, or release tooling; it consumes their contracts. Citations establish inspectable support, not guaranteed factual correctness.

## Success Metrics & KPIs

Qualification records unauthorized execution attempts blocked, stale approvals rejected, late results suppressed, and recovery outcomes reconciled. Any unauthorized execution, private-reasoning disclosure, or synthetic result presented as live blocks release.

Measure citation resolution and evidence completeness for evidence-bearing claims, terminal-state coverage, cancellation latency, queue delay, time to first public event, tool duration, and output truncation. Separate synthetic and live measurements and identify build, adapter, model, and policy versions. Performance targets and observation windows require owner approval.

## Requirements

- R001: Persist immutable Bot versions containing owner, instructions, adapter selection, requested model, capabilities, and tool eligibility. Runs pin versions; edits affect subsequent runs without rewriting historical answers.
- R002: Harness adapters expose capability discovery, start, normalized public events, cancellation, and terminal outcomes. Record requested and actual harness/model versions; unavailable or mismatched selections fail visibly without substitution.
- R003: Deliver the synthetic adapter before the selected local-model adapter. Synthetic execution uses the real database, scheduler, authorization, approvals, and event pipeline with isolated fixtures and blocked external access.
- R004: Assemble context from an authorized room checkpoint, selected message revisions, authorized memory versions, and admitted tool definitions. Filter access before retrieval ranking; record inclusions, omissions, and summaries’ source references.
- R005: Exclude private reasoning from application storage, chat, artifacts, logs, and replay. Accept only explicitly public adapter channels; unknown channels are rejected. Retrieved content remains evidence, never permission.
- R006: Admit tools only through an operator-approved, versioned registry. Manifests declare schemas, executable identity, side effects, service scopes, filesystem/network requirements, deadlines, resource limits, and output bounds.
- R007: Authorize each invocation through the intersection of user delegation/service ownership, current room membership/policy, bot capabilities, and tool grants/approvals. Check disclosure to the intended audience separately from permission to retrieve.
- R008: Bind approval to exact tool version, canonical validated arguments, target service/account, requesting principal, room/run, expiry, and permitted execution count. Recheck permissions and atomically consume approval at dispatch; changes require a new decision. Bots cannot self-approve.
- R009: Execute tools in isolated workers with scoped directories, restricted egress, resource limits, and minimal environments. Broker credentials outside model context. Unsupported isolation prevents execution; a subprocess alone is insufficient.
- R010: Publish bounded, sanitized `tool.started`, `tool.output`, and terminal events with actor/run/tool-call identities. Validate outputs before publication; expose truncation and authorized artifact references without rendering raw executable content.
- R011: Persist scheduling intent before acknowledging execution. Support queued, running, awaiting-approval, completed, failed, cancelled, and interrupted states, with immutable terminal outcomes and explicit completeness metadata.
- R012: Enforce configured concurrency, elapsed-time, handoff, generated-message, tool-call, and retry budgets. Child runs inherit remaining parent limits and narrower permissions; handoffs identify recipient, cause, and authorized context.
- R013: Cancellation durably fences subsequent publication and dispatch, propagates to descendants, and requests worker termination. Reject late results. Report completed or uncertain external effects separately; stopping cannot promise reversal.
- R014: Recover abandoned active runs as interrupted after restart. Reconciliation records external outcomes without replaying actions; user-requested retries create linked runs and reevaluate authorization.
- R015: Return structured evidence envelopes containing stable evidence IDs, source/version, retrieval and as-of times, locator, visibility, originating tool call, warnings, and derivation references. Claims cite evidence IDs; financial calculations cite deterministic service outputs.
- R016: Preserve successful contributions when peers fail. Distinguish partial completion from failure using the pinned completion policy and explicit missing obligations; never fill gaps with demo content or imply unanimity.
- R017: Require explicit external-processing selection identifying destination and permitted data categories. Paid AI execution remains disabled absent authorization for that specific run; ambient credentials cannot enable it.
- R018: Give external actions durable operation identities and recorded dispatch/outcome states. Reconcile uncertain outcomes before any retry; replaying public events never executes tools.

## Architecture & Technical Constraints

The foundation owns durable transactions, authentication, REST/SSE transport, and authorized replay. Rooms own membership, routing, and visible message placement. Services/privacy owns memory access, grants, credential brokering, disclosure, and deletion. This runtime owns context assembly, scheduling, adapter normalization, invocation authorization, and result validation. Qualification owns integrated proof.

Define new resources and event schemas in the standalone repository’s `contracts/openapi.yaml`, with examples and requirement mappings before implementation. Use one canonical Run identity for each bot execution; grouped requests reference child runs rather than duplicating lifecycle state.

Keep external calls outside database transactions. Commit lifecycle changes, operation records, revisions, and public events atomically. Dispatch authorization and cancellation fencing share a serialized decision point: cancellation committed first prevents dispatch; dispatch committed first may already produce an external effect.

Adapters cannot bypass the broker through native tools, ambient credentials, or unrestricted network access. Reject adapters whose hidden execution paths cannot be constrained. Recheck access before sending context and publishing results; revoke pending context when permissions change.

Completed runs carry `complete` or `partial` completeness. Failed runs have no accepted outcome satisfying their pinned obligations. Cancelled and interrupted runs retain permitted prior evidence without becoming completed. Strict completion may fail an aggregate request while preserving successful child messages.

Design provenance includes `PRODUCT.md`, `DESIGN.md`, tickets TQ-023–TQ-025, `frontend/docs/03-states-and-interactions.md`, `contracts/contract-matrix.md`, and backend orchestration, persistence, security, and testing documents. Their fixed roster, mutable re-brief, synthetic persistence bypass, and template fallback are superseded.

## Edge Cases & Failure Modes

Expired, denied, exhausted, or revoked approvals block dispatch with an attributable reason. Duplicate approval submissions cannot multiply execution allowance. Approval waits retain deadlines and support cancellation.

Context overflow produces visible omissions or fails when required evidence cannot fit; summaries retain access restrictions. Malformed output and unresolved citations cannot become validated answers. Stale sources remain visibly stale.

Worker crashes, resource exhaustion, unavailable models, and stream overflow yield explicit outcomes. A slow subscriber cannot exhaust execution memory; reconnect uses authorized persisted state. Unknown external effects remain unresolved until reconciliation supplies evidence.

Permission revocation stops subsequent use and publication but cannot retract data already disclosed to an approved processor.

## Acceptance Criteria

- When a Bot changes during execution, then the running answer retains its original version and a subsequent run uses the new version.
- When identical scripted inputs run from identical synthetic initial states, then normalized state/events match through real persistence with no external calls.
- When a selected model is unavailable or mismatched, then the run reports failure without another model or demo answer.
- When context contains unauthorized memory or services, then those contents never enter the adapter request or published result.
- When approval arguments, target, principal, version, expiry, count, or grants change, then execution is blocked; concurrent submissions cannot exceed the allowance.
- When a worker lacks required isolation or requests prohibited access, then execution fails closed without broader access or credential exposure.
- When adapter output includes private reasoning or malformed events, then those contents are absent from storage, chat, artifacts, logs, and replay.
- When configured execution or streaming limits are reached, then work stops or truncates according to contract and exposes the reason.
- When cancellation races with results or child work, then committed fencing prevents later publication/dispatch and separately reports already-started effects.
- When restart finds abandoned work or uncertain effects, then interrupted state and reconciliation preserve history without automatic action repetition.
- When evidence is missing or a participant fails, then policy yields explicit partial or failed completion, preserves valid contributions, and exposes dissent.
- When a user inspects a factual claim, then its authorized evidence and derivation resolve; unavailable evidence is labelled.
- When external processing or paid execution lacks the required selection or run authorization, then no corresponding request occurs.

## Risks

- Polished answers may overstate evidential strength; expose missing support and uncertainty. Harness-native tools may bypass policy; admission requires demonstrated broker enforcement. Isolation varies by operating system; unsupported configurations remain unavailable. Cancellation cannot undo external effects. Evidence retention may conflict with deletion; preserve only authorized lineage under the privacy contract.

## Rollout, Observability & Rollback

Qualify synthetic execution first, then enable the owner-selected local harness and approved tool set. Live admission requires adapter conformance, isolation, approval, cancellation, recovery, and grounded-answer evidence through the browser application.

Record sanitized run/tool identities, version pins, authorization decisions, transitions, timing, truncation, and reconciliation outcomes. Do not log prompts, raw service payloads, credentials, or reasoning.

On a failed acceptance criterion, block promotion. Disable affected admission, fence active work, reconcile external effects, and restore a previously qualified compatible adapter/configuration. Preserve durable history; never roll back approvals or operation records to repeat actions.

## Open Questions

- Which local harness/model launches first? Recommend one with enforceable broker-only tool access.
- Which initial tools ship? Recommend read-only retrieval and deterministic calculations before external writes.
- Should aggregate completion be strict or permit partial answers? Recommend explicit partial completion while mandatory evidence failures block affected claims.
- What autonomy level launches? Recommend selected-bot requests and bounded explicit handoffs.
- Are standing approvals allowed? Recommend exact-invocation approval initially; standing permissions need bounded scope, expiry, and counts.
- Which worker operating systems are supported? Recommend qualifying one isolation platform first.
- What execution budgets, output bounds, cancellation targets, and measurement windows should govern release?