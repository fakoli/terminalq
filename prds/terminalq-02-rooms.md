# Project: TerminalQ Standalone — Rooms & Multi-Bot Conversation

**Depends on PRDs:** terminalq-01-foundation

## Summary

A room keeps a question, the specialists who answered it and the evidence behind their disagreements together. Members can ask one bot, convene a panel, stop work and return later to challenge a conclusion. Night Wire is the first room preset, not a required roster or workflow.

This PRD replaces the single-question desk interaction with durable private rooms (persistent and temporary), role- and history-bounded membership, explicit audience-versus-responder addressing, one-level root/parent threading, serialized per-bot Turn and BotRun scheduling with bounded non-cyclic handoffs, branch and turn cancellation, versioned mandate re-briefing, authorized room search and pins, per-user read state and drafts, ephemeral presence, and a responsive WCAG 2.2 AA multi-room browser workspace built on the shared amber-on-carbon editorial shell.

## Problem Statement & Why Now

The desk design treats each question as a fresh thread. A follow-up loses its parent, filtering can be mistaken for addressing, and a new mandate can replace the answer a user meant to compare. As bots gain access to personal services, ambiguity about who hears a question or may act on it risks disclosing private data. Room boundaries must precede those integrations.

## Target Users & Journeys

- **Investor challenging a specialist panel:** Asks QUILL about earnings. QUILL explicitly hands off to VIGIL to check exposure. The investor opens VIGIL’s dissent, follows its citation and asks under the original question what would change the conclusion.
- **Invited reviewer with future-only history:** An owner invites a reviewer to observe future discussion without sharing earlier research. The reviewer confirms role and history boundary before joining, returns at the first unread reply and inspects permitted evidence without seeing earlier content.
- **Researcher comparing answers in a temporary room:** Opens a temporary room after seeing its 24h expiry, backup-exclusion and tombstone rules, compares independent specialist answers with durable memory disabled by default, and decides whether to confirm promotion to persistent before expiry.
- **Multi-room keyboard analyst:** Switches between rooms via the keyboard-operable rooms and roster rail while incoming replies arrive elsewhere, keeping unsent drafts, focus and reading position intact, searching authorized room history, pinning key briefings and stopping a single slow branch without disrupting independent answers.

## Goals

- Make the audience, expected speakers and limits on their work clear before sending.
- Preserve attribution, disagreement and policy history across follow-ups, room switches and reconnects.
- Support useful conversations without requiring a coordinator, financial data or a fixed roster.
- Enforce strict membership, role and history boundaries identically across REST, SSE replay, search, pins, unread counters and bot inputs.

## Non-Goals

- Public discovery, federation, unsolicited background conversations or bot self-invitation.
- Implementing personal grants, memory storage, model adapters, live data or financial calculations. Rooms consume their contracts.
- Plugin compatibility, legacy data migration or reuse of the old implementation.
- Deeper than one visible reply level in v1 (nested sub-threads beyond root + immediate parent link are deferred).
- Enabling shared multi-human rooms at launch (multi-principal isolation and shared membership are modeled, authorized and tested from inception, but human sharing stays behind a launch feature flag disabled by default per D001).

## Success Metrics & KPIs

Per pilot cohort, measure the share of addressed turns receiving a substantive reply, the share of multi-bot turns followed by a linked human reply, time from send to first dispatch, and the proportion of reconnects converging without duplicates. Count each turn or reconnect once. Unauthorized delivery, duplicate execution and publication after cancellation block release.

Expansion gate (D011): 2-week pilot achieving ≥80% of requested bot turns completing, 0 unauthorized disclosures, ≥90% clean cancel/replay and p95 message acknowledgement ≤500ms.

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
- R022: Provide authorized room search over message text, artifact titles and body, bot names and UTC date range, strictly enforcing membership and per-participant history boundaries without leaking restricted snippets or counts.
- R023: Support personal pins scoped per user and owner-curated shared room pins, enforcing ownership permissions on shared pins and per-participant history boundaries on all pinned references.

## Architecture & Technical Constraints

Build all room capabilities directly inside the standalone Rust Cargo workspace (`edition = 2024`, `unsafe_code = "forbid"`, Axum, Tokio, SQLite WAL with SQLx migrations) and the React 19 + TypeScript + Vite browser application established by `terminalq-01-foundation`. The old mock, contract and backend notes under `docs/provenance/` are design references only. Retain the shared amber-on-carbon editorial shell — amber masthead (`#E89842`), warm carbon ground (`#0E0C09`), bone reading text (`#E9DECB`), square detents (`0px` radii), Spectral/Archivo/Azeret Mono voices and continuous dispatch rail — for coordinated work across all rooms; Night Wire finance panels remain profile-specific (D004). Keep transport inside hooks, components fixture-driven via typed props, and all derived facts (audience resolution, completion status, unread counts, search matches, mandate diffs) on the server.

### Strictly Additive `/api/v1` REST and `terminalq-sse-v1` Contract Rules

All contract additions must preserve 100% backward compatibility with the frozen `contracts/v1-baseline.json` (and its pinned `BASELINE_DIGEST`) without breaking any of the 9 baseline operations or schemas:

