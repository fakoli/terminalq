# Contract Provenance Decisions (`/api/v1`)

This document records how every relevant obligation from the predecessor
contract matrix (`docs/provenance/contracts/contract-matrix.md`) was
**retained**, **revised**, or **retired** when authoring the standalone
room-native `/api/v1` contract (`contracts/openapi.yaml` and
`contracts/events.yaml`) for `prds/terminalq-01-foundation.md`.

## Disposition Definitions

- **Retained:** The obligation carries forward directly into `/api/v1` with the
  same behavioral guarantee.
- **Revised:** The underlying user or safety guarantee carries forward, but the
  resource model, endpoint path, schema shape, or protocol mechanism changed to
  fit the standalone room-native architecture.
- **Retired:** The obligation belonged to the predecessor desk-session,
  mandate-mutation, or plugin architecture and is intentionally excluded from
  the `/api/v1` foundation contract.

## Predecessor Feature Matrix Dispositions (#1–#16)

| # | Predecessor capability & surface | Disposition | `/api/v1` contract counterpart & rationale |
|---|---|---|---|
| 1 | Masthead (`GET /desk`; SSE `session.updated`; process-wide `session_id` `NN-XXX`, `mode`, `active_thread_id`) | **Revised** | Split cleanly across unauthenticated `GET /api/v1/health` (`status: ok \| degraded \| unconfigured`, `mode`, `synthetic`, `startup_stage`, plus optional `instance_id`, `domain_model_version`, `store_configured`, and `synthetic_isolated`), cookie-authenticated `GET /api/v1/mode` (`mode`, `synthetic`), cookie-authenticated `GET /api/v1/diagnostics` (`Health`), `GET /api/v1/session` (authenticated principal and non-secret `session_id`), and `GET /api/v1/preferences` (`last_selected_room_id`). Process-wide `DeskState` and `session.updated` are retired in favor of room-native and per-user state. |
| 2 | Desk roster (`GET /agents`; SSE `agent.status`; fixed 5-agent desk ATLAS/MARA/VIGIL/QUILL/LEDGER) | **Revised** | Modeled as room-scoped `RoomSnapshot.participants[]` with explicit `principal_id`, `kind` (`human` \| `bot`), `role`, `specialty`, and `status`. Removes the hardcoded 5-agent global desk roster so rooms can host arbitrary attributed participants. |
| 3 | Question line + meta (`GET /threads/{id}`; SSE `thread.created`; `convened_ms`, `agent_count`) | **Revised** | Represented by `RoomSnapshot.contributions[]`, `RoomSnapshot.counts`, `RoomSnapshot.filing`, and durable `submission.filing` / `contribution.created` events. Thread-centric convening metrics are replaced by room-scoped filing steps and server-computed counts. |
| 4 | Lede card (`Thread.lede`; SSE `lede.filed`; headline, body, verdict strip, sources) | **Revised** | Separated into structured `BriefingArtifact` (`kind: briefing`) and `VerdictArtifact` (`kind: verdict`) inside `RoomSnapshot.artifacts[]`, notified via `artifact.published`, with `BriefingArtifact.evidence_ids` and `VerdictArtifact.dissent[].evidence_ids` linking to `RoomSnapshot.evidence[]`. |
| 5 | Dissent line in lede (`Thread.lede.dissent`; fixed to `VIGIL`) | **Revised** | Modeled as `VerdictArtifact.dissent[]` entries with attributed `contributor`, `label`, `position`, `rationale`, and `evidence_ids`. Preserves visible, evidence-linked disagreement without hardcoding `VIGIL` as the sole dissenting agent. |
| 6 | Dispatch stack (`Thread.dispatches[]`; SSE `dispatch.filed`; `query`, `dissent`) | **Revised** | Unified into ordered `RoomSnapshot.contributions[]` (`kind`: `message` \| `dispatch` \| `synthesis`) with `stance` (`supports` \| `challenges` \| `neutral`), `evidence_ids`, `linked_contribution_ids`, and `contribution.created` events. |
| 7 | Source chips & provenance ledger (`Thread.ledger`; SSE `ledger.updated`; flagged entries in first three) | **Revised** | First-class `RoomSnapshot.evidence[]` (`source_name`, `source_kind`, `locator`, `excerpt`, `observation_time`, `retrieved_at`) paired with `LedgerArtifact` (`kind: ledger`) in `RoomSnapshot.artifacts[]`. Preserves inspectable provenance while replacing the positional "first three entries" layout rule with structured fields. |
| 8 | Scenario chips (`GET /starters`; 3 fixed demo starters) | **Revised** | Scripted starter prompts remain part of the synthetic Night Wire experience and are submitted through `POST /api/v1/rooms/{room_id}/submissions`; the standalone `GET /starters` endpoint is retired from `/api/v1`. |
| 9 | Ask bar (`POST /threads` `201` + `Location`; `Idempotency-Key`; `starter_id`) | **Revised** | Replaced by `POST /api/v1/rooms/{room_id}/submissions` returning `200` `SubmissionResult` with mandatory principal-scoped `idempotency_key`, optional `expected_revision`, `409` conflict protection, and honest `unsupported` `scope_explanation` for out-of-scope synthetic prompts. |
| 10 | Mandate panel (`GET /mandate`, `PATCH /mandate`; SSE `mandate.updated`; live cap re-briefing) | **Revised** | Night Wire displays server-provided `MandateArtifact` (`kind: mandate`, `risk_band`, `cap`, `targets`) inside `RoomSnapshot.artifacts[]`. Interactive `PATCH /mandate` and mandate-driven re-analysis are **retired** from foundation `/api/v1` per PRD Non-Goals. |
| 11 | Book table (`GET /portfolio`; holdings, cap status, target mix) | **Revised** | Represented as `BookArtifact` (`kind: book`) inside `RoomSnapshot.artifacts[]` with server-computed `positions[]`, `totals`, and `warnings[]`. Standalone `GET /portfolio` is retired so financial panels stay scoped to the Night Wire room profile. |
| 12 | Agent filter (client-side filter over dispatches + `focus_agent` on create) | **Retained** | Roster filtering remains a pure client-side presentation filter over `RoomSnapshot.contributions[]` (`R014`). The optional `focus_agent` creation parameter is retired from `SubmissionRequest` in `/api/v1`. |
| 13 | Re-brief animation / status (`thread.status` `re_briefing` → `ready`, `Thread.revision`) | **Revised** | Replaced by room-scoped `submission.filing` step progression, `contribution.created`, `artifact.published`, monotonic `room_seq`, and `RoomSnapshot.revision`. Mandate re-briefing transitions are retired. |
| 14 | SSE connection, reconnect, fallback polling (`GET /events`, `Last-Event-ID`, `: ping`, `stream.reset`) | **Revised** | Scoped to `GET /api/v1/rooms/{room_id}/events` (`terminalq-sse-v1`). Retains monotonic `id`, `Last-Event-ID` replay, `<= 15s` heartbeats, and snapshot reset, while standardizing structured `heartbeat` and `reset` frames (with `snapshot_url` and 4 explicit reasons) and polling fallback to `roomSnapshotGet`. |
| 15 | Error handling in every panel (`Problem`, `application/problem+json`, fixed `code`, safe `detail`) | **Revised** | RFC 9457 `application/problem+json` with stable `code` and safe `detail` is retained across all endpoints. Validation status is revised from `422` to `400` (`ValidationProblem`), and every HTTP error status binds to a closed problem schema that forbids echoing sensitive input. |
| 16 | Synthetic vs live mode (`GET /health`, `GET /desk`; zero-network deterministic synthetic; live degraded state) | **Retained** | Carried forward in unauthenticated `GET /api/v1/health` (`status: ok \| degraded \| unconfigured`, `mode`, `synthetic`, `live_configured`, `startup_stage`, `remediation`, optional `instance_id`, `domain_model_version`, `store_configured`, `synthetic_isolated`, and `live_providers` in live mode), cookie-authenticated `GET /api/v1/mode` and `GET /api/v1/diagnostics`, and `RoomSnapshot.mode` / `synthetic`, with strict store/cache isolation and no synthetic fallback in live mode. |

