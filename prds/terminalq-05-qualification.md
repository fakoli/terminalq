# Project: TerminalQ Standalone — Deterministic Qualification, Contracts & Release

## Summary

TerminalQ must demonstrate that a room works before anyone connects a real model, authorizes a personal service or entrusts it with private information. Qualification applies to every increment of PRDs 1–4, beginning with the standalone foundation. A deterministic synthetic environment will exercise the actual application, from browser interaction through authorization, scheduling, persistence and event delivery.

Every shipping capability will have a traceable contract, reproducible scenario and executable acceptance evidence. Live capabilities require separate, explicitly authorized verification. A successful synthetic demonstration establishes application correctness, not provider availability or model quality.

## Problem Statement & Why Now

The Night Wire design established useful foundations for contract-first development, but its proposed synthetic backend could serve fixtures without SQLite. A convincing demonstration could therefore pass while migrations, transactional writes, authorization, replay and restart recovery remained unproven.

The standalone application introduces persistent rooms, interacting bots, personal memory and delegated service access. A duplicate message can trigger duplicate work. A revoked grant can leave an outstanding request. A reconnect can disclose information that a participant may no longer see.

These guarantees must be tested as the application takes shape. Adding qualification after the room runtime and service integrations are complete would make failures harder to reproduce and architectural mistakes more expensive to correct.

## Target Users & Journeys

- **Application developer:** Changes a room interaction, updates its contract and fixtures, and reproduces the complete journey locally without credentials or external services.
- **Product and design reviewer:** Opens a named synthetic room, observes collaborating bots, inspects dissent and evidence, and compares the result across supported layouts and accessibility modes.
- **Release owner:** Identifies which requirements a candidate satisfies, examines failures and recovery evidence, and distinguishes verified live capabilities from synthetic demonstrations.
- **Room owner:** Reopens an interrupted conversation knowing that committed work survives, revoked permissions remain effective and retries do not silently repeat actions.

## Goals

- Make every increment independently reproducible from a clean checkout of the new repository.
- Prove integration across application boundaries rather than merely verifying isolated components.
- Detect and report contract drift, privacy regressions, duplicate effects and data loss before release.
- Establish explicit, reproducible evidence for browser usability and live capability claims.

## Non-Goals

- Preserving the former plugin implementation, API compatibility, test suite or storage format.
- Replacing product-specific authorization, orchestration or financial policy decisions with fixture behavior.
- Establishing model intelligence, investment performance or provider reliability through synthetic tests.
- Qualifying hosted deployment or desktop packaging before those distribution targets enter scope.

## Success Metrics & KPIs

Evaluate each release candidate against its declared scope:

- **Traceability:** Every shipping requirement and acceptance criterion has an executable verification reference and recorded result.
- **Reproducibility:** Repeated executions of the same pinned scenario produce identical canonical durable outcomes.
- **Isolation:** No unauthorized disclosures, external network requests or real credential accesses occur during synthetic qualification.
- **Recovery:** No committed messages disappear and no previously completed irreversible effects repeat during recovery scenarios.
- **Release integrity:** Every required gate passes against the identified candidate; missing or skipped required evidence prevents promotion.

Record test duration, intermittent failures, command acknowledgement latency, event delivery latency and recovery duration by build. Establish performance thresholds after measuring representative environments.

## Requirements

