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
- Revocation propagation time (`≤1s`, blocking the next call) and deletion completion time (`≤1h`).
- Backup verification and journal-reconciled restoration success rates (`≤10m` verified restore).

Operational targets and measurement periods require owner approval. Metrics must not collect conversation text, memory contents, holdings or credentials.

## Requirements

- R001: Every protected operation shall resolve an authenticated user principal. Bot actions shall additionally identify the acting bot, initiating user, room and originating execution. Neither loopback access nor a client-supplied user identifier establishes identity.
- R002: The server shall enforce ownership, membership, role and object visibility on REST operations, SSE subscriptions and replay, snapshots, search, exports, artifacts, citations, tool results and memory access. Unauthorized users shall not receive restricted content or identifying previews.
- R003: Each `ServiceBinding` shall record its owner, provider, account reference, granted scopes, expiry, connection status and opaque credential reference (`vault_ref` on the wire). Connecting an account shall grant no bot or room access automatically.
- R004: A credential broker shall keep service credentials in the operating system credential store. Credentials shall never enter application databases, browser bundles, URLs, prompts, transcripts, tool receipts, logs, exports or backups.
- R005: Every service invocation shall require the intersection of the initiating user's authority, room policy, bot grants, binding scopes and applicable approval. Delegation shall never expand those permissions.
- R006: Reading private data and disclosing derived information shall require separate authorization. Private results shall remain owner-visible until the owner approves the exact proposed disclosure, destination and audience. Changed content or audience shall invalidate approval.
- R007: Revocation, disconnection, membership removal and expiry shall invalidate affected grants, pending approvals and cached access immediately (`≤1s`, blocking the next call). Queued work shall reauthorize before execution; in-flight results shall reauthorize before delivery or persistence.
- R008: The personal Services panel shall support connecting, inspecting, reauthorizing, restricting and disconnecting services. It shall display account identity safely, scopes, status, expiry, permitted bots and rooms, processing destinations and recent sanitized activity.
- R009: Conversation history, saved memory and transient execution context (`run_local`) shall be distinct resources. Users shall see the active capture and recall policy before contributing. Persistent memory shall require an explicit save or acceptance of a bot suggestion.
- R010: Memory shall support `user_private`, `user_bot`, `room_shared` and `room_bot` scopes. Each item shall record owner, subject, scope, visibility, author, origin evidence, capture method, creation and modification timestamps, expiry, confidence, confirmation status, version and supersession relationships.
- R011: Inferred information shall remain distinguishable from user-confirmed information. A bot shall not upgrade an inference to confirmed status or promote private memory into a shared scope without the owner's decision.
- R012: Retrieval shall authorize candidates before ranking and context assembly. Each recall shall record the memory identifier and version, consuming bot, execution, authorization outcome and policy version. Authorized readers shall receive expandable citations; restricted readers shall not receive private labels or details.
- R013: Users shall be able to inspect, exclude, correct, export and forget their memories. Corrections shall supersede earlier versions for future retrieval without silently rewriting historical conclusions.
- R014: Forgetting and retention expiry shall make affected content immediately unavailable for retrieval and initiate tracked removal from primary records, indexes, embeddings, summaries, caches, derived artifacts and replay payloads (`≤1h` purge target). The interface shall distinguish saved-memory deletion from deletion of independently retained conversation history.
- R015: Content-free deletion markers shall prevent forgotten records and their derivatives from returning through reindexing, replay, retry, migration or backup restoration. Users shall see outstanding deletion work and applicable backup-retention exceptions.
- R016: Temporary rooms shall display their expiry (`24h` renewable) and survival rules before creation, disable durable memory capture by default and support disabling recall. Promotion shall require confirmation of retained content, audience and retention policy before expiry.
- R017: A local administrative CLI shall support schema migration, consistent encrypted backup, integrity verification and restoration (`≤10m` verified restore, 14-day rolling retention). Restored state shall preserve ownership and reconcile current deletion and revocation records before becoming accessible.
- R018: The application shall bind to loopback (`127.0.0.1`) by default, validate Host and browser Origin, restrict local file access (`0700`/`0600`), redact diagnostics and prevent sensitive response caching (`Cache-Control: no-store`). It shall neither load a global environment file nor embed authentication tokens in distributed assets.
- R019: Paid AI services shall be disabled by default. Private context shall remain local unless the owner explicitly authorizes an approved processing destination and the information permitted to leave the device.
- R020: Synthetic mode shall exercise the same identity, policy, retrieval, persistence, deletion and recovery paths as live mode using isolated fictional accounts, deterministic fixtures and no external network access.

## Architecture & Technical Constraints

### Strictly Additive `/api/v1` Contract & Frozen Baseline Compatibility

All REST resources, schemas and SSE events authored by this PRD extend `contracts/openapi.yaml` and `contracts/events.yaml` strictly additively under `/api/v1` and `terminalq-sse-v1` without modifying `contracts/v1-baseline.json`, its pinned `BASELINE_DIGEST`, any existing baseline required field, enum, description, `Artifact.oneOf` branch count, or locked schema (`Problem`, `ProblemFieldError`, `BootstrapRequest`, `Principal`, `Session`). The earlier Night Wire contract is design provenance, not a compatibility requirement.