## Predecessor Backend Obligations — MUST (#1–#10)

| # | Predecessor MUST obligation | Disposition | `/api/v1` decision & enforcement |
|---|---|---|---|
| 1 | Contract conformance validated in CI | **Retained** | Enforced in `.github/workflows/ci.yml` via `./scripts/validate-contracts` (OpenAPI 3.1, `contracts/events.yaml`, golden REST fixtures, golden SSE transcript, and frozen `contracts/v1-baseline.json`), `./scripts/check-contract-compat`, `./scripts/check-traceability`, `./scripts/verify-design-provenance`, `./scripts/test-contract-tools`, and generated browser type-drift verification (`npm --prefix apps/web run check:types`). |
| 2 | One source of derived truth (no UI domain arithmetic) | **Retained** | Every count, status, financial value, cap status, verdict, summary, warning, and evidence item is server-computed in `RoomSnapshot` and rendered verbatim (`R014`). |
| 3 | Async convening (`POST /threads` `201`, async filing, revision-ordered events) | **Revised** | `POST /api/v1/rooms/{room_id}/submissions` returns `200` `SubmissionResult`; every durable mutation commits state, revision, and room-scoped events atomically, exposing only committed events and reconciling interrupted work on restart (`R009`). |
| 4 | Mandate re-brief (`PATCH /mandate` re-briefs active thread) | **Retired** | Excluded by PRD Non-Goals ("Implementing financial ingestion, investment calculations, mandate-driven re-analysis or trading"). `MandateArtifact` is read-only in foundation `/api/v1`. |
| 5 | Deterministic synthetic mode (zero network, reproducible fixtures) | **Retained** | Synthetic mode requires no credentials, makes zero external requests, exercises real authorization and SQLite persistence, and reproduces identical snapshots and ordered events (`R004`). |
| 6 | Provenance (sources on every dispatch/lede, ledger, linked dissent) | **Revised** | Generalized to `RoomSnapshot.evidence[]`, `LedgerArtifact`, and `VerdictArtifact.dissent[]` linked by stable IDs (`evidence_ids`, `linked_contribution_ids`); removes hardcoded "first three ledger entries" and "VIGIL-only dissent" constraints. |
| 7 | Errors (RFC 9457 `application/problem+json`, field errors, 404/409) | **Revised** | Retains RFC 9457 `application/problem+json`, `404` (`NotFoundProblem`), and `409` (`SubmissionConflictProblem`, `StaleRevisionConflictProblem`). Revises validation errors from `422` to `400` (`ValidationProblem`) and adds strict status-to-code schema contracts plus non-echoing guarantees (`R011`). |
| 8 | SSE (<= 15s heartbeat, monotonic ids, >= 24h / 10,000 events replay, reset) | **Revised** | Retains `<= 15s` heartbeat, monotonic `id`, `Last-Event-ID` replay, and `>= 24h` / `10,000` event retention. Revises stream to room-scoped `/api/v1/rooms/{room_id}/events` (no global stream or `thread_id` query filter), structured `heartbeat` / `reset` control frames, and explicit bounded subscriber queue (`64`) with non-blocking writers (`R010`). |
| 9 | Privacy & local binding (`127.0.0.1:8787`, no secrets in logs/URLs, `Authorization: Bearer`) | **Revised** | Retains loopback-only binding (default `127.0.0.1:7313`, or `0` for an ephemeral loopback port) and zero secrets/holdings/chat text in logs, URLs, or bundles. Browser sign-in uses the `tq_session` cookie scoped to `/api/v1`. Launcher workspaces exchange a one-time handoff. Workspaces enrolled with `tq setup --accounts` accept native sign-in only. Both validate the host and origin, and require a Secure cookie for the approved HTTPS origin. See decisions 5 and 7 below. |
| 10 | Response hygiene (`Cache-Control: no-store`, `X-Content-Type-Options: nosniff`, UTF-8 JSON, UTC `Z`) | **Retained** | Runtime request-safety middleware (`enforce_request_safety` / `apply_no_store_headers` in `crates/terminalq-api/src/policy_guard.rs`) emits both `Cache-Control: no-store` and `X-Content-Type-Options: nosniff` on every `/api/v1` response (including error responses), alongside UTF-8 JSON and RFC 3339 UTC `Z` timestamps. In `contracts/openapi.yaml`, `Cache-Control: no-store` is required on every `/api/v1` response (`components/headers/CacheControlNoStore`) and `X-Content-Type-Options: nosniff` is declared via `components/headers/XContentTypeOptions` (`required: false` to stay strictly additive against `contracts/v1-baseline.json`). |