- **Frozen baseline surfaces stay untouched:** Do not alter existing `required` lists, property types, nullability, existing `enum` value sets (`Participant.role`, `Participant.status`, `RoomSummary.role`, `RoomDescriptor.profile`, `Contribution.kind`, `Artifact.oneOf` 6-branch union, `artifact.published.artifact_kind`, `event_envelope_schema.cause.kind`), existing descriptions, existing operation response status sets, or the 5 hard-locked schemas (`Problem`, `ProblemFieldError`, `BootstrapRequest`, `Principal`, `Session`).
- **Additive extensions on extensible schemas:** Add optional fields only (never in `required`) where baseline projections surface room metadata: `RoomSummary` / `RoomDescriptor` (`room_kind`, `room_status`, `room_role`, `purpose`, `reply_policy`, `expires_at`, `archived_at`, `unread_counts`, `execution_limits`), `Participant` (`room_role`, `history_visible_from_seq`, `availability_status`, `availability_label`, `operator_name`, `processing_destination`, `declared_capabilities`, `effective_permissions`), `Contribution` (`root_contribution_id`, `parent_contribution_id`, `audience`, `addressed_principal_ids`, `turn_id`, `bot_run_id`, `handoff`, `pinned_by_me`, `pinned_in_room`), and `RoomSnapshot` (`room_policy`, `active_turns`, `pins`, `unread`, `draft`, `mandate_versions`). Do not mutate baseline `role` (`[owner, member, bot]`) or `status` (`[active, invited, removed]`); represent `viewer` and granular bot availability (`available`, `queued`, `working`, `awaiting_approval`, `paused`, `unavailable`) through the new optional fields and dedicated room schemas (`RoomMember`, `RoomPresence`).
- **New `/api/v1` endpoints:** Every new endpoint declares a unique `operationId`, `security: [{cookieAuth: []}]`, inline `2xx` response(s) with `Cache-Control: $ref '#/components/headers/CacheControlNoStore'` (no `Set-Cookie`, no `3xx`, no `default`), `401`/`403`/`500`/`503` (plus `400`/`404` where applicable) referencing RFC 9457 Problem responses, closed object schemas (`additionalProperties: false`), RE2/Rust-`regex`-portable patterns (zero lookaheads/lookbehinds), and zero credential-like property names (use `invitation_code`, `token_budget`, `max_output_tokens`, never `token`, `secret`, `credential`, `password`, `cookie`, `bearer`, `jwt`).
  - Room lifecycle: `POST /api/v1/rooms`, `GET /api/v1/rooms/{room_id}`, `PATCH /api/v1/rooms/{room_id}`, `POST /api/v1/rooms/{room_id}/archive`, `POST /api/v1/rooms/{room_id}/renew`, `POST /api/v1/rooms/{room_id}/promote`, `GET /api/v1/rooms/{room_id}/tombstone`.
  - Membership & invitations: `GET /api/v1/rooms/{room_id}/members`, `PATCH /api/v1/rooms/{room_id}/members/{principal_id}`, `DELETE /api/v1/rooms/{room_id}/members/{principal_id}`, `GET /api/v1/rooms/{room_id}/invitations`, `POST /api/v1/rooms/{room_id}/invitations`, `POST /api/v1/rooms/{room_id}/invitations/{invitation_id}/revoke`, `GET /api/v1/invitations/{invitation_id}`, `POST /api/v1/invitations/{invitation_id}/accept`.
  - Messages & addressing: `POST /api/v1/rooms/{room_id}/messages/preview`, `POST /api/v1/rooms/{room_id}/messages`, `GET /api/v1/rooms/{room_id}/messages`.
  - Turns, handoffs, cancellation & re-briefs: `GET /api/v1/rooms/{room_id}/turns`, `GET /api/v1/rooms/{room_id}/turns/{turn_id}`, `POST /api/v1/rooms/{room_id}/turns/{turn_id}/cancel`, `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel`, `POST /api/v1/rooms/{room_id}/handoffs`, `GET /api/v1/rooms/{room_id}/mandate/versions`, `POST /api/v1/rooms/{room_id}/briefings/{artifact_id}/rebrief`.
  - Search, pins, read state, drafts & presence: `GET /api/v1/rooms/{room_id}/search`, `GET /api/v1/rooms/{room_id}/pins`, `POST /api/v1/rooms/{room_id}/pins`, `DELETE /api/v1/rooms/{room_id}/pins/{pin_id}`, `GET /api/v1/rooms/{room_id}/read-state`, `PUT /api/v1/rooms/{room_id}/read-state`, `GET /api/v1/rooms/{room_id}/draft`, `PUT /api/v1/rooms/{room_id}/draft`, `DELETE /api/v1/rooms/{room_id}/draft`, `GET /api/v1/rooms/{room_id}/presence`, `PUT /api/v1/rooms/{room_id}/presence`.
- **Errors and conflict variants:** Use HTTP `400` `ValidationProblem` (never `422`) for validation errors. Add a closed derived `RoomConflictProblem` (HTTP `409`, composing `Problem` via `allOf`, `not: { required: [errors] }`, safe constants, codes `conflicting_idempotency_key`, `stale_revision`, `stale_roster_revision`, `stale_policy_revision`, `invitation_unavailable`, `cycle_rejected`, `budget_exceeded`, `room_read_only`, `room_expired`) and register it alongside all new `409`-capable `operationId`s and golden examples in `contracts/validate.py` (`PROBLEM_SCHEMA_SPECS`, `PROBLEM_SAFE_*`, `OPERATION_CONFLICT_VARIANTS`, `EXAMPLE_SCHEMA_MAP`).
- **Additive durable SSE events (`contracts/events.yaml`):** Preserve all baseline `terminalq-sse-v1` normatives and the 3 canonical events. Add durable room events with closed `payload_schema`s and matching `entity_bindings`: `room.updated`, `room.archived`, `room.expired`, `member.joined`, `member.removed`, `invitation.updated`, `message.created`, `turn.updated`, `bot_run.updated`, `handoff.created`, `pin.updated`, `read_state.updated`. Ephemeral human presence and typing remain non-durable and never advance `room_seq`.
- **Serialized contract wave:** Execute `T201` after `terminalq-01-foundation` (`T106`) and `terminalq-05-qualification:T518`/`T519` land, regenerating `apps/web/src/api/schema.d.ts` alongside `contracts/openapi.yaml`, `contracts/events.yaml` and `contracts/validate.py` in one atomic contract step so CI's `contract-drift.test.ts` stays green before parallel backend and frontend consumer waves run.
- **Collision-free Rust module export & schema wiring:** Every task that introduces a new Rust submodule explicitly owns its crate's `src/lib.rs` export in a serialized dependency chain (zero same-wave `lib.rs` collisions): `T202` owns `crates/terminalq-store/src/{lib.rs,migrations.rs,startup.rs}` (reconciling `STORE_SCHEMA_VERSION = 4` with `migrations.rs` once `terminalq-01-foundation:T112` lands), `T203` owns `crates/terminalq-domain/src/lib.rs`, `T204 -> T205 -> T206 -> T207 -> T209 -> T210` serialize `crates/terminalq-store/src/lib.rs` exports, `T207 -> T208` serialize `crates/terminalq-runtime/src/lib.rs` exports, and `T204 -> T205 -> T206 -> T209 -> T210 -> T211` serialize `crates/terminalq-api/src/lib.rs` exports culminating in router mounting in `server.rs`. Browser tasks `T212`–`T214` deliver fixture-driven room components and hooks cleanly without colliding with `terminalq-01-foundation`'s open shell files (`App.tsx`, `NightWireShell.tsx`, `client.ts`).

