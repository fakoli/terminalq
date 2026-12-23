# Project: TerminalQ Standalone — User-Scoped Memory, Services & Privacy

## Summary

TerminalQ users connect personal services and give bots useful memory without surrendering control over ownership, audience, retention, or external processing. This PRD defines authenticated principals, scoped service access, inspectable memory, and deletion that survives restart and restore. It defines authorization boundaries for Foundation, Rooms, and Bot Runtime, with release evidence owned by Qualification.

The application is built afresh in a new repository. `PRODUCT.md`, `DESIGN.md`, the Night Wire contracts, and backend designs are provenance only; no plugin implementation is retained.

## Problem Statement & Why Now

The previous design assumes one financial desk and a shared application identity. Multi-bot rooms introduce separate service owners, readers, bot operators, and processing destinations. Permission to read a portfolio does not authorize sharing it with everyone in a room.

Memory compounds this risk: summaries, embeddings, cached context, and replay can preserve information after its source is corrected or removed. Identity, disclosure, and deletion must shape the foundation before real services become available.

## Target Users & Journeys

- A service owner connects an account outside chat, selects named resources and permitted operations, and authorizes particular bots without exposing credentials.
- A room participant sees which bots receive shared information and approves a private service result’s audience before it enters room context.
- A returning user inspects recalled facts, distinguishes inference from confirmation, corrects a stale memory, or forgets it and checks deletion progress.
- An operator backs up or restores local state without resurrecting revoked permissions or forgotten content.

## Goals

- Enforce ownership consistently across every transport and execution path.
- Separate connection permission, processing consent, and publication audience.
- Make memory capture, recall, correction, export, and deletion understandable.
- Preserve privacy guarantees through concurrent work, restart, migration, and restore.

## Non-Goals

Enterprise identity administration, public multi-tenancy, trading, money movement, arbitrary service integrations, and migration of old plugin data are excluded. This PRD does not promise removal from recipients’ copies or external providers beyond verified provider capabilities. Conversation history is not automatically durable memory.

## Success Metrics & KPIs

Release evidence must show no unauthorized disclosures in the defined isolation scenarios, no credential exposure in inspected outputs, and no resurrection in restore scenarios. These are correctness gates, not production incident-rate estimates.

Measure revocation propagation, deletion completion by storage class, restore verification outcomes, and successful service/memory control journeys. Collect metadata only. The owner must approve numerical latency targets, measurement windows, and retention periods before qualification; inherited mockup timings are not commitments.

## Requirements

- R001: Every protected operation resolves an authenticated human principal; bot execution records its bot identity and delegating user. A shared application token cannot stand in for distinguishable owners.
- R002: REST reads/writes, searches, artifacts, exports, tool calls, memory retrieval, SSE replay, and live delivery enforce current object authorization. Unauthorized responses reveal neither protected content nor resource metadata.
- R003: Each ServiceBinding records owner, provider, account identity, granted scopes, expiry, status, and an opaque credential reference. Grants identify permitted resources, bots, rooms, operations, and validity.
- R004: Credentials remain in an OS credential store or protected broker, outside browser bundles, prompts, chat, logs, database content, and general runner environments. The application neither reads a global environment file nor activates providers from ambient API keys.
- R005: Service access and disclosure are separate decisions. Before private information enters shared or external context, its owner authorizes the data categories, named resources, receiving bots, processing destination, and audience. Room ownership cannot override another user’s decision.
- R006: Authorization is rechecked before execution and publication. Revocation or expiry blocks new access, invalidates affected caches and pending context, and prevents late results from publication. Already completed external effects remain visibly distinguished.
- R007: Paid AI execution is disabled by default and requires explicit authorization for the specific run. Provider changes require renewed applicable processing consent; failures cannot silently select another destination.
- R008: Memory supports user, room, and bot scopes. User memory is private; room memory follows approved membership/history policy; bot memory is partitioned by owner and room. Cross-scope use requires an explicit grant.
- R009: Capture requires an explicit save or a visible, owner-controlled capture policy. Each item records subject, scope, owner, author, origin evidence, creation/update timestamps, confidence, confirmation status, retention, version, and supersession references.
- R010: Recall filters authorization before ranking and returns inspectable citations. Runs record the exact memory versions and permission revision used without copying content into operational logs. Summaries inherit source restrictions; inferences never become confirmed facts merely through repetition.
- R011: Users can inspect, correct, export, and forget authorized memory. Correction creates a linked replacement and excludes superseded versions from ordinary recall; historical citations show correction status without silently rewriting past answers.
- R012: Forgetting offers distinct saved-memory and source-history choices. Forgotten items and derivatives become unavailable immediately, with durable cleanup across content, embeddings, summaries, caches, artifacts, and replay payloads. Retained source history is excluded from automatic recapture unless explicitly reauthorized.
- R013: Deletion reports completed, pending, failed, and externally unsupported outcomes by storage class. Non-content deletion markers prevent resurrection through replay, reindexing, retry, or restore. Backup expiry and physical cleanup limits remain visible until satisfied.
- R014: Temporary rooms show expiry and retention consequences and disable durable memory capture by default. Promotion requires an explicit authorized choice of retained content, audience, and capture policy; expiry and promotion resolve atomically.
- R015: The Services panel exposes ownership, named resources, scopes, permitted bots, freshness, connection health, and reconnect/revoke controls. Memory controls expose scope, provenance, confirmation, retention, and Use for this run, Remember, Correct, Export, and Forget actions.
- R016: Controls work by keyboard and assistive technology, preserve focus, and announce outcomes without exposing private content. Denied, disconnected, expired, empty, and partially completed states provide actionable explanations.
- R017: Local persistence uses SQLite WAL, versioned migrations, restricted storage permissions, and supported backup/restore CLI commands. Backups include consistent content/artifact references and exclude credentials; restore verifies integrity and reconciles current deletion and revocation records before serving.
- R018: Default operation binds to loopback, validates Host and Origin, authenticates protected routes, sanitizes rendered content, and redacts sensitive errors and diagnostics. Synthetic qualification exercises the same authorization and persistence paths using isolated data and substitute services without external calls.

