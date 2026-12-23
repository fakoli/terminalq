## Product Thesis

**A private room where people work with identifiable bots, inspect their evidence, and control what they can access and do.** Conversation provides continuity; sourced artifacts make the work useful beyond chat.

The standalone application should carry forward Night Wire’s configured specialists, visible disagreement, and provenance. Implement it afresh in the new repository; treat existing documents as design references, not reusable implementation.

The conceptual hierarchy becomes **room → conversations → work runs → messages and artifacts**. A room persists across questions; a run is a bounded piece of bot work. This replaces the existing one-question thread and process-wide active desk.

*Basis: `PRODUCT.md`, “Product Principles”; `backend/docs/02-domain-model.md`, §§1, 8; `backend/docs/03-rest-api-design.md`, §§5, 7.*

## Room Model & Journeys

**Room types**

- **Persistent, private by default:** named purpose, membership, conversation history, pinned artifacts, room mandate, and explicitly attached services. Archiving stops new activity while preserving permitted history.
- **Temporary:** the same interaction model with a visible expiry and no durable memory writes by default. Explain retention separately for transcripts, operational records, and external service effects. “Temporary” must not imply nothing was stored anywhere.
- No public discovery at launch. Private personal rooms and invitation-only shared rooms cover the initial need.

**Creation:** choose a name and purpose, persistent or temporary, then an optional bot preset. Show membership, retention, and service access before opening. An empty room remains usable for human conversation; adding bots is optional.

**Membership:** humans have owner, member, or viewer roles. Owners manage membership and room policy; members converse and start permitted runs; viewers read. Bots are visibly marked as bots and show their operator, purpose, capabilities, and granted access. Bots cannot approve their own actions or invite other members.

**Invites:** owners issue expiring, revocable invitations. Acceptance shows who is present, which bots process room content, and what history becomes accessible. Default shared-room membership includes retained room history; warn the owner before inviting. If history must remain restricted, create a separate room.

Adding a bot similarly requires an explicit context choice: selected messages or retained room history. Membership never silently grants private service access.

**Presence:** separate human online/away status, bot availability, and run activity. “Available” does not mean “reading every message.” Dissent belongs to an answer, not permanent bot presence.

**Multiple rooms:** a room list shows unread messages, mentions, running work, and pending approvals. Drafts, scroll position, and selected room are personal. Another person starting work never switches your view.

**Return journey:** open the room at the last read position, inspect “Since your last visit,” resume a conversation, or open a pinned synthesis. Leaving revokes future room access; it cannot retract previously read content.

*Evolution of `frontend/docs/01-ui-spec.md`, §§2–4; `backend/docs/02-domain-model.md`, §1.*

## Conversation & Orchestration UX

**Addressing is explicit.** The composer shows “To: Room” or selected bot recipients. A room message is visible to members; response routing is separate from visibility. `@Vigil` requests Vigil’s response but is not a private message. Use a private room for confidential work.

Default room behavior uses a designated coordinator to acknowledge requests and choose relevant specialists. Show the selected participants before substantive tool work begins. Offer **Ask all bots** explicitly; do not make every casual message trigger every bot. Rooms may instead use “respond only when mentioned.”

**Bot interaction:** show purposeful exchanges as attributed messages linked to the originating request: “Vigil asked Quill to verify the filing date.” Each handoff identifies the receiving bot, requested outcome, and allowed context. Permission changes pause for approval; bots cannot expand their own access.

**Parallel work:** group replies under their initiating message, with a compact progress row showing each participant. Arrival order remains stable; parent links explain dependencies. A synthesis states who contributed, who failed, and what remains unresolved.

**Bounded autonomy:** each run has a visible participant list, deadline, and handoff limit. Pause, stop, and retry are available. Reaching a limit yields a partial result and a continuation choice, rather than another autonomous round.

**Side threads:** one reply-thread level keeps follow-ups readable. These inherit room visibility and permissions. Background watchers post to an opt-in Activity thread; only configured alerts interrupt the main conversation. Silence and notification settings are per user.

**Artifacts**

| Night Wire element | Room interpretation |
|---|---|
| Dispatch | Substantive bot message with findings and sources |
| Lede | Versioned synthesis linked to contributing messages; optionally pinned |
| Verdict strip | Decision artifact: stance, proposed action, time window |
| Dissent | Explicit objection linked from the synthesis to its evidence |
| Ledger | Inspectable evidence register for a run or artifact |
| Mandate | Versioned room brief, with optional run-specific override |
| Book | Permissioned service view or dated snapshot |
| Scenario chip | Editable starter that previews recipients and context |

A mandate change affects future runs. Existing artifacts retain their original mandate version and offer **Re-brief**; re-briefing produces a linked revision instead of rewriting history.

Citations attach to individual claims where possible. Expansion shows source, as-of time, retrieval time, relevant excerpt, and sanitized query. Distinguish external evidence, computed results, recalled memory, and bot interpretation. Another bot’s agreement is not independent evidence.

*Basis: `frontend/docs/01-ui-spec.md`, §§5–6; `backend/docs/04-agent-orchestration.md`, §§3–6; `contracts/contract-matrix.md`, rows 4–7, 10.*

## Carrying Forward Night Wire

Keep amber-on-carbon, the amber masthead, square marks, hairline divisions, and the wire’s vertical rail. Preserve Spectral for synthesis, Archivo for conversation, and monospaced timestamps and data. Reserve editorial emphasis for meaningful artifacts; ordinary messages need less ceremony.