### Transactional Persistence, Scheduler & Isolation Invariants

Commit message, scheduling intent (`Turn` + planned `BotRun` rows), idempotency record and durable events atomically in a single serialized SQLite transaction before asynchronous execution begins. Recheck room status (active vs archived/expired), membership, role and disclosure rights immediately before execution and again immediately before publication. Every `BotRun` carries a monotonic `execution_generation`; cancellation, bot removal, room archive or temporary expiry increments or invalidates the active generation so late adapter outputs are rejected deterministically without mutating the transcript.

Enforce each participant's `history_visible_from_seq` boundary centrally across `GET /rooms/{id}/snapshot`, `GET /rooms/{id}/messages`, `GET /rooms/{id}/search`, `GET /rooms/{id}/pins`, `GET /rooms/{id}/read-state`, `GET /rooms/{id}/events` replay and bot context assembly. Restricted parent messages omit text and citations from previews and generated context.

Temporary rooms record `expires_at` (24h default, renewable before expiry), `durable_memory_enabled = false`, `backup_excluded = true`, and upon expiry transition immediately to denied reads/writes, cancel active runs and invitations, purge room messages/artifacts/search rows within ≤1h, and retain only a non-content tombstone (`room_id`, `expired_at`, `purged_at`, `policy_reason`).

Durable events carry `room_id`, strictly increasing `room_seq`, `event_id`, `entity_id`, `entity_revision`, `event_type`, UTC `occurred_at` and `cause`. Deduplicate at-least-once delivery by stable entity ID. Resume with `Last-Event-ID`; on `reset` (`replay_expired`, `sequence_gap`, `authorization_changed`, `queue_overflow`) discard incremental state, fetch an authorized snapshot (or clear cached room state and stop reconnecting on `authorization_changed` / HTTP 401/403/404), and resume strictly above `watermark.event_seq`.

## Features

### F001: Additive room contracts, lifecycle and temporary rooms

Define strictly additive `/api/v1` room REST and SSE contracts, install the additive multi-bot room schema, manage private persistent and temporary room lifecycles including expiry tombstones and archiving, and wire history-bounded SSE replay and restart convergence.

**Requirements:** R001, R002, R006, R021

### F002: Membership, invitations and history boundaries

Enforce human owner/member/viewer and bot member/viewer roles in pure domain rules and server endpoints, issue identity-bound revocable invitations with pre-join and bot-capability disclosure previews, enforce per-participant history boundaries across all surfaces, and terminate access and work on removal.

**Requirements:** R003, R004, R005, R006

### F003: Messages, threads, addressing and broadcast preview

Persist messages with stable IDs, one-level root/parent thread links and atomic scheduling intent; preview audience separately from responders under explicit-addressing defaults; confirm bounded Broadcast lists; and isolate presentation filters from execution.

**Requirements:** R007, R008, R015

### F004: Turn and BotRun scheduler, bounded handoffs, cancellation and re-briefing

Schedule per-bot serialized turns per room with parallel cutoff snapshots, validate explicit non-cyclic handoffs within shared turn limits, propagate branch and turn cancellation while rejecting late results, report plan completion with missing voices, and manage versioned mandate re-briefings without rewriting prior syntheses.

**Requirements:** R009, R010, R011, R012, R013, R014, R017

### F005: Authorized room search, pins, unread state, drafts and presence

Provide authorized FTS5 room search bounded by history visibility, personal and owner-curated shared room pins, monotonic per-user read cursors with separated unread counters, persisted per-user room drafts, and ephemeral human presence separated from bot availability in words.

**Requirements:** R018, R019, R022, R023

### F006: Multi-room browser rail, addressing UX, contextual inspector and accessibility

Deliver the keyboard-operable rooms and roster rail, creation/invitation disclosure dialogs, addressing and Broadcast-preview sticky composer, attributed dispatch and versioned lede/re-brief comparison views, contextual inspector, search/pins panel, responsive mobile drawers and WCAG 2.2 AA compliance.

**Requirements:** R015, R016, R017, R018, R019, R020, R021, R022, R023

## Tasks

### T201: Define strictly additive /api/v1 room REST schemas, SSE events, golden examples and regenerated browser types

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** contracts/openapi.yaml, contracts/events.yaml, contracts/validate.py, contracts/examples/room-detail.json, contracts/examples/room-turn.json, apps/web/src/api/schema.d.ts

Author the strictly additive `/api/v1` REST operations, closed schemas, `RoomConflictProblem` (HTTP 409) variant, durable SSE events with entity bindings, validator registrations, golden examples and regenerated `apps/web/src/api/schema.d.ts` while keeping `contracts/v1-baseline.json` intact (executed in the serialized contract wave after `terminalq-01-foundation:T106` and `terminalq-05-qualification:T518`/`T519` land).

**Acceptance criteria:**