- **Additive REST endpoints** (every protected operation requires `security: [{cookieAuth: []}]`, inline `2xx` responses with `Cache-Control: $ref '#/components/headers/CacheControlNoStore'`, RFC 9457 error responses for `400`/`401`/`403`/`404`/`500`/`503`, closed object schemas with `additionalProperties: false`, zero `3xx` redirects, zero `default` responses, zero `Set-Cookie` headers, and strictly RE2/Rust-`regex`-portable patterns with no lookaheads):
  - Personal services: `GET /api/v1/me/services` (`servicesList`), `POST /api/v1/me/services` (`serviceConnect`), `GET /api/v1/me/services/{binding_id}` (`serviceGet`), `PATCH /api/v1/me/services/{binding_id}` (`serviceUpdate`), `POST /api/v1/me/services/{binding_id}/revoke` (`serviceRevoke`).
  - Disclosure authorization (distinct from runtime tool-execution approvals under `/api/v1/me/approvals`): `GET /api/v1/me/disclosures` (`disclosuresList`), `POST /api/v1/me/disclosures/{disclosure_id}/decide` (`disclosureDecide`).
  - Scoped memory, suggestions & supersession: `GET /api/v1/memories` (`memoriesList`), `POST /api/v1/memories` (`memoryCreate`), `GET /api/v1/memories/{memory_id}` (`memoryGet`), `PATCH /api/v1/memories/{memory_id}` (`memoryUpdate`), `POST /api/v1/memories/{memory_id}/correct` (`memoryCorrect`), `DELETE /api/v1/memories/{memory_id}` (`memoryForget`), `GET /api/v1/memories/suggestions` (`memorySuggestionsList`), `POST /api/v1/memories/suggestions/{suggestion_id}/decide` (`memorySuggestionDecide`).
  - Exports, deletions & room privacy policy: `POST /api/v1/me/exports` (`privacyExportCreate`), `GET /api/v1/me/deletions` (`deletionsList`), `GET /api/v1/rooms/{room_id}/privacy-policy` (`roomPrivacyPolicyGet`), `PUT /api/v1/rooms/{room_id}/privacy-policy` (`roomPrivacyPolicyUpdate`), plus strictly additive optional privacy-confirmation fields (`retained_content_ids`, `retained_memory_scope`, `audience_scope`, `retention_policy`) extending the `POST /api/v1/rooms/{room_id}/promote` operation owned by `terminalq-02-rooms` without duplicating or redefining that route.
- **Credential-safe schema naming & conflict problems:** To satisfy `contracts/validate.py`'s credential-field scanner (`_is_credential_name`), no OpenAPI schema property, header or parameter may contain `credential`, `secret`, `token`, `password`, `cookie`, `apikey`, `jwt`, `bearer` or `authorization`. `ServiceBinding` exposes the opaque broker reference as `vault_ref` (`vlt_[a-z0-9][a-z0-9_.-]*`) and store availability as `vault_status` (`available` | `unavailable` | `revoked`). Validation errors use HTTP `400` `ValidationProblem` (never `422`). Optimistic-concurrency conflicts (stale revisions, invalidated disclosure approvals, conflicting corrections or policy changes) return HTTP `409` using an additive closed `PrivacyConflictProblem` schema (`code` in `stale_revision`, `approval_invalidated`, `conflicting_idempotency_key`, `policy_changed`) registered in `contracts/validate.py` (`PROBLEM_SCHEMA_SPECS`, `PROBLEM_SAFE_*`, `OPERATION_CONFLICT_VARIANTS`) alongside golden examples (`services.json` covering `ServiceBindingList` and `memories.json` covering `MemoryList`) registered in `EXAMPLE_SCHEMA_MAP`; `DisclosureList`, `PrivacyExport`, `RoomPrivacyPolicy` and `DeletionStatusList` payloads are schema-validated against `contracts/openapi.yaml` in their respective API test suites.
- **Additive optional citation fields on existing schemas:** Add optional `visibility`, `memory_citation` (`$ref '#/components/schemas/MemoryCitation'`) and `redacted_reason` to `EvidenceItem`, and optional `memory_citations` to `Contribution`, leaving frozen enums (`EvidenceItem.source_kind`, `Contribution.kind`) and required arrays untouched.
- **Additive `terminalq-sse-v1` durable events:** Add `service.revoked` (`entity_id_field: binding_id`, `revision_field: revision`), `disclosure.requested` (`entity_id_field: disclosure_id`, `revision_field: revision`), `disclosure.resolved` (`entity_id_field: disclosure_id`, `revision_field: revision`), `memory.updated` (`entity_id_field: memory_id`, `revision_field: revision`) and `deletion.progressed` (`entity_id_field: deletion_id`, `revision_field: revision`) with matching `entity_bindings`, closed `additionalProperties: false` payload schemas, and ID/status metadata only (never private content text or holdings).

### Centralized Policy, Pure-Domain Boundary & Credential Isolation

A centralized `PolicyService` and redacted audit types in `crates/terminalq-domain/src/policy.rs` evaluate principal attribution, ownership, membership, role, visibility, intersectional service authorization (`initiating user ∩ room policy ∩ bot grants ∩ binding scopes ∩ approval`), disclosure checks and local-only processing destinations. `crates/terminalq-domain` remains strictly within its pure-domain dependency allowlist (`serde`, `serde_json`, `chrono`, `thiserror`; zero SQLite, HTTP, crypto or OS keychain crates). Model output is a proposal, never an authorization decision. Short-lived application sessions identify users independently of provider credentials via the HttpOnly, SameSite=Strict `tq_session` cookie (`Path=/api/v1`); long-lived bearer tokens never enter browser assets. Each API feature module (`policy_guard`, `services_disclosure_routes`, `memory_routes`, `privacy_lifecycle_routes`) is explicitly exported from `crates/terminalq-api/src/lib.rs` in serialized waves and mounted together into `crates/terminalq-api/src/server.rs` in `T410`.

