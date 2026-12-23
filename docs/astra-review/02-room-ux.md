# Product Thesis


TerminalQ should become a private workspace where people assemble teams of specialist bots, work through questions together, and retain an auditable record of how conclusions were reached.

The room replaces the desk as the primary unit of work. The desk survives as a particularly valuable room configuration.

A user should be able to ask a quick question of one specialist, invite another to challenge the answer, or convene the entire room for a structured briefing. These are different levels of collaboration within the same conversation, not separate applications.

Three principles distinguish TerminalQ from ordinary group chat:

- Participants bring capabilities, not just personalities. Each bot has a visible remit, tools, memory permissions and service connections.
- Conversation produces durable, inspectable work. A conclusion can be traced through contributions to evidence.
- Personalization belongs to the user. Joining a room does not surrender control of personal information or connected accounts.

Build a general-purpose room harness with finance as its first complete domain experience. Do not make portfolio terminology a prerequisite for every room.

Reference: PRODUCT.md, Product Purpose, Positioning and Product Principles; frontend/docs/01-ui-spec.md §1.

# Room Model & Journeys


A room is a named conversation with a purpose, membership, configuration, history and retention policy. It is independent of application sessions and individual questions.

Room types

- Persistent: the default. Retains conversations, artifacts, approved room memories and membership across sessions.
- Temporary: for exploratory questions. Shows an explicit expiry time, disables durable memory by default and explains what, if anything, survives expiry. Saving it as persistent requires confirmation.
- Personal: a persistent, owner-only room containing the user's chosen bots. This is the initial experience and the natural successor to Night Wire.

Creation

Choose New room, enter a name and purpose, select a template or start empty, add bots, review requested capabilities, then create. Templates might include Investment Desk, Earnings Research and Open Discussion. The original five-agent desk becomes a preconfigured template, not a system constraint.

Membership

- Owner: manages membership, policies, integrations, retention and ownership transfer.
- Moderator: manages conversation, pins artifacts and stops running bot work.
- Member: contributes, addresses bots and initiates permitted work.
- Observer: reads permitted history without initiating work.
- Bot: a distinct machine identity with a named operator, declared capabilities and room-specific permissions. Never implicitly a moderator.

Invitations specify role, expiry and history visibility. Default to private, invitation-only rooms, with new participants seeing messages from joining onward. Sharing earlier history requires an explicit scope decision. A bot invitation previews what context the bot will receive and where processing occurs.

The room switcher groups pinned, recent and archived rooms, showing unread activity, mentions and pending approvals separately. Switching rooms preserves drafts, reading position and active work. Another member starting a question never changes the user's selected conversation.

Presence distinguishes human availability from bot activity. A bot can be available, working, awaiting approval, paused or unavailable. Dissent belongs to a contribution, not permanently to a participant.

Reference: backend/docs/02-domain-model.md §§1, 8; backend/docs/03-rest-api-design.md §5. Both currently assume a much narrower session and concurrency model.

# Conversation & Orchestration UX


The central wire is a chronological conversation. Messages can start threads, request work, attach evidence or produce artifacts.

Addressing

- Plain message: visible to the room. In discussion mode, bots remain quiet unless addressed.
- @VIGIL: requests a response from that bot. Multiple mentions request independent parallel responses.
- @desk: convenes the configured specialist team and requests a synthesis.
- Reply: continues a specific discussion with its relevant context.
- Ask privately: opens a clearly separated personal conversation. It does not silently convert a public message into a private one.

Each room declares its default response policy. Investment Desk can default to convening; Open Discussion defaults to mentions only. The composer previews who will respond before sending. Mentioning and filtering are separate operations.

Bot collaboration

A bot may request another bot's help through a visible, attributed handoff:

    QUILL → VIGIL
    Check whether the reported exposure breaches the mandate.

The handoff links to its originating message, identifies the requested task and shows the recipient's response underneath. Bot-to-bot work inherits the initiating request's limits, not additional permissions.