- R001: Every interface change shall begin with the room-native OpenAPI 3.1 and SSE specifications, followed by validated examples, contract matrix updates, regenerated client types and implementation.
- R002: Version 1 shall accept only backward-compatible additions. Breaking schema, event, authorization or behavioral changes shall require a new major interface version.
- R003: CI shall reject invalid specifications, unvalidated examples, incompatible changes, backend schema divergence and generated client types that differ from regeneration.
- R004: Every shipping requirement shall map to its owning PRD, acceptance criterion, contract operation, event or documented local invariant, fixture scenario and executable test. CI shall reject missing or unresolved references.
- R005: Synthetic mode shall exercise production application code for database access, migrations, authentication, authorization, scheduling, tool brokerage, event persistence, REST and SSE delivery.
- R006: Synthetic qualification shall use isolated demo storage, synthetic principals, scripted external adapters, controlled time, deterministic identifiers and reproducible execution ordering. External networking and real credential access shall be blocked.
- R007: Each scenario shall declare initial state, inputs, execution controls, expected observable transitions and final durable state. Repeated clean executions shall match independently reviewed expectations.
- R008: Contract and property tests shall exercise valid and invalid requests, response headers, RFC 9457 problems, state transitions, domain invariants and complete SSE framing and payloads.
- R009: Concurrency tests shall verify atomic state changes, actor-scoped idempotency, conflicting submissions, competing revisions, bounded handoffs, cancellation and rejection of late results.
- R010: Isolation tests shall exercise independent authenticated principals, rooms and bot identities across reads, writes, context assembly, memory retrieval, service invocation, publication, caching and event replay.
- R011: Recovery tests shall establish convergence between authorized snapshots, replayed events and polling after disconnection, duplicate delivery, missing events, retention expiry and process interruption.
- R012: Every supported database upgrade and backup restoration path shall preserve committed application state, ownership, authorization and sufficient execution history to prevent unsafe retries.
- R013: UI components shall render from typed fixture-backed props. Hooks shall own transport and subscriptions. Optional development mocks shall not participate in end-to-end qualification.
- R014: Playwright shall exercise the built browser application against the real synthetic backend, including successful, empty, loading, degraded, failed and recovery journeys.
- R015: Browser qualification shall include keyboard operation, visible focus, reduced motion, contrast, axe checks, manual screen-reader review, responsive visual review at 1440, 960 and 390 CSS pixels, and reflow at 320 CSS pixels.
- R016: Live verification shall require explicit authorization for the selected capability, destination, data scope and any cost. Default development and CI execution shall neither contact live providers nor incur charges.
- R017: Each release candidate shall produce a reviewable evidence manifest identifying the build, configuration, contract and fixture revisions, environments, executed checks, results, artifacts and unverified capabilities.
- R018: Promotion shall be blocked by any failed, missing or skipped required acceptance check. A limitation note, retry without diagnosis or successful unrelated test shall not substitute for passing evidence.

## Architecture & Technical Constraints

The new repository owns freshly authored contracts, fixtures, implementations and migrations. Night Wire materials provide design provenance, not executable dependencies. Record which inherited obligations are retained, revised or retired. Qualification scope is the local-first browser application served on 127.0.0.1; native GPUI parity is deferred and is not an initial release gate.

Maintain the canonical OpenAPI document, machine-readable SSE event definitions, golden examples and traceability matrix together under `contracts/`. Validate event names, identifiers, ordering, payload schemas, heartbeat framing and reset behavior independently of ordinary JSON response validation.

Synthetic mode substitutes external model and service adapters, not application decisions. Use a migrated, file-backed SQLite demo database isolated from live storage. Inject clock and identifier sources and control when scheduled work becomes runnable or completes. The real scheduler still evaluates routing, budgets, leases, approvals and cancellation. Permit only the local communication required by the application and test harness.

Compare canonical API snapshots, durable events and recorded adapter invocations rather than raw database file bytes. Preserve meaningful identifiers, timestamps, ordering and causation. Supplement scripted schedules with reproducible concurrency and state-machine tests.

The executable scenario matrix shall include:

| Scenario family | Required evidence |
|---|---|
| Rooms and membership | Create, invite, join, expire, remove, switch and reopen; enforce history visibility. |
| Bot collaboration | Direct and parallel replies, attributed challenges, follow-ups, handoff limits and recursive delegation rejection. |
| Tools and approvals | Grant, approve once, deny, expire, change arguments and race concurrent decisions. |
| Memory | Authorized recall, restricted visibility, correction, forgetting and removal from retrieval indexes and caches. |
| Personal services | Scoped access, separate publication permission, revocation during execution and account isolation. |
| Failure and cancellation | Unavailable bot, malformed output, tool timeout, interrupted approval, partial outcome and late completion. |
| Submission and concurrency | Duplicate submission, conflicting idempotency key, stale revision and simultaneous rooms. |
| Event delivery | Disconnect, duplicate, replay, gap, retention reset, snapshot recovery and polling fallback. |
| Persistence | Fresh migration, supported upgrade, interrupted write, restart, backup verification and restore. |
| Night Wire | AAPL earnings, portfolio drift and NVDA scenarios across supported risk bands; missing data, sourced dissent, cap eligibility, rounding and versioned re-briefs. |

Use schema-driven property testing such as Schemathesis for REST and dedicated streaming tests for SSE. Browser gates must exercise authenticated transport without MSW, intercepted success responses or a parallel mock business engine.

## Edge Cases & Failure Modes