The credential broker in `crates/terminalq-runtime` stores live credentials exclusively in the operating system credential store keyed by opaque `vault_ref` handles using native OS keychain CLIs with zero third-party keyring crates and zero `unsafe`: `/usr/bin/security -i` batch stdin mode on macOS Keychain and `secret-tool` (`store`/`lookup`/`clear`) over stdin on Linux Secret Service. Secret values are transmitted strictly on stdin and never placed in `argv`, process environment, SQLite, logs, receipts, exports or backups. Synthetic mode uses an isolated in-process/ephemeral synthetic vault (`synthetic_vault.rs`) with zero OS keychain access and zero outbound networking. If the OS credential store is unavailable or locked, affected services fail closed as `unavailable` without falling back to plaintext files, global environment files (`~/.env`) or another account.

### Persistence, FTS5 Retrieval, Caching, Deletion Journal & Encrypted Backups

SQLite in WAL mode provides local persistence with foreign keys, serialized writes, transactional event publication and a single consolidated additive migration `crates/terminalq-store/migrations/0040_privacy_services_memory.sql` (owned and registered in `crates/terminalq-store/src/migrations.rs`, `startup.rs`, and `lib.rs` by `T404`, leaving foundation/rooms/runtime migrations immutable). Cache keys in `AuthPartitionedCache` include `(account_ref, effective_auth_context_digest, policy_version)`; revocation, disconnection, membership removal and expiry increment policy/revocation epochs via `RevocationBus` to invalidate dependent grants, pending disclosures and cache entries within `≤1s`.

Memory retrieval uses SQLite FTS5 full-text search (D002); local embeddings are added only if evaluated recall quality warrants another storage surface. Candidate memory rows are strictly filtered by `PolicyService` authorization before FTS5 BM25 ranking and context assembly so unauthorized rows neither surface nor distort relevance scores.

Private notifications use per-principal authorized delivery on SSE rather than client-side filtering; replay and polling recovery recompute visibility against current permissions and emit `reset (reason: authorization_changed)` upon revocation. Durable events reference protected resources by identifier rather than duplicating sensitive content.

Deletion follows recorded dependency links between source content and derived representations (primary store, FTS5 index, embeddings if enabled, summaries, caches, derived artifacts, replay payloads). A protected, content-free deletion and revocation journal (`privacy-journal.sqlite3`, mode `0600`, integrity-chained, containing hashed IDs and timestamps with zero user content) lives independently of restorable backups. Encrypted backups (`tq admin backup create|verify|prune`, 14-day rolling retention) exclude temporary rooms and credentials and encrypt archives using the audited pure-Rust `chacha20poly1305` AEAD crate (`XChaCha20Poly1305` with HKDF-SHA256 key derivation, declared in `crates/terminalq-store/Cargo.toml` with `Cargo.lock` updated in the same commit; never custom cryptography). `tq admin restore` verifies archive integrity and reconciles the restored snapshot against the current trusted deletion and revocation journal before exposing state, failing closed if the current journal is absent or untrustworthy.

### Accessible Browser Panels & Night Wire Visual Consistency

Services, Disclosure Approval, Memory Inspector, Citation and Deletion Status controls follow Night Wire's contextual inspector, expandable provenance and keyboard-first interaction patterns (`DESIGN.md`: warm carbon grounds, bone reading text, amber selection/emphasis, blue provenance, labelled red warnings/dissent, green commit actions, `0px` radii, flat hairlines). Components receive typed props and never invoke `fetch` or `EventSource` directly; transport and subscriptions live exclusively in dedicated hooks. `T412` builds props-only Services and Disclosure Approval panels with `usePrivacyServices`; `T413` builds Memory, Citation and Deletion Status panels with `useMemoryControls` and mounts all privacy panels into `apps/web/src/App.tsx`. Controls meet WCAG 2.2 AA, pair every color status with words, preserve focus during live updates, honor `prefers-reduced-motion` and reflow down to 320 CSS pixels.

## Features

### F001: Centralized Policy Service and additive privacy, service and memory contracts

Define strictly additive `/api/v1` REST and `terminalq-sse-v1` contracts with generated browser types, backed by a centralized policy engine enforcing multi-principal isolation, bot attribution, local-only default processing, loopback/redaction hardening and deterministic synthetic execution.

**Requirements:** R001, R002, R018, R019, R020

### F002: ServiceBinding lifecycle and operating-system credential broker

Manage owner-scoped read-only `ServiceBinding` resources with zero automatic grants, isolate credentials in the OS credential store or synthetic vault with fail-closed behavior, and enforce intersectional authorization on every invocation.

**Requirements:** R003, R004, R005

### F003: Separate read-versus-disclosure authorization, immediate revocation and partitioned caching

Separate private reads from explicit content- and audience-bound disclosures, enforce temporary-room privacy and promotion rules, and propagate revocation within `≤1s` across queued runs, in-flight delivery, authorized SSE replay and partitioned caches.

**Requirements:** R006, R007, R016

### F004: Four-scope memory model, explicit consent capture and SQLite FTS5 authorized retrieval

Separate conversation history, four-scope saved memory and transient `run_local` context, require explicit user save or suggestion acceptance without unauthorized inference upgrades or scope promotion, and authorize candidates before SQLite FTS5 ranking with recall auditing and visibility-safe citations.

**Requirements:** R009, R010, R011, R012

### F005: Memory correction, supersession, portable export and content-free deletion journal

Support inspection, exclusion, versioned correction and supersession, canonical versioned JSON plus optional Markdown export, immediate retrieval removal on forget or expiry, tracked cross-surface purge within `≤1h`, and an independent content-free deletion and revocation journal.

**Requirements:** R013, R014, R015

### F006: Encrypted backup, journal-reconciled restore CLI and accessible Services, Disclosure and Memory UI

Provide consistent encrypted backups, integrity verification and fail-closed journal-reconciled restoration outside the credential boundary, plus WCAG 2.2 AA browser panels for personal Services, disclosure approvals, memory controls, citations, deletion progress and temporary-room privacy.

**Requirements:** R008, R017, R018, R020