- When `contracts/openapi.yaml` and `contracts/events.yaml` are validated, then every new room lifecycle, membership, invitation, message, preview, turn, run, handoff, re-brief, search, pin, read-state, draft and presence operation and durable SSE event conforms to OpenAPI 3.1, `cookieAuth`, `Cache-Control: no-store`, RFC 9457 problems (HTTP 400 for validation, registered `RoomConflictProblem` for 409), `additionalProperties: false`, RE2-portable regexes and zero credential-like property names.
- When compatibility validation checks the frozen `contracts/v1-baseline.json`, then all 9 baseline operations, baseline required fields, baseline enums, 6-branch `Artifact.oneOf`, locked `Problem`/`Principal`/`Session` schemas, baseline SSE normatives and pinned `BASELINE_DIGEST` remain unchanged and valid.
- When `./scripts/validate-contracts` validates `contracts/examples/room-detail.json` and `contracts/examples/room-turn.json` against their registered `EXAMPLE_SCHEMA_MAP` schemas and browser types regenerate into `apps/web/src/api/schema.d.ts`, then validation and TypeScript typechecking exit zero with zero contract drift.

**Verification:**

- `./scripts/validate-contracts` (covers 1, 2, 3)
- `npm --prefix apps/web run typecheck` (covers 3)

### T202: Add additive SQLite multi-bot rooms schema migration and startup integrity checks

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/migrations/0004_rooms_multi_bot.sql, crates/terminalq-store/src/lib.rs, crates/terminalq-store/src/migrations.rs, crates/terminalq-store/src/startup.rs, crates/terminalq-store/tests/rooms_schema_tdd.rs
**Dependencies:** T201

Install one versioned, additive SQLite migration (`0004_rooms_multi_bot.sql`) leaving `0001`–`0003` immutable, reconciling `STORE_SCHEMA_VERSION = 4` with `migrations.rs` (from `terminalq-01-foundation:T112`) and `startup.rs`, covering room settings and non-content tombstones, membership details and invitations, threaded messages, turns/runs/handoffs, mandate versions and re-brief links, FTS5 search index, pins, read state and drafts.

**Acceptance criteria:**

- When a fresh store or a supported v3 store upgrades through `0004_rooms_multi_bot.sql` and `migrations.rs`, then `STORE_SCHEMA_VERSION` advances to 4 and all room lifecycle, membership, invitation, message, turn, bot-run, handoff, mandate-version, FTS5 search, pin, read-state and draft tables, indexes and triggers are installed while preserving all existing foundation rows and migration checksums.
- When database invariants are tested directly, then bot owners are rejected, invalid room roles or out-of-range execution limits fail closed, temporary rooms record `backup_excluded = 1` and `durable_memory_enabled = 0` by default, and tombstones store only non-content metadata (`room_id`, `expired_at`, `purged_at`, `policy_reason`).
- When a database with missing, extra or tampered v4 schema objects is opened, then `migrations.rs` and `startup.rs` schema validation fail closed without modifying or replacing the database.

**Verification:**

- `cargo test --locked -p terminalq-store --test rooms_schema_tdd` (covers 1, 2, 3)

### T203: Model room policy, roles, history boundaries, addressing and turn-budget invariants in terminalq-domain

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-domain/src/room_policy.rs, crates/terminalq-domain/src/membership.rs, crates/terminalq-domain/src/addressing.rs, crates/terminalq-domain/src/turn_rules.rs, crates/terminalq-domain/src/lib.rs, crates/terminalq-domain/tests/rooms_domain_tdd.rs
**Dependencies:** T201

Implement pure, framework-free domain types and fail-closed invariants for room lifetimes, execution limits, membership roles, history boundaries, audience/responder resolution, one-level threading and cycle-free handoff budgets while keeping `terminalq-domain`'s dependency allowlist intact.

**Acceptance criteria:**

- When room policy and execution limits are constructed, then default reply policy addresses only explicit selections and resolved `@mentions` (coordinator opt-in per D002), default limits match D007 (1 active turn/bot/room, ≤3 bot replies/human message, ≤2 handoff hops, 60s timeout) with owners permitted only to lower limits, and temporary rooms enforce 24h renewable TTL and durable-memory-off defaults.
- When membership roles and history boundaries are evaluated, then only human owners manage policy/membership/retention, only human owners and members initiate turns, viewers are read-only, bots are restricted to member or viewer (never owner), and default joining visibility starts at future sequence numbers only (D005).
- When addressing preview and one-level threading rules run, then audience and responders resolve separately, explicit selections and `@mentions` override defaults, Broadcast yields an explicit bounded recipient list, display filtering changes neither execution nor audience, ambiguous mentions or changed roster revisions fail closed without broadening recipients, and a reply to a reply preserves the original root while linking its immediate parent (D008).
- When handoff graphs and shared turn budgets are checked, then reciprocal or transitive cycles are rejected, fan-out/depth/run/call/token/elapsed-time caps are enforced across all branches without authority expansion or limit resets, and `terminalq-domain` compiles within its pure-domain dependency allowlist.

**Verification:**

- `cargo test --locked -p terminalq-domain --test rooms_domain_tdd` (covers 1, 2, 3, 4)

### T204: Implement private room lifecycle, temporary-room expiry purge, renewal, promotion and archive

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/room_lifecycle.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-api/src/rooms_lifecycle.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-store/tests/room_lifecycle_tdd.rs, crates/terminalq-api/tests/rooms_lifecycle_tdd.rs
**Dependencies:** T202, T203

Provide durable store operations and authenticated `/api/v1/rooms` lifecycle endpoints (exporting `room_lifecycle` and `rooms_lifecycle` in their crate roots) for creating persistent or temporary rooms, updating policy with optimistic concurrency, renewing or promoting temporary rooms, archiving to read-only, and sweeping expired temporary rooms into non-content tombstones.

**Acceptance criteria:**

