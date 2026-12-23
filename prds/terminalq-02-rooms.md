# Project: TerminalQ Standalone — Rooms & Multi-Bot Conversation

**Depends on PRDs:** terminalq-01-foundation

## Summary

A room keeps a question, the specialists who answered it and the evidence behind their disagreements together. Members can ask one bot, convene a panel, stop work and return later to challenge a conclusion. Night Wire is the first room preset, not a required roster or workflow.

## Problem Statement & Why Now

The desk design treats each question as a fresh thread. A follow-up loses its parent, filtering can be mistaken for addressing, and a new mandate can replace the answer a user meant to compare. As bots gain access to personal services, ambiguity about who hears a question or may act on it risks disclosing private data. Room boundaries must precede those integrations.

## Target Users & Journeys

- An investor asks QUILL about earnings. QUILL asks VIGIL to check exposure. The investor opens VIGIL’s dissent, follows its citation and asks what would change the conclusion.
- An owner invites a reviewer to observe future discussion without sharing earlier research. The reviewer returns at the first unread reply and inspects permitted evidence.
- A researcher compares independent answers in a temporary room and decides whether to keep the conversation before expiry.

## Goals

- Make the audience, expected speakers and limits on their work clear before sending.
- Preserve attribution, disagreement and policy history across follow-ups, room switches and reconnects.
- Support useful conversations without requiring a coordinator, financial data or a fixed roster.

## Non-Goals

- Public discovery, federation, unsolicited background conversations or bot self-invitation.
- Implementing personal grants, memory storage, model adapters, live data or financial calculations. Rooms consume their contracts.
- Plugin compatibility, legacy data migration or reuse of the old implementation.

## Success Metrics & KPIs

Per pilot cohort, measure the share of addressed turns receiving a substantive reply, the share of multi-bot turns followed by a linked human reply, time from send to first dispatch, and the proportion of reconnects converging without duplicates. Count each turn or reconnect once. Unauthorized delivery, duplicate execution and publication after cancellation block release.

## Requirements

- R001: Owners can create private rooms with a name, purpose, preset or empty roster, reply policy and lifetime. Persistent rooms reopen after restart with membership, history and artifacts intact.
- R002: Temporary rooms show expiry and retention exceptions before creation, disable durable memory by default and require owner confirmation to become persistent. Expiry ends access and work and triggers policy-based deletion.
- R003: Human owners manage membership, policy and retention. Owners and members can post; only humans in those roles can initiate turns. Viewers only read permitted content. Registered bots may be members or viewers, never owners.
- R004: Owners issue identity-bound, expiring, revocable invitations. Before joining, confirm role, history boundary and included context. For bots, show operator, processing destination, requested capabilities and effective permissions before owner confirmation.
- R005: Enforce history boundaries on messages, previews, artifacts, unread counts, replay and bot inputs. Joining grants neither personal resource access nor permission to publish private results.
- R006: Removal closes streams, blocks subsequent reads and cancels work by or for the removed participant. Archiving cancels work and invitations while preserving authorized read-only history. Retain authorship after departure.
- R007: Messages record stable ID, room, author, filing time, audience and reply links. A reply to a reply stays under the original root and links to its immediate parent. Follow-ups use permitted context without replacing prior messages.
- R008: Preview audience separately from responders. Unaddressed posts trigger silence or the configured coordinator per room policy. Explicit selections and resolved @mentions override defaults; only explicit Broadcast requests all eligible bots. Filtering never changes execution or audience. Default room policy addresses selected recipients and resolved @mentions only; coordinator-led replies are opt-in.
- R009: Each human request for work creates a turn recording trigger, input cutoff, policy versions and participant plan. Each bot execution is a run linked to that turn. Parallel runs share the cutoff, not private context.
- R010: Allow one active turn per bot per room, including approval waits. Queue later requests visibly in filing order. Other bots and rooms progress independently.
- R011: Only an explicit, policy-permitted handoff can add a bot to a running plan. Show requester, target, task, parent run, originating message and linked result. Bot prose and mentions never trigger work.
- R012: Reject cycles and enforce shared limits on fan-out, depth, runs, calls, tokens and elapsed time across branches. Handoffs cannot expand authority or reset limits. Further work requires a new human request.
- R013: Show queued, running, awaiting approval and terminal run outcomes. Initiators and owners can stop a branch and its descendants or cancel the turn, including pending calls and approvals. Retain committed replies; reject late results.
- R014: Group replies under their trigger in filing order. Report complete, partial, failed or cancelled against the recorded plan, naming missing contributions and reasons. A coordinator synthesizes only after planned contributors settle.
- R015: Render substantive bot messages as attributed dispatches. A lede is a versioned synthesis linked to its question, contributors, missing voices and applicable mandate. Show optional server-authored verdict fields and label each linked DISSENT beside the conclusion.
- R016: The inspector links analytical claims to timestamped evidence, highlights ledger conflicts and exposes authorized book snapshots and sanitized activity receipts. Scenario starters populate an editable draft without sending.
- R017: Effective mandate edits create versions. Re-briefing a selected synthesis starts a linked turn under the new version. Show changed inputs and conclusions alongside the original without rewriting its mandate, evidence or verdict.
- R018: Preserve drafts and reading position per user and room when switching. Advance read state only through viewed messages or explicit marking. Separate unread replies, mentions and approvals. Incoming activity never switches rooms, steals focus or forces scrolling.
- R019: Distinguish transient human presence from bot availability, work, approval waits and pauses. Show status in words. Dissent belongs to a contribution, not the bot’s availability.
- R020: Provide a keyboard-operable rooms and roster rail, conversation with sticky composer, and contextual inspector. Collapse the inspector at intermediate widths; use conversation-first mobile drawers with focus return. Meet WCAG 2.2 AA with visible focus, reduced motion and batched announcements.
- R021: Deliver authorized room changes in commit order over room-scoped, replayable server-sent events (SSE). Poll equivalent snapshots during outages and reconcile before resuming streaming without duplicating messages, actions or unread counts.