## Tasks

### T401: Author strictly additive `/api/v1` privacy, service, disclosure and memory contracts

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** contracts/openapi.yaml, contracts/events.yaml, contracts/validate.py, contracts/examples/services.json, contracts/examples/memories.json, apps/web/src/api/schema.d.ts

Extend the versioned OpenAPI 3.1 and `terminalq-sse-v1` contracts strictly additively for services, disclosures, four-scope memory, privacy policies, exports and deletion status (extending `terminalq-02-rooms`'s `POST /api/v1/rooms/{room_id}/promote` with optional privacy-confirmation fields rather than redefining it), register `services.json` (`ServiceBindingList`) and `memories.json` (`MemoryList`) golden examples and `PrivacyConflictProblem` conflict variants in `contracts/validate.py` without touching `contracts/v1-baseline.json`, and regenerate browser types (sequenced after `01-foundation:T106`, `05-qualification:T518`/`T519`, `02-rooms:T201` and `03-runtime:T301`).

**Acceptance criteria:**

- When `contracts/openapi.yaml` and `contracts/events.yaml` are extended with personal service (`/api/v1/me/services*`), disclosure (`/api/v1/me/disclosures*`), memory (`/api/v1/memories*`), export (`/api/v1/me/exports`), deletion (`/api/v1/me/deletions`), room privacy policy (`/api/v1/rooms/{room_id}/privacy-policy`), strictly additive optional promotion-confirmation fields on `terminalq-02-rooms`'s `POST /api/v1/rooms/{room_id}/promote`, optional `EvidenceItem`/`Contribution` citation fields, `PrivacyConflictProblem` (HTTP `409`), and durable events (`service.revoked`, `disclosure.requested`, `disclosure.resolved`, `memory.updated`, `deletion.progressed` with `entity_bindings`), then `contracts/v1-baseline.json` and `BASELINE_DIGEST` remain untouched and zero frozen v1 enums, required lists, or locked schemas are altered.
- When `contracts/validate.py` inspects all new schemas, headers, parameters and golden examples (`services.json`, `memories.json`), then every object schema sets `additionalProperties: false`, every protected route enforces `cookieAuth` and `Cache-Control: no-store`, validation failures use HTTP `400`, all new patterns are RE2/Rust-`regex`-portable without lookaheads, and zero credential-shaped field names appear (using `vault_ref` and `vault_status`).
- When browser types are regenerated into `apps/web/src/api/schema.d.ts`, then contract validation and web typechecking pass with zero drift.

**Verification:**

- `./scripts/validate-contracts` (covers 1, 2, 3)
- `npm --prefix apps/web run typecheck` (covers 3)

### T402: Build centralized Policy Service for principal attribution, object visibility and local-only destinations

**Feature:** F001
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-domain/src/policy.rs, crates/terminalq-domain/src/lib.rs, crates/terminalq-domain/tests/policy_service_tdd.rs, crates/terminalq-api/src/policy_guard.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-api/tests/policy_isolation_tdd.rs

Implement the pure-domain centralized `PolicyService` and redacted local audit record schema in `policy.rs` (exported via `terminalq-domain/src/lib.rs`) alongside the API request-isolation middleware `policy_guard.rs` (exported via `terminalq-api/src/lib.rs`), enforcing authenticated principal and bot attribution, multi-principal isolation, intersectional permission rules, local-only default processing and loopback/Host/Origin/no-store hardening.

**Acceptance criteria:**

- When any protected operation resolves its caller or executes a bot action, then `PolicyService` requires an authenticated principal (never trusting loopback origin or client-supplied user identifiers), records acting bot, initiating user, room and originating execution for bot actions, and rejects cross-principal access across REST, SSE, snapshots, search, exports, artifacts, citations, tool results and memory without returning restricted content or identifying previews.
- When intersectional service authorization or processing destination checks run, then effective authority is computed strictly as `initiating user ∩ room policy ∩ bot grants ∩ binding scopes ∩ approval` without delegation expansion, paid AI services remain disabled by default, any unapproved external or paid destination fails closed while permitting the local Anvil router, and `terminalq-domain` stays strictly inside its pure-domain dependency allowlist.
- When request-safety and diagnostic guards execute, then `policy_guard` enforces loopback Host/Origin checks, `Cache-Control: no-store`, private file-permission checks (`0700`/`0600`), no global `~/.env` loading and redacted audit/diagnostic serialization free of conversation text, holdings or credential markers.

**Verification:**

- `cargo test --locked -p terminalq-domain --test policy_service_tdd` (covers 1, 2, 3)
- `cargo test --locked -p terminalq-api --test policy_isolation_tdd` (covers 1, 2, 3)

### T403: Implement OS credential-store broker and isolated synthetic credential vault

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/credential_broker.rs, crates/terminalq-runtime/src/os_keyring.rs, crates/terminalq-runtime/src/synthetic_vault.rs, crates/terminalq-runtime/src/lib.rs, crates/terminalq-runtime/tests/credential_broker_tdd.rs

Build the runtime `CredentialBroker` (exported via `terminalq-runtime/src/lib.rs`) isolating live service credentials behind opaque `vault_ref` handles using native OS keychain CLIs with zero third-party keyring crates (`/usr/bin/security -i` via stdin on macOS Keychain and `secret-tool` via stdin on Linux Secret Service — never passing secrets on `argv` or env), paired with an isolated synthetic vault for deterministic offline mode.

**Acceptance criteria:**

- When a credential is stored, resolved or deleted through `CredentialBroker`, then live mode invokes the native OS keychain CLI (`security -i` on macOS or `secret-tool` on Linux) passing secret values exclusively on stdin behind an opaque `vault_ref` (`vlt_*`), and synthetic mode uses the isolated synthetic vault with fictional accounts, zero OS keychain access and zero outbound network calls.
- When the OS credential store CLI is missing, locked or returns a non-zero exit status, then `os_keyring` fails closed with `StoreUnavailable` and marks dependent bindings unavailable without falling back to plaintext files, environment files (`~/.env`) or another principal's account.
- When synthetic credential canary markers are exercised through broker APIs, command invocation args, error formatting, debug output and serialized receipts, then no credential value appears in `argv`, errors, logs, URLs, prompts, transcripts or persistence records.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test credential_broker_tdd` (covers 1, 2, 3)

### T404: Install consolidated privacy/services/memory SQLite migration and ServiceBinding store

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/migrations/0040_privacy_services_memory.sql, crates/terminalq-store/src/migrations.rs, crates/terminalq-store/src/startup.rs, crates/terminalq-store/src/service_bindings.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-store/tests/service_bindings_tdd.rs
**Dependencies:** T401, T402, T403

Install the single consolidated additive SQLite WAL migration `0040_privacy_services_memory.sql` (service bindings/grants/activity, disclosure proposals, room privacy policies, 4-scope memories/suggestions, FTS5 virtual table, recall audit, and deletion-tracking tables/triggers), register exact schema validation and updated `STORE_SCHEMA_VERSION` in `migrations.rs`, `startup.rs` and `lib.rs`, and implement `service_bindings.rs` for owner-scoped read-only `ServiceBinding` persistence and intersectional invocation checks.

**Acceptance criteria:**

- When a fresh store or supported prior store upgrades through `0040_privacy_services_memory.sql`, then all privacy, service-binding, disclosure, room-policy, 4-scope memory, FTS5, recall-audit and deletion-tracking tables, indexes and triggers install atomically while preserving existing data and migration checksums; tampered or partial schema objects fail closed in `migrations.rs` and `startup.rs`.
- When a user connects a read-only `portfolio`, `watchlist` or `market_data` service, then `service_bindings` persists owner, provider, safe account reference, granted scopes, expiry, connection status, `vault_ref` and `vault_status` with zero automatic bot or room grants, rejects trading or write scopes, and never persists raw credential values in SQLite.
- When a bot or user requests service invocation or binding mutation, then `service_bindings` enforces `PolicyService` intersectional authorization (`initiating user ∩ room policy ∩ bot grants ∩ binding scopes ∩ approval`), denies ungranted bot invocations and cross-principal reads without identifying previews, and rejects stale `expected_revision` writes.

**Verification:**

- `cargo test --locked -p terminalq-store --test service_bindings_tdd` (covers 1, 2, 3)

### T406: Enforce immediate ≤1s revocation propagation, in-flight reauthorization and auth-partitioned caching

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-runtime/src/auth_cache.rs, crates/terminalq-runtime/src/revocation_bus.rs, crates/terminalq-runtime/src/lib.rs, crates/terminalq-runtime/tests/revocation_cache_tdd.rs
**Dependencies:** T402, T403

Build monotonic policy-epoch revocation broadcasting (`RevocationBus`) and authorization-partitioned caching (`AuthPartitionedCache`, exported via `terminalq-runtime/src/lib.rs`) so revocation, disconnection, membership removal and expiry block subsequent execution and invalidate dependent caches immediately (`≤1s`).

**Acceptance criteria:**

- When an owner revokes a service binding, disconnects an account, removes a room member or a grant expires, then `RevocationBus` advances the affected revocation epoch and invalidates dependent grants, pending disclosures and cached entries within `≤1s` so the very next call is blocked.
- When queued work starts or in-flight work finishes after revocation or expiry, then pre-execution and pre-delivery/pre-persistence reauthorization gates reject revoked access while an expired authorization during a bot handoff blocks only the dependent operation without discarding unrelated permitted work.
- When `AuthPartitionedCache` stores or retrieves entries, then every cache key binds `(account_ref, effective_auth_context_digest, policy_version)` so cross-principal, cross-scope or stale-epoch cache hits are impossible.

**Verification:**

- `cargo test --locked -p terminalq-runtime --test revocation_cache_tdd` (covers 1, 2, 3)

### T407: Model 4-scope Memory domain invariants, explicit consent and scope-promotion guards

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-domain/src/memory.rs, crates/terminalq-domain/src/lib.rs, crates/terminalq-domain/tests/memory_scope_tdd.rs
**Dependencies:** T401, T402

Model distinct conversation history, persistent four-scope memory (`user_private`, `user_bot`, `room_shared`, `room_bot`) and transient `run_local` execution context in `terminalq-domain/src/memory.rs` (exported via `terminalq-domain/src/lib.rs`) with pure-domain consent, confirmation-status and scope-promotion invariants.

**Acceptance criteria:**

- When a persistent `MemoryItem` is constructed, then it enforces stable `memory_id`, `owner_principal_id`, `subject`, `scope` (`user_private` | `user_bot` | `room_shared` | `room_bot`), `visibility`, `author_principal_id`, `origin_evidence_ref`, `capture_method`, `created_at`, `updated_at`, optional `expires_at`, `confidence`, `confirmation_status`, `version`, `revision` and optional `supersedes_memory_id`, keeping conversation history and `run_local` execution context strictly distinct.
- When a bot proposes a fact, then domain rules allow only a pending `MemorySuggestion` ("Remember this?") or an `inferred` item where room capture policy permits; creating a `confirmed` persistent memory requires explicit owner save or owner suggestion acceptance.
- When a bot attempts to upgrade an `inferred` memory to `confirmed` or promote `user_private`/`user_bot` memory into `room_shared`/`room_bot`, then domain validation rejects the transition without explicit owner authorization while keeping `terminalq-domain` strictly within its pure-domain dependency allowlist.

**Verification:**

- `cargo test --locked -p terminalq-domain --test memory_scope_tdd` (covers 1, 2, 3)

### T405: Implement read-vs-disclosure store, temporary-room privacy policies, services/disclosure REST routes and authorized SSE

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/disclosures.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-store/tests/disclosures_tdd.rs, crates/terminalq-api/src/services_disclosure_routes.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-api/tests/services_disclosure_api_tdd.rs
**Dependencies:** T401, T402, T404, T406

Implement durable disclosure proposals and room privacy/promotion confirmation state in `disclosures.rs` (exported via `store/lib.rs`), expose `/api/v1/me/services*`, `/api/v1/me/disclosures*` and `/api/v1/rooms/{room_id}/privacy-policy` plus a privacy-confirmation hook wired into `terminalq-02-rooms`'s `POST /api/v1/rooms/{room_id}/promote` handler (without duplicating that route) and per-principal authorized SSE delivery/replay in `services_disclosure_routes.rs` (exported via `api/lib.rs`), and validate `DisclosureList` and `RoomPrivacyPolicy` responses against `contracts/openapi.yaml`.

**Acceptance criteria:**

- When a specialist bot such as VIGIL privately analyzes an authorized portfolio, then raw holdings and derived findings remain owner-visible only until the owner explicitly approves a `DisclosureProposal` bound to `content_sha256`, `destination_room_id`, `audience_scope`, `policy_version` and `expires_at`; bots attempting self-approval fail with HTTP `403`, and changed content, destination, audience or concurrent policy/revision races invalidate approval and return HTTP `409` `PrivacyConflictProblem`.
- When an owner connects, inspects, restricts, reauthorizes or revokes services via `/api/v1/me/services*`, then read-only/zero-auto-grant/intersectional checks apply, invalid write scopes return HTTP `400`, stale revisions return HTTP `409`, and revocation fires `RevocationBus` (`≤1s`) and emits per-principal authorized SSE notifications and `reset (reason: authorization_changed)` on replay without exposing revoked resources or client-side filtering.
- When a temporary room (`24h` renewable) is configured via `/api/v1/rooms/{room_id}/privacy-policy` or promoted through `terminalq-02-rooms`'s `POST /api/v1/rooms/{room_id}/promote` privacy hook, then expiry and survival rules surface before creation, durable memory capture defaults to disabled with optional recall disablement, expired access is refused, and pre-expiry promotion retains only explicitly confirmed content, audience and retention policy.

**Verification:**

- `cargo test --locked -p terminalq-store --test disclosures_tdd` (covers 1, 3)
- `cargo test --locked -p terminalq-api --test services_disclosure_api_tdd` (covers 1, 2, 3)

### T408: Implement SQLite FTS5 authorized-before-ranking retrieval, recall auditing and memory REST routes

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/memory_store.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-store/tests/memory_retrieval_tdd.rs, crates/terminalq-api/src/memory_routes.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-api/tests/memory_api_tdd.rs
**Dependencies:** T404, T405, T407

Implement 4-scope memory and suggestion persistence plus SQLite FTS5 authorized-before-ranking retrieval and recall auditing in `memory_store.rs` (exported via `store/lib.rs`), and expose `/api/v1/memories*`, `/api/v1/memories/suggestions*` and visibility-safe citation projections in `memory_routes.rs` (exported via `api/lib.rs`).

**Acceptance criteria:**

- When memories and bot `"Remember this?"` suggestions are stored and queried via SQLite FTS5, then database triggers enforce bot non-upgrade and non-promotion invariants, and `PolicyService` filters out excluded, expired, superseded, deleted and unauthorized rows strictly before BM25 ranking and context assembly so unauthorized memories neither surface nor influence rank order.
- When an authorized memory is recalled, then the store atomically records a recall audit entry (`memory_id`, `memory_version`, `consuming_bot_id`, `execution_id`, `authorization_outcome`, `policy_version`, `recalled_at`) and builds expandable `MemoryCitation` objects exposing origin evidence, owner, scope, version and date for authorized readers.
- When a restricted reader requests memory search, citations or a Brief referencing private or removed memories through `/api/v1/memories*` or snapshot projections, then private labels, subjects and excerpts are withheld and rendered as opaque restricted or deleted references without reconstructing removed contents.

**Verification:**

- `cargo test --locked -p terminalq-store --test memory_retrieval_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-api --test memory_api_tdd` (covers 1, 2, 3)

### T412: Build accessible Services and Disclosure Approval browser panels with WCAG 2.2 AA

**Feature:** F006
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/api/servicesPrivacy.ts, apps/web/src/hooks/usePrivacyServices.ts, apps/web/src/components/ServicesPanel.tsx, apps/web/src/components/DisclosureApprovalCard.tsx, apps/web/tests/services-disclosure.test.tsx
**Dependencies:** T401, T405

Build the props-only personal Services management panel and disclosure-approval card with hook-owned transport (`usePrivacyServices`) following Night Wire's editorial design system and WCAG 2.2 AA rules (mounted into `apps/web/src/App.tsx` by `T413`).

**Acceptance criteria:**

- When a user opens `ServicesPanel`, then they can connect, inspect, reauthorize, restrict (scopes, bots, rooms) and disconnect read-only services, seeing safe account identity, scopes, `vault_status` in words, expiry, permitted bots and rooms, local processing destination (`Local Anvil router`) and recent sanitized activity with zero credential values rendered and zero direct `fetch`/`EventSource` calls inside components.
- When a bot proposes disclosing private analysis to a room, then `DisclosureApprovalCard` displays requester, exact proposed summary, destination room, audience, expiry and the non-recallable sharing boundary notice, supports Approve once and Deny, and prompts state refresh on HTTP `409` stale/changed-content conflicts without overwriting newer decisions.
- When keyboard, focus-preservation, reduced-motion, contrast and narrow-viewport (320 CSS px) tests run against `ServicesPanel` and `DisclosureApprovalCard` using typed synthetic fixtures, then WCAG 2.2 AA checks pass without relying on color alone for status.

**Verification:**

- `npm --prefix apps/web test -- tests/services-disclosure.test.tsx` (covers 1, 2, 3)
- `npm --prefix apps/web run typecheck` (covers 1, 2, 3)

### T409: Implement memory correction, supersession lineage and versioned JSON/Markdown export

**Feature:** F005
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-store/src/memory_lifecycle.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-store/tests/memory_export_tdd.rs, crates/terminalq-api/src/privacy_lifecycle_routes.rs, crates/terminalq-api/src/lib.rs, crates/terminalq-api/tests/privacy_export_api_tdd.rs
**Dependencies:** T408

Deliver user inspection, recall exclusion, versioned memory correction with non-destructive supersession history, and canonical versioned JSON plus optional Markdown companion export in `memory_lifecycle.rs` (exported via `store/lib.rs`) and `privacy_lifecycle_routes.rs` (exported via `api/lib.rs`), validating `PrivacyExport` payloads against `contracts/openapi.yaml`.

**Acceptance criteria:**

- When a user corrects an accepted or saved memory via `POST /api/v1/memories/{memory_id}/correct`, then a new version (`version + 1`, `supersedes_memory_id`) becomes active for future FTS5 retrieval and citations while preserving historical conclusions and full origin/supersession lineage; a conflicting concurrent correction fails with HTTP `409` `PrivacyConflictProblem`.
- When a user excludes a memory from future recall via `PATCH /api/v1/memories/{memory_id}`, then retrieval immediately omits it while preserving inspectable audit history until forgotten.
- When an owner requests an export via `POST /api/v1/me/exports`, then the server generates canonical versioned JSON (and optional human-readable Markdown companion) containing only the owner's authorized, non-forgotten memories and lineage, with zero credentials and zero other principals' records.

**Verification:**

- `cargo test --locked -p terminalq-store --test memory_export_tdd` (covers 1, 2, 3)
- `cargo test --locked -p terminalq-api --test privacy_export_api_tdd` (covers 1, 2, 3)

### T410: Implement content-free deletion/revocation journal, tracked ≤1h purge and mount privacy routes in server

**Feature:** F005
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/src/deletion_journal.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-store/tests/deletion_purge_tdd.rs, crates/terminalq-api/src/privacy_lifecycle_routes.rs, crates/terminalq-api/src/server.rs, crates/terminalq-api/tests/deletion_api_tdd.rs
**Dependencies:** T405, T406, T409

Implement immediate forgetting, the independent content-free deletion and revocation journal (`privacy-journal.sqlite3`, mode `0600`) and resumable cross-surface `PurgeWorker` (`≤1h` target) in `deletion_journal.rs` (exported via `store/lib.rs`), add `DELETE /api/v1/memories/{memory_id}` and `GET /api/v1/me/deletions` in `privacy_lifecycle_routes.rs`, and mount all PRD-4 privacy sub-routers and `policy_guard` in `crates/terminalq-api/src/server.rs`.

**Acceptance criteria:**

- When a user forgets a memory via `DELETE /api/v1/memories/{memory_id}` or retention/temporary-room expiry triggers, then the affected content becomes immediately unavailable for retrieval, a content-free integrity-chained tombstone (hashed resource ID and metadata, zero content text) is appended to the independent `privacy-journal.sqlite3` file, and tracked purge work is recorded for primary records, FTS5 indexes, optional embeddings, summaries, caches, derived artifacts and replay payloads (`≤1h` purge target).
- When purge execution is interrupted mid-cleanup and resumed after restart, then pending content stays inaccessible throughout cleanup, `PurgeWorker` completes remaining surfaces from durable progress, removed sources inside retained Briefs render as restricted/deleted references without reconstructing content, and reindexing, replay, retry or migration cannot resurrect tombstoned items or revoked grants.
- When all PRD-4 sub-routers are mounted in `crates/terminalq-api/src/server.rs` and a user inspects `GET /api/v1/me/deletions` (validated against `contracts/openapi.yaml`), then every privacy endpoint enforces `policy_guard` and `cookieAuth`, reports outstanding and completed deletion work across surfaces, distinguishes saved-memory deletion from independently retained conversation history, and surfaces the 14-day encrypted-backup retention exception.

**Verification:**

- `cargo test --locked -p terminalq-store --test deletion_purge_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-api --test deletion_api_tdd` (covers 1, 2, 3)

### T411: Implement encrypted backup (`chacha20poly1305`), integrity verification and journal-reconciled restore CLI

**Feature:** F006
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-store/Cargo.toml, crates/terminalq-store/src/encrypted_backup.rs, crates/terminalq-store/src/lib.rs, crates/terminalq-cli/src/privacy_admin.rs, crates/terminalq-cli/src/main.rs, crates/terminalq-cli/tests/privacy_restore_tdd.rs
**Dependencies:** T403, T410

Add the audited pure-Rust `chacha20poly1305` AEAD dependency to `crates/terminalq-store/Cargo.toml` (updating workspace `Cargo.lock` in the same commit before running `cargo test --locked`), implement consistent encrypted backups, 14-day rolling retention, tamper verification and fail-closed journal-reconciled restore in `encrypted_backup.rs` (exported via `store/lib.rs`), and wire `tq admin migrate|backup|restore` in `privacy_admin.rs` and `crates/terminalq-cli/src/main.rs`.

**Acceptance criteria:**

- When an operator runs `tq admin backup create|verify|prune`, then the snapshot captures consistent SQLite WAL state excluding temporary rooms and OS-stored credentials, encrypts the archive using `chacha20poly1305` AEAD with HKDF-SHA256 key derivation (key material supplied via credential broker or stdin/fd, never CLI `argv` or custom crypto), enforces 14-day rolling retention pruning, contains zero synthetic credential canary markers and rejects any tampered archive during verification.
- When an operator runs `tq admin restore` against an encrypted backup predating memory deletions, temporary-room expiries or service revocations, then restoration validates schema migration compatibility (`tq admin migrate`), preserves ownership and reconciles the restored store against the current independent `privacy-journal.sqlite3` before exposing state so zero forgotten memories, expired temporary rooms, revoked grants or credentials resurrect (completing verified restore within `≤10m`).
- When restoration is attempted without a present, integrity-valid current deletion and revocation journal, then `tq admin restore` fails closed without exposing or activating the un-reconciled snapshot.

**Verification:**

- `cargo test --locked -p terminalq-store --lib encrypted_backup` (covers 1, 2, 3)
- `cargo test --locked -p terminalq-cli --test privacy_restore_tdd` (covers 1, 2, 3)

### T413: Build accessible Memory Inspector, Citation Chip, Deletion Status UI and mount privacy panels in App

**Feature:** F006
**Priority:** high
**Type:** feature
**Likely files:** apps/web/src/api/memoryPrivacy.ts, apps/web/src/hooks/useMemoryControls.ts, apps/web/src/components/MemoryPanel.tsx, apps/web/src/components/DeletionStatusPanel.tsx, apps/web/src/App.tsx, apps/web/tests/memory-controls.test.tsx
**Dependencies:** T401, T408, T409, T410, T412

Build the contextual `MemoryPanel` (also exporting `MemoryCitationChip`), tracked `DeletionStatusPanel` and temporary-room privacy/promotion controls with hook-owned transport (`useMemoryControls`), and mount `ServicesPanel`, `DisclosureApprovalCard`, `MemoryPanel`, `MemoryCitationChip` and `DeletionStatusPanel` into `apps/web/src/App.tsx` following Night Wire's design system and WCAG 2.2 AA.

**Acceptance criteria:**

- When a user opens `MemoryPanel` before or during conversation, then the active capture and recall policy is clearly displayed, conversation history, four-scope saved memory and `run_local` context are visually distinct, bot `"Remember this?"` suggestions distinguish inferred from user-confirmed facts, and the user can explicitly save, accept/dismiss suggestions, inspect supersession lineage, exclude, correct, export (JSON/Markdown) and forget memories with `useMemoryControls` owning all transport.
- When `MemoryCitationChip` renders in a briefing or dispatch, then authorized readers can expand origin evidence, owner, scope, version and date, while restricted readers or removed sources display an opaque `Restricted reference` or `Deleted reference` label with zero private titles or previews.
- When `DeletionStatusPanel` and the mounted privacy panels in `apps/web/src/App.tsx` render tracked deletion progress or temporary-room rules in synthetic mode, then saved-memory deletion is distinguished from independently retained conversation history, per-surface purge status, 14-day backup exceptions, temporary-room `24h` expiry/survival rules and promotion confirmation appear clearly, and WCAG 2.2 AA keyboard, focus-preservation, reduced-motion, non-color status and 320 CSS px reflow checks pass.

**Verification:**

- `npm --prefix apps/web test -- tests/memory-controls.test.tsx` (covers 1, 2, 3)
- `npm --prefix apps/web run typecheck` (covers 1, 2, 3)

## Edge Cases & Failure Modes

- An unavailable credential store leaves affected services unavailable (`vault_status: unavailable`); the application shall not fall back to plaintext storage, global environment files or another account.
- An expired authorization during a bot handoff blocks the dependent operation without discarding unrelated permitted work.
- A stale approval, conflicting correction or concurrent policy change fails with HTTP `409` (`PrivacyConflictProblem`) and requires refreshed state rather than silently overwriting the newer decision.
- A bot attempting to upgrade an `inferred` memory to `confirmed` or promote `user_private`/`user_bot` memory into a shared scope is rejected at both domain and SQLite trigger layers.
- A cache lookup across different accounts, authorization contexts or policy epochs misses cleanly rather than returning stale or cross-principal data.
- Interrupted deletion resumes from durable progress. Pending content remains inaccessible while cleanup continues.
- Restoration without a trustworthy, integrity-valid current deletion and revocation journal fails closed.
- A source removed from an otherwise retained Brief becomes an opaque restricted or deleted reference; the system shall not reconstruct its original contents.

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
- D009: All REST and SSE additions remain strictly additive under `/api/v1` and `terminalq-sse-v1` without altering `contracts/v1-baseline.json`; `ServiceBinding` uses `vault_ref` and `vault_status` to prevent credential-shaped wire field names, validation failures use HTTP `400`, and optimistic-concurrency privacy conflicts use HTTP `409` `PrivacyConflictProblem`.
- D010: The content-free deletion and revocation journal lives in an independent `0600` SQLite file (`privacy-journal.sqlite3`) outside restorable backup archives, encrypted backups use the audited pure-Rust `chacha20poly1305` AEAD crate with HKDF-SHA256 key derivation (`crates/terminalq-store/Cargo.toml` + `Cargo.lock` updated in `T411`), and `tq admin restore` fails closed if a trustworthy current journal is absent.
- D011: Live service credentials are stored exclusively in the OS credential store behind `CredentialBroker` via native OS keychain CLIs with secrets passed strictly over stdin (macOS `/usr/bin/security -i`, Linux `secret-tool`, zero third-party keyring crates), while synthetic mode uses an isolated in-process synthetic vault with zero OS keychain or network access; unavailable stores fail closed with no plaintext or `~/.env` fallback.