- When an owner creates a private persistent room with name, purpose, preset or empty roster and reply policy, then the room persists atomically with an idempotency key and reopens after restart with membership, history and artifacts intact; stale `expected_revision` policy writes return HTTP 409 `RoomConflictProblem` (`stale_revision`) without mutating state.
- When an owner creates a temporary room, then expiry (24h default) and retention exceptions (backup exclusion, ≤1h post-expiry purge, minimal non-content tombstone, durable memory disabled) are surfaced prior to confirmation; renewing before expiry extends the deadline, and promoting to persistent requires explicit owner confirmation.
- When a temporary room expires or an owner archives a room, then active runs and pending invitations are cancelled atomically; archived rooms block sends while preserving authorized read-only history and authorship, whereas expired temporary rooms immediately deny reads and writes, purge content within the expiry sweep and leave only a non-content tombstone at `GET /api/v1/rooms/{room_id}/tombstone`.

**Verification:**

- `cargo test --locked -p terminalq-store --test room_lifecycle_tdd` (covers 1, 2, 3)
- `cargo test --locked -p terminalq-api --test rooms_lifecycle_tdd` (covers 1, 2, 3)

### T205: Implement membership roles, identity-bound invitations, bot capability disclosure, removal and history boundaries

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/membership.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-api/src/rooms_membership.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-store/tests/membership_tdd.rs, crates/terminalq-api/tests/rooms_membership_tdd.rs
**Dependencies:** T204

Implement room membership management, identity-bound expiring and revocable invitations with pre-join and bot-capability disclosure previews, participant removal with work cancellation, and reusable server-side history-boundary enforcement across independent synthetic principals, exporting `membership` and `rooms_membership` cleanly from their crate roots.

**Acceptance criteria:**

- When an owner issues a room invitation, then it is identity-bound, expiring and revocable, pre-join inspection displays role, history boundary (default future-only; optional explicit range) and included context, bot invitations additionally show operator, processing destination, requested capabilities and effective permissions before owner confirmation, and human-sharing invitations fail closed while the D001 launch sharing flag is disabled while remaining fully exercisable in multi-principal tests when enabled.
- When an invitation expires or is revoked before or during acceptance, then `POST /api/v1/invitations/{invitation_id}/accept` fails closed with HTTP 409 `invitation_unavailable` and grants neither membership nor context access.
- When a viewer joins with future-only visibility, then earlier messages, previews, artifacts, unread counts and bot inputs are excluded from authorized reads, restricted parent content and citations are omitted, posting or turn initiation by viewers is rejected with HTTP 403, and joining grants neither personal resource access nor publication rights.
- When a human or bot participant is removed via `DELETE /api/v1/rooms/{room_id}/members/{principal_id}`, then active and queued work by or for that participant is cancelled atomically, subsequent reads are denied, an authoritative `member.removed` event commits, and historical authorship on prior committed messages is preserved.

**Verification:**

- `cargo test --locked -p terminalq-store --test membership_tdd` (covers 1, 2, 3, 4)
- `cargo test --locked -p terminalq-api --test rooms_membership_tdd` (covers 1, 2, 3, 4)

### T206: Implement message persistence, one-level root/parent threading, addressing resolution and broadcast preview

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/messages.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-api/src/rooms_messages.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-store/tests/messages_threading_tdd.rs, crates/terminalq-api/tests/rooms_messages_tdd.rs
**Dependencies:** T205

Persist human and bot messages with root and immediate-parent reply links, serve separate audience and responder previews, enforce explicit-addressing defaults and Broadcast bounds, and commit messages with scheduling intent and idempotency records atomically, exporting `messages` and `rooms_messages` from their crate roots.

**Acceptance criteria:**

- When a member calls `POST /api/v1/rooms/{room_id}/messages/preview`, then the server returns separate `audience` and expected `responders` lists, `roster_revision`, `policy_revision` and an explicit bounded recipient list for Broadcast without mutating state; unaddressed posts yield silence unless coordinator-led replies were opted in, explicit selections and resolved `@mentions` override defaults, and any display filter leaves execution and audience unchanged.
- When a member posts `POST /api/v1/rooms/{room_id}/messages`, then message, scheduling intent, idempotency record and durable events commit atomically returning `201 Created`; identical idempotent retries return the original result without duplicate execution, while conflicting keys, ambiguous mentions, or stale `expected_roster_revision`/`expected_policy_revision` fail closed with HTTP 409 so recipients never broaden silently.
- When a member replies to a reply, then the stored message stays under the original `root_contribution_id` while recording `parent_contribution_id` to its immediate parent, never replaces prior messages, omits text and citations of parents outside the caller's history boundary, and rejects writes from viewers or against archived/expired rooms.

**Verification:**

- `cargo test --locked -p terminalq-store --test messages_threading_tdd` (covers 1, 2, 3)
- `cargo test --locked -p terminalq-api --test rooms_messages_tdd` (covers 1, 2, 3)

### T207: Implement Turn and BotRun scheduler with per-bot room serialization, shared cutoffs and settlement

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/turns.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-runtime/src/scheduler.rs, crates/terminalq-runtime/src/lib.rs, crates/terminalq-store/tests/turns_store_tdd.rs, crates/terminalq-runtime/tests/scheduler_tdd.rs
**Dependencies:** T206

Execute committed scheduling intent as durable `Turn` and `BotRun` state machines (exporting `turns` in `terminalq-store` and `scheduler` in `terminalq-runtime`) with one active turn per bot per room, visible FIFO queueing, shared input cutoffs across parallel branches, execution/publication authorization rechecks, run timeouts and plan-based completion settlement.

**Acceptance criteria:**

- When a human request creates a turn, then the turn records trigger message, `input_cutoff_seq`, policy versions and participant plan, and parallel `BotRun`s share the cutoff without sharing private context while rechecking room state, membership and disclosure rights before execution and before publication.
- When overlapping human requests address the same bot in one room, then at most one turn is active for that bot in that room (including `awaiting_approval` waits) and later requests queue visibly in filing order while other bots in the room and the same bot in other rooms progress concurrently.
- When planned runs finish, time out (60s default per D007) or fail, then replies group under their trigger in filing order, turn settlement reports `complete`, `partial`, `failed` or `cancelled` against the recorded plan naming missing contributions and reasons, coordinator synthesis executes only after planned contributors settle, and if no usable contribution remains the turn reports failure rather than fabricating a verdict.