## Predecessor Backend Obligations — SHOULD (#1–#5)

| # | Predecessor SHOULD obligation | Disposition | `/api/v1` decision & rationale |
|---|---|---|---|
| 1 | `Idempotency-Key` on `POST /threads` (10-min window) and optional on `PATCH /mandate` | **Revised** | Promoted to a required, principal-scoped `idempotency_key` field on `POST /api/v1/rooms/{room_id}/submissions` backed by durable SQLite idempotency records (`R008`, `R009`, `409 conflicting_idempotency_key`). `PATCH /mandate` is retired. |
| 2 | Cursor pagination on `GET /threads` (newest-first) | **Retired** | Replaced by room discovery (`GET /api/v1/rooms`) and authoritative per-room snapshots (`GET /api/v1/rooms/{room_id}/snapshot`). |
| 3 | Structured logs with request id + thread id | **Revised** | Replaced by redacted local diagnostics across `tq diagnose` (probing unauthenticated `GET /api/v1/health` plus local disk state), cookie-authenticated `GET /api/v1/diagnostics` (`401 UnauthorizedProblem` when unauthenticated), and structured runtime logs carrying `request_id`, `room_id`, startup stage, schema version, event lag, and reset outcomes while excluding private content, holdings, and credentials. |
| 4 | Live provider failures degrade gracefully into partial thread state | **Revised** | Unconfigured or unavailable live dependencies surface cleanly via unauthenticated `GET /api/v1/health` (`status: ok \| degraded \| unconfigured`, `remediation[]`, and optional `live_providers[]` omitted in synthetic mode) and RFC 9457 `UnavailableProblem` (`503`) without touching the synthetic store. |
| 5 | Serve OpenAPI at `/api/v1/openapi.json` and Swagger UI at `/api/v1/docs` in dev builds | **Retired** | `contracts/openapi.yaml` and `contracts/events.yaml` are the checked-in, CI-validated source of truth enforced by `./scripts/validate-contracts` and `npm --prefix apps/web run check:types` in `.github/workflows/ci.yml`; runtime Swagger UI endpoints are not part of the local-first `/api/v1` surface. |

