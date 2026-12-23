# Project: TerminalQ Standalone — User-Scoped Memory, Services & Privacy

**Depends on PRDs:** terminalq-01-foundation, terminalq-02-rooms, terminalq-03-runtime

## Summary

TerminalQ lets users give specialist bots access to personal knowledge and connected services without surrendering control of either. A user can authorize a risk specialist to inspect a portfolio privately, review its findings, and share a selected conclusion with a room without sharing the underlying account.

This PRD defines identity, authorization, memory, service connections, disclosure, retention and recovery for the new standalone application. The platform owns these guarantees; individual bots cannot override them.

## Problem Statement & Why Now

The original Night Wire design assumed a single reader, a shared portfolio and an implicitly trusted desk. Those assumptions break when bots participate in multiple rooms, exchange findings and retain information between conversations.

Permission to read a portfolio does not imply permission to publish its contents. Remembering a preference does not authorize every future bot to use it. Removing a participant accomplishes little if historical events, cached results or restored backups still expose restricted information.

These boundaries must exist before personal data enters the application. Retrofitting them after conversations and derived artifacts accumulate would make reliable authorization and deletion substantially harder.

## Target Users & Journeys

- **Personal workspace owner:** Connects a read-only portfolio service, inspects requested permissions, grants access to a named bot and later disconnects the account.
- **Room participant:** Requests private analysis, reviews a proposed summary and explicitly chooses whether to publish it to the current room.
- **Returning user:** Opens a memory citation, sees where a preference originated, corrects it and verifies that subsequent answers use the correction.
- **Privacy-conscious user:** Opens a temporary room, discusses a sensitive subject and either lets the room expire or explicitly promotes selected work into persistent storage.
- **Local operator:** Creates an encrypted backup, upgrades the application and restores an earlier snapshot without reactivating revoked access or forgotten information.

## Goals

- Make personal information private by default and sharing an informed, attributable decision.
- Give users inspectable, correctable continuity across authorized conversations.
- Apply equivalent authorization across interactive requests, background execution, retrieval and replay, and reject unauthorized access without exposing protected data.
- Make local data portable and recoverable without restoring deleted content or credentials.

## Non-Goals

- Hosted multi-tenant infrastructure, public federation or enterprise identity administration.
- Trading, money movement, account modification or unrestricted external writes.
- Automatic extraction of persistent personal profiles from conversation history.
- Model training on user content or unrestricted third-party access to memory.
- Migration of legacy plugin storage, credentials or implementation code.

## Success Metrics & KPIs

Release qualification requires every supported authorization and deletion scenario to pass against the real synthetic application. Unauthorized disclosure, unauthorized service execution and resurrection of forgotten content are release-blocking failures.

During the pilot, measure locally:

- Connection completion and recovery rates by service type.
- Authorized recalls with valid, inspectable citations as a proportion of all recalls.
- Correction and forgetting requests completed across every applicable storage surface.
- Revocation propagation time and deletion completion time.
- Backup verification and restoration success rates.

Operational targets and measurement periods require owner approval. Metrics must not collect conversation text, memory contents, holdings or credentials.

## Requirements