**Verification:**

- `cargo test --locked -p terminalq-store --test turns_store_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-runtime --test scheduler_tdd` (covers 1, 2, 3)

### T208: Implement explicit bounded handoffs, cycle rejection, cancellation and versioned mandate re-briefing in terminalq-runtime

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/handoffs.rs, crates/terminalq-runtime/src/rebrief.rs, crates/terminalq-runtime/src/lib.rs, crates/terminalq-runtime/tests/handoffs_cancel_tdd.rs, crates/terminalq-runtime/tests/rebrief_tdd.rs
**Dependencies:** T207

Implement explicit policy-permitted bot handoffs with cycle and shared-budget enforcement, branch-subtree and full-turn cancellation with late-result rejection, and versioned mandate re-briefing engines in `terminalq-runtime` (exporting `handoffs` and `rebrief` in `crates/terminalq-runtime/src/lib.rs`) without rewriting prior syntheses.

**Acceptance criteria:**

- When an active run requests a handoff, then only an explicit, policy-permitted handoff adds a target bot to the turn plan recording requester, target, task, `parent_run_id`, `originating_message_id` and linked result; bot prose and `@mentions` in bot messages never trigger work, and reciprocal or transitive cycles (such as QUILL → VIGIL → QUILL) and shared fan-out/hop/run/call/token/time budget violations are rejected visibly without expanding authority or resetting limits.
- When an initiator or room owner cancels a single run branch or an entire turn, then affected queued, running and awaiting-approval work and descendants stop atomically, independent branches survive on branch cancellation, committed replies are retained, and late adapter results carrying superseded execution generations are rejected.
- When an owner saves a mandate or requests a re-brief against a selected synthesis, then saving an unchanged mandate creates neither a new version nor a turn, stale `expected_revision` writes fail closed without altering any in-flight turn's recorded policy version, and an effective change creates an immutable mandate version plus a linked re-brief turn preserving the original synthesis, mandate, evidence and verdict alongside the new version.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test handoffs_cancel_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-runtime --test rebrief_tdd` (covers 3)

### T209: Implement authorized FTS5 room search and personal or owner-curated room pins

**Feature:** F005
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-store/src/search_pins.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-api/src/rooms_search_pins.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-store/tests/search_pins_tdd.rs, crates/terminalq-api/tests/rooms_search_pins_tdd.rs
**Dependencies:** T207

Index room messages, artifact titles/body and bot attribution in SQLite FTS5 for authorized history-bounded search (D009), and persist personal user pins alongside owner-curated shared room pins (D010), exporting `search_pins` and `rooms_search_pins` from their crate roots.

**Acceptance criteria:**

- When an authorized participant queries `GET /api/v1/rooms/{room_id}/search` with text, bot name or UTC date-range filters, then matches across message text, artifact titles/body and bot names return in deterministic order strictly at or above the caller's `history_visible_from_seq`; non-members, removed participants and expired temporary rooms receive HTTP 403/404 with zero leaked snippets or counts.
- When a participant creates or removes a personal pin (`scope = "personal"`) or a room owner creates or removes a shared room pin (`scope = "room"`), then personal pins remain private to the creating principal, non-owner attempts to mutate shared room pins fail with HTTP 403, pinned items outside a viewer's history boundary are withheld, and shared pin changes commit durable `pin.updated` events atomically.

**Verification:**

- `cargo test --locked -p terminalq-store --test search_pins_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-api --test rooms_search_pins_tdd` (covers 1, 2)

### T210: Implement per-user read state, separated unread counters, drafts and ephemeral presence

**Feature:** F005
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-store/src/user_room_state.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-api/src/rooms_state.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-store/tests/user_room_state_tdd.rs, crates/terminalq-api/tests/rooms_state_tdd.rs
**Dependencies:** T209

Persist per-user per-room read cursors, reading-position anchors, separated unread counters and drafts, and expose ephemeral human presence alongside server-authored bot availability statuses in words, exporting `user_room_state` and `rooms_state` from their crate roots.

**Acceptance criteria:**

- When a user reads or updates `GET/PUT /api/v1/rooms/{room_id}/read-state`, then `last_read_seq` and reading position persist per user and room, advance only through viewed messages or explicit mark-read, and server-computed `unread_replies`, `unread_mentions` and `unread_approvals` remain strictly separated and bounded by the user's `history_visible_from_seq`.
- When a user edits, saves or clears `GET/PUT/DELETE /api/v1/rooms/{room_id}/draft`, then draft text, reply target and addressing selections persist per user and room across switches and restarts without leaking across principals.
- When clients poll or heartbeat `GET/PUT /api/v1/rooms/{room_id}/presence`, then transient human presence (`online`/`away`, non-durable, never advancing `room_seq`) is kept separate from bot availability/work/approval-wait/pause statuses expressed in words, and a contribution marked `DISSENT` never alters the bot's availability status.

**Verification:**

- `cargo test --locked -p terminalq-store --test user_room_state_tdd` (covers 1, 2, 3)
- `cargo test --locked -p terminalq-api --test rooms_state_tdd` (covers 1, 2, 3)

### T211: Expose turn/handoff/re-brief routes, mount room routers in server, enforce history-bounded SSE replay and verify reconnect convergence

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-api/src/rooms_turns.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-api/src/server.rs, crates/terminalq-api/src/sse.rs, crates/terminalq-store/src/events.rs, crates/terminalq-api/tests/rooms_integration_tdd.rs
**Dependencies:** T208, T210