## New `/api/v1` Room-Native Obligations

The standalone foundation introduces three contract obligations that did not
exist in the predecessor matrix:

1. **Per-user navigation state (`GET` / `PUT /api/v1/preferences`):** Replaces
   the process-wide active thread with principal-owned `last_selected_room_id`,
   explicit `available` / `unavailable` / `none` status, and conditional
   `expected_revision` updates (`R007`, `R009`).
2. **Multi-principal room ownership & authorization (`R006`):** Every room,
   snapshot, submission, preference, and SSE subscription is authorized against
   the authenticated principal from day one, failing closed (`401`/`403`/`404`)
   without leaking private data (`D004`).
3. **Additive-only v1 compatibility baseline (`contracts/v1-baseline.json`):**
   Breaking schema, event, authorization, or behavioral changes are rejected by
   `./scripts/validate-contracts` unless a new major interface version
   (`/api/v2`) is declared (`R016`).

## Night Wire v2 Chat-Room & Collapsed-Thread Alignment (Additive `/api/v1`)

1. **Canonical room chat & Slack-style collapsed threads (`D-C1`, `D-C2`):**
   `POST /api/v1/rooms/{room_id}/messages` and `/messages/preview` remain the
   canonical chat endpoints under `/api/v1` with zero breaking changes to
   `v1-baseline.json`. Additive optional fields model collapsed `@desk`
   specialist threads (`CollapsedThreadSummary`, `ThreadParticipantMark`,
   `Contribution.in_collapsed_thread`, `RoomTurn.wall_time_ms`,
   `RoomTurn.convened_display`, `RoomTurn.thread_summary`), unknown-handle
   pre-send warnings (`RoomMessagePreviewResult.unknown_mentions`,
   `convened_via_desk`), inline Brief cards (`linked_briefing_artifact_id`,
   `BriefingArtifact.{mandate,verdict}_artifact_id`, `trigger_contribution_id`),
   channel-header pinned Brief jump pills (`RoomPin.summary_pill`), and
   editable-first shared-room starters (`StarterPrompt.action_mode`).
