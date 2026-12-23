# Project: TerminalQ Standalone — Rooms & Multi-Bot Conversation

## Summary

Make rooms the durable home for conversations between people and identifiable bots. Users control membership, context access, response routing, and when work stops. Messages remain attributable; syntheses, evidence, and mandates remain inspectable across follow-ups. It depends on `terminalq-01-foundation` and coordinates execution with `terminalq-03-runtime`, privacy with `terminalq-04-memory-services`, and verification with `terminalq-05-qualification`.

This is a fresh implementation in the standalone repository. Night Wire’s mockup, contracts, and backend documents supply design provenance, not implementation or compatibility obligations.

## Problem Statement & Why Now

Night Wire describes a specialist desk answering one question through a fixed roster. Its global session, mandate, and agent status cannot represent independent rooms, different human permissions, or continuing conversations.

The standalone rebuild needs these boundaries before runtime, memory, and service integrations harden around the old model. Without them, mentions can be mistaken for privacy controls, joining bots can receive unintended history, and revised conclusions can erase their original context.

## Target Users & Journeys

- A room owner creates a persistent research room, selects bots and their context access, asks a specialist, requests a broader response, and returns later to inspect findings.
- An invited collaborator reviews participants and history visibility before joining, follows a reply thread, and maintains an independent reading position.
- A user opens a temporary room for bounded exploration, sees its expiry, stops ongoing work, and explicitly chooses whether to preserve it.
- A returning reader opens a synthesis, follows dissent and evidence links, changes the mandate, and requests a rebrief without losing the earlier answer.

## Goals

- Make participation, audience, context, and response routing understandable before submission.
- Support purposeful parallel replies and bot handoffs without uncontrolled chatter.
- Preserve conversation continuity, evidence lineage, and individual reading state.
- Recover from disconnections without lost messages, duplicate work, or unauthorized replay.
- Carry Night Wire’s visual identity into an accessible conversation interface.

## Non-Goals

Public room discovery, federation, private messages within shared rooms, unlimited autonomous discussion, arbitrary workflow canvases, trading, desktop packaging, and legacy plugin compatibility are excluded.

This PRD specifies room-facing execution and privacy behavior. Adapter implementation, tool authorization, memory storage, and service credentials belong to the companion PRDs. Search and pinning are owner decisions, not assumed launch requirements.

## Success Metrics & KPIs

Measure message acknowledgement latency, time to first substantive reply, reconnect convergence time, routing corrections, stopped runs, autonomy-limit terminations, and completed return-to-room journeys. Report partial outcomes separately from successful completion.

Qualification must demonstrate correct attribution, independent read state, duplicate-safe submission, and enforced visibility throughout the acceptance scenarios. Unauthorized disclosure, rewritten historical artifacts, and publication after cancellation invalidate acceptance.

Latency targets, evaluation windows, and usability thresholds require owner approval. Existing mockup performance figures are not inherited commitments.

## Requirements