Implement and export the turn, handoff, cancellation and mandate re-brief HTTP handlers (`rooms_turns.rs`), mount all six room sub-routers into `crates/terminalq-api/src/server.rs`, enforce per-participant history boundaries and immediate removal/expiry `reset` (`authorization_changed`) termination on SSE streams, and prove multi-principal replay, restart and polling convergence.

**Acceptance criteria:**

- When `rooms_turns.rs` is exported in `crates/terminalq-api/src/lib.rs` and all six room sub-routers are mounted in `crates/terminalq-api/src/server.rs`, then every room, turn, handoff, cancel and re-brief endpoint enforces local host/origin trust, `cookieAuth` and HTTP 409 `RoomConflictProblem` conflict codes while serving committed room events in strict `room_seq` order over `GET /api/v1/rooms/{room_id}/events`.
- When a viewer joins with future-only visibility or a participant is removed or a temporary room expires during an active SSE connection, then SSE replay omits all events below `history_visible_from_seq` and revocation immediately emits `reset` (`reason: "authorization_changed"`) and closes the stream while blocking subsequent snapshot and replay reads.
- When a client retries an idempotent send after server restart and replay history has expired (`reset` `replay_expired`), then snapshot polling and resumed SSE above `watermark.event_seq` converge on the exact same ordered transcript, turn status and separated unread counts with zero duplicate messages, executions or unread increments.

**Verification:**

- `cargo test --locked -p terminalq-api --test rooms_integration_tdd` (covers 1, 2, 3)

### T212: Build typed room API client, workspace hooks, rooms/roster rail and creation/invitation dialogs

**Feature:** F006
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/api/rooms.ts, apps/web/src/hooks/useRoomsWorkspace.ts, apps/web/src/components/RoomsRail.tsx, apps/web/src/components/RoomCreateDialog.tsx, apps/web/src/components/RoomInviteDialog.tsx, apps/web/tests/rooms-rail.test.tsx
**Dependencies:** T201

Create the typed room REST client helpers, hook-owned room-list/draft/read-state/presence synchronization, keyboard-operable rooms and roster rail, and room creation and invitation confirmation dialogs keeping transport strictly out of components.

**Acceptance criteria:**

- When a user switches rooms in `RoomsRail`, then unsent drafts and reading positions are preserved per user and room, separated unread reply/mention/approval counters display accurately, and background room activity never switches rooms, steals focus or forces scrolling.
- When an owner opens `RoomCreateDialog`, then persistent vs temporary room choices clearly display temporary 24h expiry, backup-exclusion, ≤1h purge, non-content tombstone and durable-memory-disabled rules before creation, allow preset or empty roster selection, and require explicit owner confirmation for promoting a temporary room.
- When an owner prepares or accepts an invitation in `RoomInviteDialog`, then role, future-only or range history boundary and included context are shown before confirmation, and bot invitations display operator, processing destination, requested capabilities and effective room permissions.
- When `RoomsRail` renders participants, then transient human presence is distinguished in words from bot availability, work, approval waits and pauses, dissent never alters bot availability, and components perform zero direct `fetch`/`EventSource` calls.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2, 3, 4)
- `npm --prefix apps/web test -- tests/rooms-rail.test.tsx` (covers 1, 2, 3, 4)

### T213: Build addressing composer with audience/responder preview, broadcast confirmation, threads and turn controls

**Feature:** F006
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/hooks/useAddressingPreview.ts, apps/web/src/components/RoomComposer.tsx, apps/web/src/components/MessageThreadList.tsx, apps/web/src/components/TurnActivityBar.tsx, apps/web/src/components/HandoffCard.tsx, apps/web/tests/rooms-composer-turns.test.tsx
**Dependencies:** T212

Build the sticky composer with separate audience and responder previews, Broadcast confirmation, editable scenario-starter population, one-level attributed thread rendering, explicit handoff cards and branch/turn cancellation controls.

**Acceptance criteria:**

- When a member drafts a message or clicks a scenario starter in `RoomComposer`, then room visibility appears beside the send action, `audience` and expected `responders` preview separately, scenario starters populate an editable draft without sending, explicit Broadcast shows its bounded recipient list before submission, and filtering the wire never changes execution or audience.
- When the room roster or policy changes or a mention is ambiguous before send, then the preview invalidates, the user's draft is preserved verbatim and confirmation is requested without broadening recipients silently.
- When `MessageThreadList`, `TurnActivityBar` and `HandoffCard` render turns, then human messages render as compact rows, substantive bot messages render as attributed dispatch cards grouped under their trigger in filing order with one visible reply level (root + immediate parent link), restricted parents omit text and citations, handoffs display requester, target, task, parent run, originating message, linked result and any cycle/limit rejection, and Stop Branch vs Cancel Turn controls invoke branch or full-turn cancellation while showing queued, running, awaiting-approval, complete, partial, failed and cancelled outcomes with missing voices.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2, 3)
- `npm --prefix apps/web test -- tests/rooms-composer-turns.test.tsx` (covers 1, 2, 3)

### T214: Build contextual inspector, versioned re-brief comparison, search/pins, responsive drawers and WCAG 2.2 AA polish

**Feature:** F006
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/components/RoomInspector.tsx, apps/web/src/components/RebriefComparison.tsx, apps/web/src/components/RoomSearchPinsPanel.tsx, apps/web/src/components/RoomsWorkspaceLayout.tsx, apps/web/src/styles/rooms.css, apps/web/tests/rooms-inspector-a11y.test.tsx
**Dependencies:** T212, T213

Compose the shared amber-on-carbon multi-room workspace layout, contextual inspector (evidence, ledger conflicts, book snapshots, sanitized activity receipts, search and pins), side-by-side mandate re-brief comparison, collapsible inspector and mobile drawers with focus return, and WCAG 2.2 AA keyboard/reduced-motion/320px reflow checks.

**Acceptance criteria:**