Parallel work appears together under the initiating message, with individual status lines and responses in filing order. A compact activity summary prevents the room from becoming a stream of tool telemetry. Users can expand the work, stop an individual branch or cancel the entire run.

Bound handoffs by depth, elapsed time and resource budget. Reject recursive delegation. Further work requires a new human request or explicit continuation.

Ambient activity

Opt-in monitoring bots post into a separate Updates thread by default. Members can follow, mute or promote an update into the main conversation. Background alerts must not continuously convene other bots.

Room artifacts

- Dispatch → attributed, sourced specialist message.
- Lede → versioned Brief linked to the initiating question and contributing messages.
- Verdict strip → optional structured decision summary within a Brief.
- Ledger → evidence and conflict record for a message, run or Brief.
- Mandate → versioned room policy governing analysis.
- Book → permissioned personal or explicitly shared data resource.

A Chief is optional. Any authorized member can request a synthesis after discussion. A Brief identifies its author, participating specialists, missing contributions, applicable mandate and unresolved dissent. It can be pinned without displacing the conversation.

Changing the mandate offers Re-brief against new policy. Preserve the original Brief and show what changed rather than rewriting history.

Reference: frontend/docs/01-ui-spec.md §§5–6; backend/docs/04-agent-orchestration.md §§1, 3–6, 10; contracts/contract-matrix.md rows 4–7, 10, 12.

# Carrying Forward Night Wire


Keep the visual identity and editorial discipline. Replace the single-question layout with a room-oriented shell.

    Amber masthead: Room · visibility · environment · activity
    Rooms / Members     Conversation wire     Context inspector
                        Thread or Brief        Evidence
                        Sticky composer        Resources / Policy

The left rail switches between room navigation and the current roster. The right inspector is contextual: select a message for evidence, a bot for capabilities, or a Brief for its mandate and ledger.

Retain warm carbon, amber masthead, bone reading text, square detents, hairlines and the three typography voices. Spectral distinguishes editorial artifacts; Archivo carries conversation; Azeret Mono identifies participants, timestamps, sources and data.

Use the signature dispatch rail for coordinated bot work, not every casual message. Preserve blue provenance, explicitly labelled red DISSENT and green commit actions.

Keep Stance / Move / Window for finance Briefs. Other templates define their own structured summaries. Scenario chips become editable starter prompts rather than immediate submissions, especially in shared rooms.

Drop the fixed roster, permanent five-agent ceremony, global active question, decorative session clock and mandatory portfolio panel. Defer elaborate bot marketplaces, canvas layouts, voice rooms and desktop packaging.

Reference: DESIGN.md, Overview, Layout, Components and Do's and Don'ts; frontend/docs/02-components.md §§2–4.

# Tools, Memory & Services in the UI


Capability cards

Selecting a bot reveals its role, operator, available tools, permitted data, processing location, memory scope and recent activity. Distinguish capabilities the bot possesses from permissions granted in this room.

Tool activity

Show compact, expandable receipts beneath messages:

    VIGIL · Read portfolio · Completed
    QUILL · Retrieved filing · Completed
    MARA · Market data · Unavailable

Receipts expose safe inputs, source, timestamp, result summary and relevant cost or quota information. Never expose credentials, hidden prompts or private reasoning.

Consequential actions produce an approval card showing requester, action, affected account, destination, information disclosed and expiry. Offer Approve once and Deny; persistent grants belong in settings. Only the resource owner can authorize its use. Cancellation and denial remain visible outcomes.

Keep the initial finance experience advisory: no trading, money movement or book modification.

Memory

Distinguish current conversation context from saved memory. Provide three explicit scopes: personal, room and bot-specific within a room. Temporary runs can disable recall.