2. **Row-aligned mandate re-brief delta (`RebriefComparisonSummary`):**
   Optional `comparison` on `MandateUpdateResult` and `RoomRebriefResult` (and
   `rebrief_comparisons` on `RoomSnapshot`) carries server-computed `v(N-1) → vN`
   delta rows without mutating or deleting prior briefings.
3. **Approval auto-resumption to main chat (`D-C3`):**
   Optional `resumed_turn_id`, `resumed_run_id`, and `published_contribution_id`
   on `ApprovalDecisionResult` and `approval.resolved` / `disclosure.resolved`
   events guarantee that approving an inline action card atomically records the
   grant, resumes the blocked run, and publishes the follow-up contribution in
   the main chat stream.
4. **Operational readiness, diagnostics auth, CLI alignment & security headers (`TQ-122`, `PRD-08 D002/D003`):**

   - `GET /api/v1/health` (`healthGet`) is unauthenticated (`security: []`),
     returns no private content, and standardizes `Health.status` strictly on
     `ok | degraded | unconfigured` (keeping `startup_stage: ready` strictly for
     `Health.startup_stage` and HTML shell injection). Alongside the required
     baseline fields (`status`, `mode`, `app_version`, `schema_version`,
     `startup_stage`, `synthetic`, `live_configured`, `remediation`,
     `generated_at`), `Health` includes additive optional `instance_id`,
     `domain_model_version`, `store_configured`, `synthetic_isolated`, and
     (in live mode only) `live_providers`.
   - `GET /api/v1/diagnostics` (`diagnosticsGet`, returning `Health`) and
     `GET /api/v1/mode` (`modeGet`, returning `ModeStatus`: `mode`, `synthetic`)
     are strictly cookie-authenticated (`tq_session`) and fail closed with HTTP
     `401 UnauthorizedProblem` (`application/problem+json`) when unauthenticated.
   - `tq diagnose [--home PATH] [--mode synthetic|live] [--port N]` evaluates
     local filesystem metadata and `127.0.0.1:<port>` bind availability; when a
     running instance owns the port, it probes unauthenticated
     `GET /api/v1/health` to confirm `status == "ok"`, matching `mode`, and
     matching `instance_id` without requiring session credentials.
   - `terminalq-api` middleware (`enforce_request_safety` /
     `apply_no_store_headers`) emits both `Cache-Control: no-store` and
     `X-Content-Type-Options: nosniff` on every `/api/v1` response.