- R001: Users can create, name, reopen, and list private persistent or temporary rooms, including rooms without bots.
- R002: Human owners manage membership and policy; members post and request permitted work; viewers read only. Bots have explicit member or viewer permissions and cannot own rooms, invite participants, or approve actions.
- R003: Owners can issue expiring, revocable invitations bound to a role and history grant. Acceptance rechecks validity and cannot create duplicate membership.
- R004: Before joining, humans see participants, processing bots, retention, and granted history. Before adding a bot, owners explicitly select its authorized context; missing choices never imply full-history access.
- R005: History grants govern messages, threads, artifacts, summaries, context assembly, and replay. Joining never grants another user’s private memory or service access.
- R006: Removal or departure blocks subsequent access and affected queued work. Owners can archive rooms, stopping active work and preventing new messages while preserving authorized historical reads.
- R007: Temporary rooms display expiry and deletion scope, disable durable memory capture by default, and require explicit promotion before persistence. Expiry stops work and invokes the retention policy.
- R008: The composer distinguishes room audience from selected bot recipients. Mentions resolve to stable identities, request responses without creating privacy, and never automatically filter the conversation.
- R009: Explicit broadcast previews eligible bot recipients. Room policy selects mention-only or coordinator-led routing; ordinary bot messages never implicitly trigger every participant.
- R010: Each accepted message has stable identity, author, room, timestamp, and revision. Message acceptance is distinct from scheduling or completing bot work.
- R011: A run groups bounded work from a request; each turn identifies its bot, trigger, parent, input checkpoint, and policy version. Outcomes remain inspectable independently of messages.
- R012: At most one turn occupies a bot’s execution slot per room, including awaiting approval. Additional work queues visibly; bounded fan-out permits different bots to run concurrently.
- R013: Bot handoffs identify recipient, requested outcome, allowed context, and causal parent. Limits cover participants, handoffs, generated messages, tool calls, and elapsed time; exhaustion ends autonomous continuation visibly.
- R014: Owners can stop room work; initiators can cancel their runs. Cancellation propagates to descendants, rejects late publication, and distinguishes completed external effects from stopped work.
- R015: Successful participant replies survive other participants’ failures. Runs distinguish completed, partial, failed, cancelled, and interrupted outcomes; optional synthesis names missing contributions.
- R016: Replies support one thread level under a root message, inherit room permissions, and retain direct parent references. Replies to replies stay in that root thread.
- R017: Read cursors are per human and room, advance only through explicit reading or mark-read actions, and survive reopening. Background delivery does not mark messages read.
- R018: Human presence, bot availability, and turn activity appear separately with text labels. Availability does not imply continuous reading; dissent belongs to an artifact.
- R019: Dispatches become substantive bot messages; ledes become versioned syntheses linked to contributing messages. Verdicts remain recommendations unless a human explicitly records approval.
- R020: Dissent links to its originating objection and evidence; ledgers expose evidence references; book snapshots identify source, access scope, and as-of time. Scenario starters preview editable text, recipients, and context before sending.
- R021: Mandate changes create versions used by future runs. Rebrief creates a new linked run and artifact version; historical messages and mandate associations remain intact.
- R022: Room-scoped SSE provides ordered event identities, resource revisions, causal references, authorized replay, and snapshot watermarks. Clients deduplicate delivery and recover expired cursors through reset and refetch.
- R023: Polling can reconstruct all durable room state when SSE fails. Reconnection, repeated submissions, and ambiguous acknowledgements cannot silently create duplicate messages or runs.
- R024: Desktop navigation follows rooms → conversation → inspector. Narrow layouts preserve drafts, reading position, composer access, and inspector navigation without forcing desktop columns.
- R025: Every interaction supports keyboard use, visible focus, accessible labels, reduced motion, and meaningful reading order. New messages neither steal focus nor force scrolling; users can jump to latest.
- R026: The inspector exposes members, context grants, mandate versions, artifacts, evidence, and authorized service/activity summaries. It never exposes credentials or private model reasoning.

## Architecture & Technical Constraints

Use the foundation’s authenticated REST service, durable store, and transactional event publication. Define room contracts and synthetic examples before implementation. State changes, scheduling intent, and corresponding events commit together; model calls occur outside transactions.

Keep `Room`, `Membership`, `Invitation`, `Message`, `Run`, `Turn`, `ArtifactVersion`, `MandateVersion`, and `ReadCursor` distinct. Snapshot context and policy at scheduling, then recheck permissions before execution and publication. Revision preconditions protect concurrent policy edits. Scope idempotency to principal, room, operation, and request content.

Room sequences define publication order; causal links explain dependencies without reshuffling completed messages. SSE is at-least-once transport over durable state, with an authorization-aware snapshot-to-live transition. Revocation terminates delivery and clears affected client caches.

The runtime PRD owns scheduling and cancellation enforcement. The privacy PRD owns grants, retention, deletion, and audience-safe derivation. Restricted source material cannot enter a broader-audience synthesis merely because its author can read it.