- When a reader opens a synthesis or inspects a message in `RoomInspector` and `RebriefComparison`, then analytical claims link to timestamped evidence, ledger conflicts and missing voices remain visible even with the inspector collapsed, optional server-authored verdict fields and labelled `DISSENT` appear beside the conclusion, authorized book snapshots and sanitized receipts render verbatim, and effective mandate re-briefs display changed inputs and conclusions alongside the original synthesis without rewriting prior mandate, evidence or verdict records.
- When a reader uses `RoomSearchPinsPanel`, then search queries filter by message text, artifact title/body, bot name and date range within authorized history, and personal pins remain distinct from owner-curated shared room pins.
- When `RoomsWorkspaceLayout` renders across desktop, intermediate and narrow viewports down to 320 CSS pixels, then the shared amber-on-carbon editorial shell applies across all rooms (with finance panels scoped to Night Wire), the inspector collapses at intermediate widths, narrow widths use conversation-first mobile drawers with focus return, and 320px reflows with zero horizontal page scroll.
- When keyboard and screen-reader users switch rooms, inspect sources, toggle drawers and receive live SSE updates or reconnects, then focus and reading position survive, `prefers-reduced-motion` suppresses motion, live announcements are batched via `aria-live`, and automated WCAG 2.2 AA accessibility assertions pass.

**Verification:**

- `npm --prefix apps/web run typecheck` (covers 1, 2, 3, 4)
- `npm --prefix apps/web test -- tests/rooms-inspector-a11y.test.tsx` (covers 1, 2, 3, 4)

## Edge Cases & Failure Modes

- A changed roster or ambiguous mention invalidates the preview. Keep the draft and request confirmation; never broaden recipients silently.
- If an invite expires or is revoked during acceptance, deny entry with HTTP 409 (`invitation_unavailable`). If a parent is restricted by a participant's history boundary, omit its text and citations from previews, search snippets and generated context.
- If a bot times out or fails during a panel, preserve successful replies and name the missing contribution and reason. If no usable contribution remains, report failure rather than fabricating a verdict.
- Reject stale policy or mandate writes (`stale_revision`) and offer reload. A mandate change during execution cannot silently alter the running turn’s recorded inputs; saving an unchanged mandate creates neither a new version nor work.
- If a bot is removed, a room is archived or a temporary room expires while runs or handoffs are active, cancel affected work immediately, reject late adapter results via execution generation checks, and close affected SSE streams with `reset` (`authorization_changed`).
- If incoming SSE events arrive for background rooms or during source inspection, update separated unread counters without switching rooms, stealing focus or forcing scroll jumps.

## Acceptance Criteria

- When a viewer joins with future-only visibility, then earlier content is absent from history, previews, search, pins, unread counts and replay, and posting is denied.
- When an invitation expires or is revoked before acceptance, then no membership or context access is granted.
- When a bot is removed during execution, then its pending work stops and no late reply appears. Archiving prevents further sends; temporary expiry also prevents reads and leaves only a non-content tombstone after purge.
- When a member filters the wire and mentions a different bot, then only the addressed bot starts. An explicit broadcast shows its bounded recipient list before submission.
- When QUILL hands off to VIGIL and VIGIL attempts a reciprocal handoff, then the cycle stops visibly and the investor can reply to VIGIL under the original question.
- When overlapping requests address the same bot, then runs serialize within that room while another room progresses. Stopping one branch leaves independent replies intact; cancelling the turn blocks all remaining output.
- When a specialist fails during a panel, then the partial result identifies the gap and links surviving dissent and evidence.
- When an owner changes the mandate and requests a re-brief, then both versions remain inspectable. Saving an unchanged mandate creates neither a version nor work.
- When a send is retried after restart and replay has expired, then polling and resumed SSE converge on the same ordered transcript and read state without another execution.
- When a participant searches room history or pins an item, then search matches message text, artifact titles/body, bot names and date range strictly within authorized history boundaries, personal pins stay private to the user, and only the room owner can manage shared room pins.
- When keyboard and screen-reader users switch rooms, inspect sources and return during incoming replies, then drafts, focus and reading position survive. At 320 CSS pixels the conversation reflows without horizontal page scrolling.

## Risks

- **A targeted question can look private:** Keep room visibility beside the send action and separate audience from expected responders in the pre-send preview.
- **A polished synthesis can hide gaps:** Keep ledger conflicts, linked `DISSENT` and missing voices visible in the wire even when the inspector is closed.
- **Delegation can multiply cost and delay:** Enforce shared per-turn hop, reply, call, token and elapsed-time ceilings, display remaining limits and explain rejected handoffs clearly.
- **History-boundary or tombstone leaks across secondary indexes:** Enforce `history_visible_from_seq` and expiry deletion identically across FTS5 search, pins, unread counters, snapshots and SSE replay rather than filtering only in the message list or browser.

## Rollout, Observability & Rollback

Exercise synthetic identities in independent browser sessions against the real scheduler and store with external networking blocked. Gate the pilot on contract, replay, isolation, accessibility and responsive browser tests. Gate human room sharing (D001) and bot-to-bot handoffs behind independent runtime feature flags so either capability can be enabled or disabled cleanly. Monitor queue delays, limit stops, cancellation races, expiry purge lag and replay resets using redacted metrics without logging message bodies, drafts, search queries or private content.

On isolation failure, suspend affected access immediately and emit SSE `reset` (`authorization_changed`); on runaway work, disable handoff routing and cancel outstanding runs across affected rooms. Preserve authorized history and verify recovery and isolation tests before re-enabling.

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
- D012: All room REST and SSE contracts are strictly additive under `/api/v1` and `terminalq-sse-v1` without altering frozen `contracts/v1-baseline.json` operations, required fields, enums or `Artifact.oneOf`; validation failures use HTTP 400 (`ValidationProblem`), room conflicts use a closed derived HTTP 409 `RoomConflictProblem` registered in `contracts/validate.py`, and all new schema regexes remain RE2/Rust-`regex` portable.