- R001: Every protected operation shall resolve an authenticated user principal. Bot actions shall additionally identify the acting bot, initiating user, room and originating execution. Neither loopback access nor a client-supplied user identifier establishes identity.
- R002: The server shall enforce ownership, membership, role and object visibility on REST operations, SSE subscriptions and replay, snapshots, search, exports, artifacts, citations, tool results and memory access. Unauthorized users shall not receive restricted content or identifying previews.
- R003: Each `ServiceBinding` shall record its owner, provider, account reference, granted scopes, expiry, connection status and opaque credential reference. Connecting an account shall grant no bot or room access automatically.
- R004: A credential broker shall keep service credentials in the operating system credential store. Credentials shall never enter application databases, browser bundles, URLs, prompts, transcripts, tool receipts, logs, exports or backups.
- R005: Every service invocation shall require the intersection of the initiating user's authority, room policy, bot grants, binding scopes and applicable approval. Delegation shall never expand those permissions.
- R006: Reading private data and disclosing derived information shall require separate authorization. Private results shall remain owner-visible until the owner approves the exact proposed disclosure, destination and audience. Changed content or audience shall invalidate approval.
- R007: Revocation, disconnection, membership removal and expiry shall invalidate affected grants, pending approvals and cached access immediately. Queued work shall reauthorize before execution; in-flight results shall reauthorize before delivery or persistence.
- R008: The personal Services panel shall support connecting, inspecting, reauthorizing, restricting and disconnecting services. It shall display account identity safely, scopes, status, expiry, permitted bots and rooms, processing destinations and recent sanitized activity.
- R009: Conversation history, saved memory and transient execution context shall be distinct resources. Users shall see the active capture and recall policy before contributing. Persistent memory shall require an explicit save or acceptance of a bot suggestion.
- R010: Memory shall support user-private, user–bot, room-shared and room–bot scopes. Each item shall record owner, subject, scope, visibility, author, origin evidence, capture method, creation and modification timestamps, expiry, confidence, confirmation status, version and supersession relationships.
- R011: Inferred information shall remain distinguishable from user-confirmed information. A bot shall not upgrade an inference to confirmed status or promote private memory into a shared scope without the owner's decision.
- R012: Retrieval shall authorize candidates before ranking and context assembly. Each recall shall record the memory identifier and version, consuming bot, execution, authorization outcome and policy version. Authorized readers shall receive expandable citations; restricted readers shall not receive private labels or details.
- R013: Users shall be able to inspect, exclude, correct, export and forget their memories. Corrections shall supersede earlier versions for future retrieval without silently rewriting historical conclusions.
- R014: Forgetting and retention expiry shall make affected content immediately unavailable for retrieval and initiate tracked removal from primary records, indexes, embeddings, summaries, caches, derived artifacts and replay payloads. The interface shall distinguish saved-memory deletion from deletion of independently retained conversation history.
- R015: Content-free deletion markers shall prevent forgotten records and their derivatives from returning through reindexing, replay, retry, migration or backup restoration. Users shall see outstanding deletion work and applicable backup-retention exceptions.
- R016: Temporary rooms shall display their expiry and survival rules, disable durable memory capture by default and support disabling recall. Promotion shall require confirmation of retained content, audience and retention policy before expiry.
- R017: A local administrative CLI shall support schema migration, consistent encrypted backup, integrity verification and restoration. Restored state shall preserve ownership and reconcile current deletion and revocation records before becoming accessible.
- R018: The application shall bind to loopback by default, validate Host and browser Origin, restrict local file access, redact diagnostics and prevent sensitive response caching. It shall neither load a global environment file nor embed authentication tokens in distributed assets.
- R019: Paid AI services shall be disabled by default. Private context shall remain local unless the owner explicitly authorizes an approved processing destination and the information permitted to leave the device.
- R020: Synthetic mode shall exercise the same identity, policy, retrieval, persistence, deletion and recovery paths as live mode using isolated fictional accounts, deterministic fixtures and no external network access.

## Architecture & Technical Constraints

The standalone repository shall define fresh OpenAPI 3.1 resources for personal services, grants, approvals, memory, exports and deletion status. The earlier Night Wire contract is design provenance, not a compatibility requirement. Generated clients, schema-valid fixtures and authorization tests shall accompany each protected operation.

A centralized policy service shall evaluate object access and disclosure. The tool broker and context assembler shall consume its decisions. Model output is a proposal, never an authorization decision. Short-lived application sessions shall identify users independently of provider credentials. Local browser sessions shall exchange a one-time bootstrap secret from `tq start` for an HttpOnly, SameSite=Strict cookie; long-lived bearer tokens shall not be embedded in browser assets.

SQLite in WAL mode shall provide local persistence with foreign keys, serialized writes, versioned migrations and transactional event publication. Cache keys shall include account, effective authorization context and applicable policy version. Access changes shall invalidate dependent entries. Memory retrieval begins with SQLite FTS5 full-text search; local embeddings are added only if evaluated recall quality warrants another storage surface.

Private notifications shall use authorized delivery rather than client-side filtering. Replay and polling recovery shall recompute visibility against current permissions. Durable events should reference protected resources rather than duplicate sensitive content wherever possible.

Deletion shall follow recorded dependencies between source content and derived representations. A protected deletion and revocation journal, maintained independently of restorable snapshots, shall be reconciled before restored data is served. Credentials remain outside the backup boundary.

Services and Memory controls shall follow Night Wire's contextual inspector, expandable provenance and keyboard-first interaction patterns. Controls shall meet WCAG 2.2 AA, communicate status without relying on color and remain usable in narrow layouts.