Design provenance includes `PRODUCT.md`, `DESIGN.md`, `frontend/docs/01-ui-spec.md`, `frontend/docs/03-states-and-interactions.md`, `frontend/docs/05-accessibility.md`, `contracts/contract-matrix.md`, and `backend/docs/02-domain-model.md`. Replace their singleton and mutable-rebrief assumptions. Components render server-owned domain facts; hooks own transport.

## Edge Cases & Failure Modes

Unknown or removed mention targets require correction without losing the draft. Unavailable bots remain visible as unavailable rather than disappearing from expected results.

An invitation revoked during acceptance grants no access. Removed members cannot recover content through cached replay. Already disclosed information cannot be recalled from recipients.

Archive, expiry, cancellation, and late output races use persisted state to reject publication. Partial output remains labelled incomplete. Stale mandate edits return a conflict without overwriting either author’s intent.

Disconnected clients retain unsent drafts with an explicit status. They reconcile uncertain submissions before retrying. Expired replay and process restarts recover canonical messages without executing prior actions again.

## Acceptance Criteria

- When a user creates either room type and reopens it, then membership, policy, retained messages, and expiry information remain consistent.
- When an invite expires or is revoked, then acceptance fails; when joining succeeds, then only the disclosed history grant is available.
- When a viewer attempts to post or a bot attempts membership administration, then the operation is denied without mutation.
- When a member is removed, then reads, context retrieval, replay, and live delivery cease under that membership.
- When a user mentions a bot or broadcasts, then the previewed recipients and room policy determine attributable turns without changing audience visibility.
- When concurrent requests target the same bot, then only one occupies its room execution slot and queued requests remain visible.
- When bots hand off work, encounter failure, or exhaust a bound, then causal links and individual outcomes remain visible and no unbounded continuation occurs.
- When a run is stopped, a room archived, or temporary retention expires, then affected work stops and late results cannot publish.
- When users reply, switch rooms, and return, then thread depth, independent read cursors, drafts, and navigation remain correct.
- When a mandate changes and a rebrief completes, then both artifact versions retain their inputs, verdict, dissent, evidence, and mandate associations.
- When transport disconnects, duplicates events, or loses replay history, then replay or polling restores canonical state without duplicate work.
- When users complete these journeys with keyboard, screen reader, reduced motion, or narrow-screen layouts, then controls remain operable and incoming content preserves focus and reading position.

## Risks

- Coordinator-led routing may create unwanted chatter; mention-only routing may hide useful collaboration. History restrictions can become misleading if summaries leak excluded sources. Editorial styling can overstate bot certainty. Temporary-room language can imply deletion guarantees that external services cannot provide.
- Explicit audience previews, provenance, bounded execution, and tested retention disclosures address these risks without promising unsupported guarantees.

## Rollout, Observability & Rollback

Qualify complete journeys using synthetic bots through the real persistence, authorization, scheduler, and transport paths. The qualification PRD gates invitation, cancellation, retention, accessibility, and restart behavior before release.

Record identifiers, outcome transitions, queue contention, replay resets, and cancellation acknowledgement without logging conversation content. Separate synthetic evidence from live integration results.

If disclosure, duplicate execution, or historical corruption occurs, disable affected mutations and bot admission while retaining authorized read access. Restore only through verified migrations and backups; never replay external actions during recovery. Failed acceptance criteria block release.

## Open Questions

- Launch with one human owner or invitation-only shared human rooms? Recommend shared-room qualification even if initial deployment has one owner.
- Which join-history choices ship? Recommend explicit full retained history for humans and selected-message context for bots; restricted joins require equivalent artifact filtering.
- What temporary-room lifetime, deletion deadline, replay retention, and backup expiry apply?
- Is mention-only or coordinator-led routing the default? Recommend mention-only initially, with coordinator routing explicitly selected.
- What autonomy limits and queue policies should rooms expose?
- Is one-level threading sufficient for launch? Recommend retaining this scope unless demonstrated journeys require deeper nesting.
- Must launch include room search? Recommend room-local search only if selected, with identical history authorization.
- Must launch include pinning, and who may pin? Recommend owner-managed pins referencing immutable artifact versions.
- Which latency, recovery, and usability targets, workloads, and evaluation windows should become release gates?