- A committed command loses its response: retrying with the same identity, key and input returns the original outcome without another execution. Different input produces a conflict.
- Membership changes during reconnection: replay evaluates current authorization; a stale cursor cannot restore withdrawn visibility.
- A snapshot races incoming events: its watermark permits subsequent events to apply without loss, duplication or regression.
- A process stops after an external operation begins: uncertain outcomes require reconciliation rather than automatic repetition.
- A fixture and domain rule disagree: qualification fails until the owning product requirement is resolved and the expected result independently reviewed.
- A synthetic adapter lacks a requested response: the scenario fails explicitly rather than falling through to a live integration.

## Acceptance Criteria

- When a developer starts from a clean checkout without provider credentials, then the synthetic application launches, migrates its isolated database and completes the scripted room journey with outbound networking blocked.
- When the same pinned scenario runs repeatedly from fresh state, then its canonical snapshots, durable event sequences and adapter invocation records match.
- When a contract change introduces an incompatible field, invalid event example, stale generated type or missing traceability link, then CI rejects the candidate and identifies the discrepancy.
- When invited bots collaborate and attempt an excessive handoff, then the transcript preserves attribution and causation while the scheduler enforces the configured bound.
- When a service request is denied, expires or loses authorization before execution, then no prohibited invocation occurs and the user sees the recorded outcome.
- When a user forgets saved memory or removes a participant, then subsequent retrieval, context assembly and replay respect the revised permissions and retention rules.
- When identical submissions race or a client retries after losing acknowledgement, then only the intended work executes and conflicting input is rejected.
- When SSE delivery is interrupted or its replay window expires, then the browser converges on authorized server state without duplicate visible messages or actions.
- When the application restarts or a verified backup is restored through a supported migration, then committed history remains inspectable and uncertain effects are not blindly repeated.
- When reviewers complete the browser journeys across required widths and accessibility modes, then controls remain reachable, updates preserve focus, dissent and provenance remain identifiable, and required automated and manual checks pass.
- When live verification has not been authorized or completed, then no live call occurs and the release evidence makes no claim that the capability was verified.
- When any required acceptance check fails, then the candidate cannot be promoted.

## Risks

- **Fixtures reproduce implementation mistakes.** Review expected outcomes against product rules and independent invariants, not generated responses alone.
- **Deterministic scheduling hides races.** Exercise alternate completion orders and competing writers alongside canonical scenarios.
- **Visual baselines conceal regressions.** Require reviewed baseline changes and retain semantic and interaction checks.
- **Evidence exposes private information.** Use synthetic data for shared artifacts and redact live diagnostics, transcripts and screenshots.

## Rollout, Observability & Rollback

Introduce contract validation and the isolated synthetic runtime with the first harness increment. Extend the scenario matrix as each room, bot, service and Night Wire capability becomes available. Run applicable gates on every candidate and require combined journeys before releasing dependent capabilities.

Publish evidence tied to the immutable build revision, dependency versions, migration level, fixture digest, scenario seed and configuration. Record failures, replay resets, authorization outcomes, duplicate suppression and recovery timings without retaining private content.

Enable live capabilities individually after authorized verification. Disable an affected integration immediately on unauthorized disclosure, uncontrolled execution or duplicate effects. For persistence regressions, stop writes, preserve the affected store and restore a verified compatible checkpoint into separate storage. Confirm integrity and authorization before resuming. Do not downgrade a migrated database in place.

## Decisions

- D001: Supported release platforms are desktop Chromium-based browsers (Chrome/Edge) and Firefox on macOS and Linux; mobile responsive behavior is best-effort.
- D002: Qualification scope is the local-first browser application on 127.0.0.1; native GPUI parity is deferred and not an initial release gate.
- D003: Latency gates: acknowledgement ≤500ms, SSE event delivery p95 ≤250ms, startup ≤5s, recovery ≤30s.
- D004: CI runs contract/unit/integration tests plus Chromium on every change; Firefox and the macOS/Linux matrix plus visual and accessibility checks run nightly.
- D005: Screenshot baselines allow perceptual diff ≤0.5% of pixels; any baseline change requires explicit reviewer approval.
- D006: MSW is allowed for isolated component tests and development only; interactive acceptance and end-to-end tests always use the real synthetic backend.
- D007: WCAG 2.2 AA is the formal release standard; manual sign-off records macOS VoiceOver and Linux Orca against the Chromium-based browser and Firefox per release.
- D008: Per release, an opt-in live smoke verifies the local Anvil adapter against a local test book; no paid spending is permitted.