On desktop, use **rooms/navigation → conversation → contextual inspector**. The inspector switches among members, artifacts, mandate, evidence, and services. The roster becomes a compact room header with an expandable member list.

Keep verdicts and unresolved dissent visible on pinned syntheses. Never imply that a bot recommendation is a human-approved decision.

Drop the compulsory five-agent roster, compulsory Chief response, one-question screen, and automatic filtering after mentions. Defer public bot marketplaces, arbitrary workflow canvases, nested threads, and desktop packaging.

On narrow screens, show conversation first; room navigation and inspector become accessible drawers or full-screen views. Keep composer and approval actions reachable above the software keyboard. Preserve drafts and reading position when moving between views.

*Basis: `DESIGN.md`, “Typography,” “Layout,” “Do’s and Don’ts”; `frontend/docs/02-components.md`, §§6–7; `frontend/docs/06-web-ui-plan.md`, §§1, 10.*

## Tools, Memory & Services in the UI

**Tools:** beneath the requesting message, show a compact activity card: bot, service owner, operation, status, and result. Expand to inspect sanitized inputs and output. Show operational progress and concise explanations, not private model reasoning.

Read-only access may use an existing scoped grant. Writes, outbound messages, and new data disclosures require approval unless the user explicitly established a bounded standing permission. Approval identifies the exact action, destination, data, and consequence. Changed parameters invalidate approval. Rejection leaves the conversation usable.

Stop controls distinguish “work stopped” from “external action already completed.”

**Memory:** distinguish conversation history from saved memory. A recall chip identifies the saved fact, source, date, and scope. Provide **Use for this run**, **Remember**, **Correct**, and **Forget**.

Default new memories to room scope. Personal memory remains private unless the owner explicitly shares selected facts. Cross-room recall requires permission; generated summaries inherit their sources’ access restrictions.

“Forget” offers separate deletion of saved memory and transcript content. Confirm completed, pending, or unsupported deletion separately; do not promise removal from external systems or other people’s copies. Temporary-room promotion to persistent storage requires an explicit choice.

**Services:** a Services panel lists book, market data, watchlists, and notification connections with owner, permitted bots, allowed operations, freshness, and connection health. Attach a named resource, not an entire account. Private results must remain in a private room unless their owner authorizes sharing.

Credentials are configured outside chat. Show connection identity and reconnect/revoke controls, never secret values. Revocation blocks subsequent use and identifies affected work.

Room ownership does not confer authority over another member’s services. Notification destinations require their owner’s consent. Provider content cannot grant permissions. Model/provider identity is visible; substitutions require consent. Paid API execution remains disabled unless explicitly authorized for that run.

*Basis: `frontend/docs/04-data-requirements.md`, §§2–5; `contracts/contract-matrix.md`, backend obligations 2, 9; `backend/docs/04-agent-orchestration.md`, §§3, 10.*

## Risks & Open Questions

- **Initial audience:** finance-first rooms or a general bot workspace? Recommend finance as the first complete experience, with room concepts independent of finance.
- **Human collaboration:** recommend invitation-only sharing in the first room release. Deferring its UI must not defer authorization boundaries in the model.
- **Chatter versus usefulness:** validate coordinator-led replies against mention-only rooms. Measure unnecessary bot responses and interruptions.
- **Trust through presentation:** polished verdicts can overstate certainty. Label missing evidence, stale sources, and incomplete participation; preserve dissent.
- **Retention:** owner must choose temporary-room expiry, deletion guarantees, and treatment of audit records before that mode ships.
- **Partial results:** recommend explicit partial completion. Existing strict orchestration and degradation guidance differ; resolve this in the new contract.
- **Scope:** keep trading and money movement excluded initially. Adding them requires a separate product decision.

*Sources: `PRODUCT.md`, “Capabilities and Constraints”; `backend/docs/04-agent-orchestration.md`, §§5, 9; `contracts/contract-matrix.md`, backend SHOULD obligations.*

## Acceptance Themes

Author Anvil State PRDs around independently demonstrable journeys:

1. **Room continuity:** create, invite, join, revoke, archive, and resume; two users maintain independent navigation and drafts.
2. **Understandable orchestration:** broadcast, mention, parallel replies, handoff, partial failure, cancellation, and bounded continuation remain attributable.
3. **Evidence integrity:** every synthesis links its inputs, mandate version, citations, and dissent; derived financial truth stays server-owned.
4. **Consent and isolation:** private memory and services remain private; revoked access blocks future operations; approvals bind to exact actions.
5. **Resilient states:** cover empty rooms, no bots, unavailable bots, expired invites, disconnected services, pending approvals, failed sends, and reconnecting streams. Preserve drafts; show connection status; never replay actions accidentally.
6. **Accessible conversation:** keyboard-complete flows, visible focus, text status labels, reduced motion, correct reading order, and restrained live announcements. New messages never steal focus or scroll position; provide “Jump to latest.”
7. **Testable standalone delivery:** fresh contracts and synthetic fixtures cover room/user/run identities, stable message IDs, revisions, replay, and permission changes. Keep components fixture-driven and I/O separate. Test real synthetic end-to-end flows, transport recovery, 1440/960/390 layouts, 320px reflow, browser zoom, and manual screen-reader use.

*Basis: `contracts/README.md`, “Event stream”; `frontend/docs/03-states-and-interactions.md`, §§1–4; `frontend/docs/05-accessibility.md`, §§2–7; `frontend/docs/06-web-ui-plan.md`, §§4–7.*