## Architecture & Technical Constraints

Define fresh OpenAPI and event contracts in the standalone repository. The old mock, contract and backend notes are design references only. Retain the shared amber-on-carbon editorial shell — amber masthead, environment badge and dispatch rail — for coordinated work across all rooms; finance panels remain profile-specific. Keep transport outside rendering and derived facts on the server.

Commit message, scheduling intent, idempotency record and events atomically before asynchronous execution. Recheck membership and disclosure rights at execution and publication. Durable events carry room ID and sequence, event ID, entity version, type, UTC time and cause. Deduplicate at-least-once delivery by ID. Resume with `Last-Event-ID`; on `stream.reset` fetch an authorized snapshot and resume above its watermark. Presence and typing are ephemeral.

## Edge Cases & Failure Modes

- A changed roster or ambiguous mention invalidates the preview. Keep the draft and request confirmation; never broaden recipients silently.
- If an invite expires during acceptance, deny entry. If a parent is restricted, omit its text and citations from previews and generated context.
- If a bot times out, preserve successful replies. If no usable contribution remains, show failure rather than a verdict.
- Reject stale policy writes and offer reload. A mandate change during execution cannot silently alter the running turn’s recorded inputs.

## Acceptance Criteria

- When a viewer joins with future-only visibility, then earlier content is absent from history, previews and replay, and posting is denied.
- When an invitation expires or is revoked before acceptance, then no membership or context access is granted.
- When a bot is removed during execution, then its pending work stops and no late reply appears. Archiving prevents further sends; temporary expiry also prevents reads.
- When a member filters the wire and mentions a different bot, then only the addressed bot starts. An explicit broadcast shows its bounded recipient list before submission.
- When QUILL hands off to VIGIL and VIGIL attempts a reciprocal handoff, then the cycle stops visibly and the investor can reply to VIGIL under the original question.
- When overlapping requests address the same bot, then runs serialize within that room while another room progresses. Stopping one branch leaves independent replies intact; cancelling the turn blocks all remaining output.
- When a specialist fails during a panel, then the partial result identifies the gap and links surviving dissent and evidence.
- When an owner changes the mandate and requests a re-brief, then both versions remain inspectable. Saving an unchanged mandate creates neither a version nor work.
- When a send is retried after restart and replay has expired, then polling and resumed SSE converge on the same ordered transcript and read state without another execution.
- When keyboard and screen-reader users switch rooms, inspect sources and return during incoming replies, then drafts, focus and reading position survive. At 320 CSS pixels the conversation reflows without horizontal page scrolling.

## Risks

- A targeted question can look private. Keep room visibility beside the send action.
- A polished synthesis can hide gaps. Keep conflicts and missing voices visible even with the inspector closed.
- Delegation can multiply cost and delay. Display remaining limits and explain rejected handoffs.

## Rollout, Observability & Rollback

Exercise synthetic identities in independent browser sessions against the real scheduler and store with external networking blocked. Gate the pilot on contract, replay, accessibility and responsive browser tests. Enable sharing and handoffs independently. Monitor queue delays, limit stops, cancellation races and replay resets without logging content.

On isolation failure, suspend affected access; on runaway work, disable routing and cancel outstanding runs. Preserve authorized history and verify recovery before re-enabling.

## Decisions

- D001: Launch with a single local owner and bots; shared human rooms are not enabled at launch, while multi-principal isolation and shared membership are modeled and tested from inception.
- D002: Default room reply policy is explicit selected recipients and resolved @mentions only; coordinator-led replies are available only when the owner opts in.
- D003: Bot contributions render as attributed dispatch cards; human messages render as compact rows.
- D004: One shared amber-on-carbon editorial shell applies to all rooms; Night Wire-specific panels remain profile-specific.
- D005: Joining a room defaults to future messages only; earlier history is granted by explicit range.
- D006: Temporary rooms last 24h (renewable), purge ≤1h after expiry, are excluded from backups, and keep only a minimal non-content tombstone; exceptions are shown before creation.
- D007: Default execution limits: one active turn per bot, ≤3 bot replies per human message, ≤2 handoff hops, 60s run timeout; the owner may lower limits per room.
- D008: One visible reply level in v1; deeper nesting is deferred.
- D009: Launch includes room search over message text, artifact titles/body, bot names and date range.
- D010: Pins are personal per user; the owner may also curate shared room pins.
- D011: Expansion gate: 2-week pilot with ≥80% of requested bot turns completing, 0 unauthorized disclosures, ≥90% clean cancel/replay, and p95 message acknowledgement ≤500ms.