## Architecture & Technical Constraints

Foundation owns storage, session infrastructure, migrations, and transport contracts. Rooms supplies membership and history policy. Bot Runtime supplies execution checkpoints and publication gates. This PRD owns their shared authorization, disclosure, and data-lifecycle semantics; Qualification verifies the combined journeys.

Implement authorization in application services, not browser controls. Effective access is the intersection of user delegation, resource ownership, room policy, bot permissions, and service scopes. Bot handoffs carry only authorized context. Provider text and recalled memories are evidence, never permission grants.

Persist policy revisions alongside grants. Execution snapshots record their inputs but do not preserve permission after revocation. Membership changes must revalidate an approved audience before further disclosure; a room grant must not silently authorize future members. Revoke affected streams and clear application-controlled client state on logout or lost access.

Use short transactions for state, revision, and event changes; keep network calls outside them. Durable deletion work resumes after crashes. Cache identities include principal, scope, and policy revision. Derived records retain source lineage so correction and deletion can invalidate them.

Create the new OpenAPI/SSE contracts, examples, and traceability matrix before implementation. Include authentication failures, authorization failures, stale revisions, unavailable brokers, deletion progress, and restore refusal. The old `contracts/openapi.yaml`, `contracts/contract-matrix.md`, and `backend/docs/05-persistence.md` inform conventions, not compatibility obligations.

Maintain current deletion/revocation records outside the snapshot being restored. Restore remains offline until those records reconcile successfully; missing authoritative records block activation. Credential references require separate reconnection. This supersedes the old global-secret-file and fixture-without-database designs.

## Edge Cases & Failure Modes

A locked credential store leaves its binding unavailable, without plaintext fallback. Expired provider authorization prompts reconnection without broadening scopes.

Revocation during retrieval fences the result before model submission or publication. Information already delivered to a model cannot be recalled; the UI identifies that boundary.

Concurrent corrections use revision checks. Mixed-source summaries remain restricted until safely regenerated or removed. Deleting a cited source leaves an authorized “source removed” marker without preserving its excerpt.

Interrupted cleanup remains pending and retries durably. A database or artifact integrity failure prevents restore activation. Temporary-room expiry cancels pending capture; a stale promotion request cannot resurrect expired content.

## Acceptance Criteria

- When different principals request protected resources through REST, artifacts, recall, or SSE, then each receives only currently authorized content and metadata.
- When a bot can read a private portfolio but lacks room disclosure approval, then the data never enters shared context, messages, or artifacts.
- When credentials are connected and exercised, then inspected bundles, prompts, chat, errors, logs, and exports contain no credential values.
- When membership or a service grant is revoked during work, then subsequent access and late publication are blocked and affected cached context is invalidated.
- When a run recalls memory, then its citations identify authorized item versions and distinguish inference from confirmation.
- When a memory is corrected, then future recall uses the replacement and historical citations expose supersession.
- When Forget is requested and the application restarts during cleanup, then protected content remains unavailable, cleanup resumes, and status accurately reports every storage class.
- When an older backup is restored, then current deletion/revocation records prevent resurrection before reads or execution become available.
- When a temporary room expires or is promoted concurrently, then one authorized lifecycle outcome wins without silent durable capture.
- When users operate Services and memory controls by keyboard, then every permitted action and failure state is accessible.
- When synthetic qualification runs, then real authorization, persistence, migration, and restore paths execute without private stores, credentials, external calls, or paid execution.

## Risks

- Derived content can obscure private-source lineage; outputs must inherit restrictions rather than rely on model self-redaction. Shared rooms increase consent complexity, especially when membership changes. External systems may retain submitted data beyond local control. Backups and exports create additional copies, so deletion claims must distinguish managed storage from copies the application cannot control.

## Rollout, Observability & Rollback

Define these boundaries with Foundation before admitting real service data. Qualify synthetic ownership, disclosure, revocation, correction, deletion, and restore journeys first, then enable owner-approved live services.

Record policy revisions, authorization outcomes, affected run identifiers, cleanup state, and restore results without payloads. Any unauthorized disclosure, credential exposure, or resurrection blocks release.

Rollback disables affected service execution and capture while preserving corrective controls. Restore a compatible application/database pair only after applying current deletion and revocation records. Failed acceptance criteria remain release blockers.

## Open Questions

- Launch with one authenticated owner or multiple humans? Recommend single-owner UI initially, while retaining distinguishable principals and multi-user isolation qualification.
- Which initial services and operations are required? Recommend named read-only portfolio, market-data, and watchlist resources; defer outbound notifications and writes.
- Which memory backend ships first? Recommend local SQLite-backed memory; add semantic indexing only when retrieval needs justify it.
- What retention periods apply separately to transcripts, memory, replay, audit metadata, artifacts, backups, and deletion markers?
- What temporary-room expiry and promotion policy should users receive?
- What export format is required? Recommend versioned JSON with an artifact manifest and optional human-readable Markdown, excluding credentials.
- What revocation and deletion completion targets, physical cleanup guarantees, and backup expiry windows must Qualification enforce?
- Should audience grants cover a fixed membership snapshot or allow owner-approved future members? Recommend fixed membership until explicitly renewed.