A recalled fact appears as a source chip, such as “Memory · Investment horizon,” opening its origin, owner, date and scope. Users can correct, forget or exclude it from future work. Explain when forgetting removes saved memory but leaves an existing conversation intact.

Bots may suggest “Remember this?” rather than silently accumulating sensitive facts. Room memory cannot absorb personal memory without permission.

Services

A personal Connections screen manages books, market-data subscriptions, watchlists, notification destinations and credential status. Room settings reference permitted connections, never credential values.

Separate permission to read a service from permission to publish its results. For example, VIGIL can analyze my portfolio privately, show me a proposed redacted summary and share it only after I approve. Other members do not inherit access to my portfolio.

Every material financial claim carries an expandable citation and as-of time. The evidence inspector links claims to source records, safe queries, calculations or memory. Conflicting sources remain prominent. Restricted evidence is identified as restricted rather than exposed through previews.

Reference: PRODUCT.md, Capabilities and Constraints; frontend/docs/04-data-requirements.md §§2–5; backend/docs/04-agent-orchestration.md §§3–4, 10; contracts/contract-matrix.md, Backend obligations 2, 6, 9.

# Risks & Open Questions


1. Is this initially a personal multi-bot application or a shared multi-human workspace? Recommend personal rooms first, with membership and authorization designed from inception.
2. Who may supply bots? Start with trusted, registered bots. Third-party execution introduces materially different disclosure and consent requirements.
3. What survives room deletion, temporary-room expiry and memory removal? Define retention and audit exceptions before promising deletion.
4. Who owns a shared mandate when members have different personal constraints? Keep room policy distinct from personal analysis settings.
5. How autonomous should bots become? Default to human-initiated, bounded work. Require explicit opt-in for monitoring and delegation.
6. When is a partial answer acceptable? Show incomplete coverage explicitly; do not manufacture consensus or silently reduce expected participation.

The existing contract excludes multi-user authentication, same-thread follow-ups and agent configuration. These require new product contracts, not cosmetic extensions.

Reference: contracts/README.md, Surface at a glance; backend/docs/02-domain-model.md §8; backend/docs/04-agent-orchestration.md §§9–10.

# Acceptance Themes


Use these as independently testable Anvil State PRD boundaries:

- Room lifecycle: create, invite, join, switch, archive and expire rooms; verify history visibility and isolation between users.
- Conversation: exercise individual mentions, parallel responses, bounded handoffs, cancellation, follow-ups and muted ambient updates.
- Evidence: every published analytical Brief has citations, applicable policy and linked dissent; prior revisions remain inspectable.
- Consent: denied, expired and revoked permissions prevent further use. Private resources never appear in unauthorized messages, notifications or citations.
- Resilience: cover empty rooms, unavailable bots, failed tools, pending approvals, partial answers, stale data and reconnects. Preserve drafts and reading position. Replayed events must not duplicate messages or actions.
- Accessibility: WCAG 2.2 AA, complete keyboard operation, visible focus, reduced motion, labelled statuses and batched screen-reader announcements. Incoming messages never steal focus or force scrolling.
- Responsive behavior: full rails on desktop, collapsible inspector at intermediate widths, conversation-first mobile layout with accessible drawers and sticky composer. Verify reflow at 320 CSS pixels.
- Testability: define fresh contracts and deterministic synthetic room fixtures before implementation. Separate rendering from transport. Test multiple identities, concurrent runs, approval races, event replay and snapshot recovery. Run browser journeys at desktop, tablet and mobile widths without external services.

Reference: frontend/docs/03-states-and-interactions.md §§1–5; frontend/docs/05-accessibility.md §§2–7; frontend/docs/06-web-ui-plan.md §§4–7; backend/docs/03-rest-api-design.md §§3.4–5.

The defining acceptance journey: a user asks a room a question, watches specialists collaborate, inspects a disagreement, authorizes narrowly scoped personal context, and leaves with a sourced conclusion they can revisit without repeating the conversation or surrendering control of their data.