## Edge Cases & Failure Modes

- An unavailable credential store leaves affected services unavailable; the application shall not fall back to plaintext storage or another account.
- An expired authorization during a bot handoff blocks the dependent operation without discarding unrelated permitted work.
- A stale approval, conflicting correction or concurrent policy change requires refreshed state rather than silently overwriting the newer decision.
- Interrupted deletion resumes from durable progress. Pending content remains inaccessible while cleanup continues.
- Restoration without a trustworthy current deletion journal fails closed.
- A source removed from an otherwise retained Brief becomes a restricted or deleted reference; the system shall not reconstruct its original contents.

## Acceptance Criteria

- When independently authenticated users request each other's private objects through REST, SSE, replay, search, exports or artifact links, then neither content nor identifying previews are returned.
- When a user connects a service without granting bot access, then the service appears in personal settings but attempted bot invocations are denied.
- When VIGIL privately analyzes an authorized portfolio, then other participants receive neither holdings nor derived findings until the owner approves a specific disclosure.
- When the proposed disclosure or intended audience changes after approval, then publication requires a new decision.
- When an owner revokes access during an active run, then subsequent calls, cached retrieval, late delivery and reconnect replay cannot expose the revoked resource.
- When a user accepts a suggested memory and later corrects it, then future authorized recall cites the corrected version and exposes its origin and supersession history.
- When a user forgets a memory, then it disappears from retrieval immediately, all dependent deletion work is verifiable, and independently retained history is clearly identified.
- When a temporary room expires without promotion, then its content cannot be retrieved or restored; when promotion is confirmed before expiry, then only the approved content survives.
- When an encrypted backup predating deletion and revocation is restored, then integrity checks pass without resurrecting forgotten content, active grants or credentials.
- When synthetic browser journeys run with external traffic blocked, then service management, memory controls, approval races, isolation, deletion and recovery complete using the production policy paths.
- When diagnostics, generated assets, API errors and backup contents are inspected using synthetic credential markers, then no credential values appear.

## Risks

- **Indirect disclosure:** Summaries and citations can reveal private facts. Apply source-derived visibility restrictions until an owner approves disclosure.
- **Misleading deletion promises:** Previously delivered information cannot be recalled from another person's possession. Explain this boundary before sharing and distinguish it from application-managed deletion.
- **Consent fatigue:** Excessive prompts encourage indiscriminate approval. Separate durable, narrowly scoped grants from exceptional disclosure decisions.
- **Recovery complexity:** Restoring obsolete permissions undermines trust. Treat journal reconciliation as a mandatory recovery gate.

## Rollout, Observability & Rollback

Begin with isolated synthetic identities, scripted services and deterministic memory histories. Gate personal-service activation on passing contract, browser, authorization, migration and restore tests. Enable approved live read-only bindings separately from external model processing.

Maintain a local redacted audit trail containing actor, authorizer, resource identifiers, policy version, decision, outcome and correlation identifiers. Monitor denial patterns, invalidated approvals, deletion backlog and recovery failures.

On unauthorized access or deletion regression, disable affected retrieval, disclosure or service capabilities and preserve revocations. Restore a verified compatible snapshot only after reconciliation. Never roll back to a release that cannot enforce current deletion or authorization state.

## Decisions

- D001: Launch supports a single authenticated local owner; multi-principal isolation is modeled and tested from inception.
- D002: Initial retrieval uses SQLite FTS5 full-text search; local embeddings are added only if evaluated recall quality warrants another storage surface.
- D003: Initial service connections: local portfolio, watchlist and market-data connections, all read-only; no trading or order access.
- D004: Retention defaults: messages/artifacts until room deletion; memories until forgotten or corrected; audit metadata 90d; replay records 30d; encrypted backups 14d rolling.
- D005: Temporary rooms last 24h (renewable) with expiry and exceptions shown before creation; purge ≤1h after expiry; excluded from backups; minimal non-content tombstone retained.
- D006: Canonical export format is versioned JSON with an optional human-readable Markdown companion.
- D007: No external or paid processing destinations in v1; the local Anvil router is the only live adapter and paid calls stay disabled.
- D008: Privacy targets during a 2-week pilot: revocation effective ≤1s (blocks the next call), deletion purge ≤1h, restore verified ≤10m.