5. **Opt-in remote HTTPS origin handoff (`tq start --allowed-origin`):**
   `tq start [--home PATH] [--mode synthetic|live] [--port N] [--allowed-origin HTTPS_ORIGIN]`
   (or `TERMINALQ_ALLOWED_ORIGIN`) permits one explicit TLS-terminating
   reverse-proxy origin alongside loopback `127.0.0.1` — for example:

   ```bash
   tq start --allowed-origin https://desk.example.test:7313
   ```

   - `--allowed-origin` is accepted only on `tq start` (never `tq setup` or
     `tq diagnose`) and accepts a single canonical `https://<hostname>[:port]`
     origin (canonicalizing `:443` away and rejecting non-HTTPS schemes, paths,
     queries, fragments, credentials, wildcards, raw IP literals, or loopback
     hostnames).
   - The HTTP listener stays on `127.0.0.1`. In launcher mode, instead of
     launching a local browser with the 60-second local handoff file, `tq start`
     writes a private `0600` one-time remote bootstrap handoff file under the
     runtime directory with a 10-minute (`600s`) TTL
     (`REMOTE_BOOTSTRAP_LIFETIME`).
   - An enrolled workspace skips the handoff file and the browser launch.
     Use the configured origin to sign in with a workspace account.
   - In launcher mode, `POST /api/v1/session/bootstrap` exchanges that one-time secret for a
     `tq_session` cookie carrying `HttpOnly; Secure; SameSite=Strict; Path=/api/v1`
     when the request `Origin` matches the configured HTTPS `--allowed-origin`
     (versus `HttpOnly; SameSite=Strict; Path=/api/v1` for loopback
     `http://127.0.0.1` handoffs).
6. **Portfolio FX normalization provenance (`PRD-09 D004`):**
   `PortfolioCurrency` covers either a portfolio base currency or an individual
   holding currency, and `PortfolioImportedHolding` adds four optional
   nullable fields (`source_currency`, `source_market_value`, `fx_rate_applied`,
   `fx_as_of`) so mixed-currency books normalize deterministically into the base
   currency while preserving full original-value provenance.

7. **Workspace sign-in and shared rooms ([PRD 11](../prds/terminalq-11-native-accounts.md)).**
   Enrollment belongs to one home and mode. A temporary password must be
   replaced before a session starts. Signing out ends that browser session.
   A password change, administrative reset or disable ends all sessions for
   that person. A room invitation proposes a role and a history boundary.
   Acceptance is tied to that invitation. A new grant cannot silently widen
   consent. The owner manages accounts. The member API allows sessions, invitations,
   joined rooms, rosters and authorized messages. A read-only participant
   cannot post. Member clients refresh this view without an owner event stream.
   Password and passkey sign-in establish the same native session. Accept a
   passkey only for the configured HTTPS site or, without one, the current
   localhost listener. Bind registration to the person and session. Keep
   passkey records and addresses in the private account directory.
   [Account email](account-access.md) uses codes entered in the app.
   Recovery ends sessions without issuing a cookie. A room email is a
   notification for a pending human invitation. Resending it cannot grant
   membership, refresh expiry or change history.
8. **Discovery and bot controls.** The list stream signals a change to the
   authorized room list. Refetch it without selecting a new room. A bot's
   room availability, saved configuration and effective tools are separate
   values. Catalog changes persist independently of unsaved bot edits.
   The [matrix](../contracts/contract-matrix.md) covers catalog writes, MCP
   discovery, bot settings and manual heartbeat checks. A disabled connector
   or failed discovery is not proof of an empty tool list.
9. **Market data.** The owner's live chart is a private request. Bot quotes
   and price history require their own grants. A history answer belongs to
   the room. Compare dated closes over available sessions and retain provider
   labels, omissions and the possibility of an incomplete final session.
   The server supplies the figures. The chart renders those values.
