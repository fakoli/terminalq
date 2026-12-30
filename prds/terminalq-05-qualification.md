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
- R015: Browser qualification shall include keyboard operation, visible focus, reduced motion, contrast, axe checks, responsive visual review at 1440, 960 and 390 CSS pixels, and reflow at 320 CSS pixels.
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

## Features

### F001: Contract-first change control and traceability

Begin every interface change with the contract, keep version 1 additive and let CI reject drift and missing traceability.

**Requirements:** R001, R002, R003, R004

### F002: Deterministic synthetic qualification harness

Qualify production application paths in an isolated, scripted environment with controlled time, identities and ordering.

**Requirements:** R005, R006, R007

### F003: Contract, concurrency and isolation verification suites

Prove valid and invalid behavior, concurrent state transitions and strict principal, room and bot isolation.

**Requirements:** R008, R009, R010

### F004: Recovery, migration and restore qualification

Prove convergence after transport failure, interruption and supported storage upgrade or restoration.

**Requirements:** R011, R012

### F005: Browser journey, accessibility and responsive qualification

Exercise the built browser application against the real synthetic backend and qualify accessibility and responsive presentation.

**Requirements:** R013, R014, R015

### F006: Live authorization, evidence manifest and promotion gate

Require explicit live authorization, publish immutable evidence and block promotion when required evidence is missing.

**Requirements:** R016, R017, R018

## Tasks

### T502: Enforce additive-only v1 compatibility and major-version rules

**Feature:** F001
**Requirements:** R002
**Priority:** critical
**Type:** feature
**Likely files:** contracts/check_compat.py, scripts/check-contract-compat, contracts/tests/test_contract_compat.py, contracts/compat-policy.md
**Dependencies:** T518

Allow additive changes in version 1 and require a new major version for breaking schema, event, authorization or behavioral changes.

**Acceptance criteria:**

- When a schema, event, authorization or behavioral change is breaking, then the compatibility check rejects it and requires a new major interface version.
- When a change only adds backward-compatible fields or operations within the current version, then the check accepts it and records the additive change.

**Verification:**

- `./scripts/check-contract-compat` (covers 1, 2)

### T503: Build the isolated deterministic synthetic qualification harness

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-qualification/Cargo.toml, crates/terminalq-qualification/src/lib.rs, crates/terminalq-qualification/src/harness.rs, crates/terminalq-qualification/src/fixtures.rs, crates/terminalq-qualification/tests/synthetic_harness_tdd.rs
**Dependencies:** T518

Run production application code against migrated, file-backed demo storage with synthetic principals, scripted adapters and controlled time.

**Acceptance criteria:**

- When qualification runs, then production database access, migrations, authentication, authorization, scheduling, tool brokerage, event persistence, REST and SSE delivery are exercised against isolated demo storage and synthetic principals.
- When clocks, identifiers, scheduling and scripted adapters are injected, then repeated clean executions from the same initial state and inputs produce identical canonical snapshots and ordered events.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd` (covers 1, 2)

### T504: Enforce network and credential isolation during synthetic qualification

**Feature:** F002
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-qualification/src/isolation.rs, crates/terminalq-qualification/tests/network_guard_tdd.rs, docs/qualification-isolation.md
**Dependencies:** T503

Block external networking and real credential access while qualification runs.

**Acceptance criteria:**

- When synthetic qualification runs, then external networking and real credential access are blocked and only local application and test-harness communication is permitted.
- When a synthetic adapter lacks a requested response, then the scenario fails explicitly rather than falling through to a live integration; an attempted outbound connection fails without exposing private data.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test network_guard_tdd` (covers 1, 2)

### T505: Declare scenarios and compare canonical durable outcomes

**Feature:** F002
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-qualification/src/scenario.rs, crates/terminalq-qualification/src/canonical.rs, crates/terminalq-qualification/tests/scenario_matrix_tdd.rs, scenarios/qualification/README.md, scenarios/qualification/night-wire.json
**Dependencies:** T503

Give every scenario explicit initial state, inputs, execution controls, expected transitions and final durable state.

**Acceptance criteria:**

- When a scenario runs from fresh state, then its canonical API snapshots, durable events and recorded adapter invocations match independently reviewed expectations, preserving identifiers, timestamps, ordering and causation.
- When a fixture and domain rule disagree or expected output differs, then qualification fails with the mismatch instead of accepting generated output.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test scenario_matrix_tdd` (covers 1, 2)

### T506: Add REST and SSE contract and property verification suites

**Feature:** F003
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-api/tests/contract_property_tdd.rs, crates/terminalq-api/tests/sse_framing_tdd.rs
**Dependencies:** T503

Verify valid and invalid requests, headers, problem responses, state invariants and complete SSE framing.

**Acceptance criteria:**

- When contract and property tests run, then valid and invalid requests, response headers, RFC 9457 problems, state transitions and domain invariants are exercised, including schema-driven property cases.
- When SSE qualification runs, then event names, identifiers, ordering, payload schemas, heartbeat framing and reset behavior are validated independently of ordinary JSON response validation.

**Verification:**

- `cargo test --locked -p terminalq-api --test contract_property_tdd` (covers 1)
- `cargo test --locked -p terminalq-api --test sse_framing_tdd` (covers 2)

### T507: Add concurrency verification for idempotency, conflicts and bounded collaboration

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-qualification/tests/concurrency_tdd.rs, crates/terminalq-runtime/tests/concurrency_tdd.rs
**Dependencies:** T503

Exercise competing writers, duplicate submissions, stale revisions and bounded handoffs under alternate completion orders.

**Acceptance criteria:**

- When identical submissions race or a client retries after losing acknowledgement, then only the intended work executes and conflicting input is rejected.
- When concurrent revisions, excessive handoffs, cancellation or late results occur, then atomic state changes, bounded handoffs and late-result rejection hold and the transcript preserves attribution and causation.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test concurrency_tdd` (covers 1, 2)
- `cargo test --locked -p terminalq-runtime --test concurrency_tdd` (covers 2)

### T508: Add principal, room and bot isolation verification across all surfaces

**Feature:** F003
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-qualification/tests/isolation_tdd.rs
**Dependencies:** T503

Prove that independent authenticated principals, rooms and bot identities remain isolated on every protected surface.

**Acceptance criteria:**

- When isolation tests run, then independent authenticated principals, rooms and bot identities are exercised across reads, writes, context assembly, memory retrieval, service invocation, publication, caching and event replay.
- When an unauthorized principal requests protected data or delivery, then the request is refused and no private content appears in responses, events, caches or diagnostics.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test isolation_tdd` (covers 1, 2)

### T509: Add event-delivery recovery convergence suite

**Feature:** F004
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-qualification/tests/event_recovery_tdd.rs
**Dependencies:** T503

Prove that snapshots, replayed events and polling converge after interrupted or incomplete delivery.

**Acceptance criteria:**

- When delivery is interrupted, duplicated, missing, expired from retention or interrupted by process restart, then authorized snapshot, replay and polling paths converge without duplicate visible messages or actions.
- When a membership change occurs during reconnection, then replay evaluates current authorization and a stale cursor cannot restore withdrawn visibility.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test event_recovery_tdd` (covers 1, 2)

### T510: Add migration, backup verification and restore qualification

**Feature:** F004
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-qualification/tests/persistence_upgrade_tdd.rs
**Dependencies:** T503

Qualify fresh migration, supported upgrade, interrupted writes, restart and verified backup restoration.

**Acceptance criteria:**

- When the application migrates a fresh store and upgrades a supported older store, then committed application state, ownership, authorization and execution history remain preserved and uncertain effects are not blindly repeated.
- When a migration fails or a verified backup is restored, then the prior or restored store reproduces committed state and history; unsupported downgrade fails closed without discarding post-upgrade work.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test persistence_upgrade_tdd` (covers 1, 2)

### T511: Enforce typed fixture-backed props, hooks-owned transport and MSW boundaries

**Feature:** F005
**Priority:** medium
**Type:** feature
**Likely files:** apps/web/tests/component-contract.test.tsx, apps/web/tests/transport-boundary.test.ts, apps/web/src/api/client.ts, apps/web/src/hooks/useRoomStream.ts

Keep browser components testable and ensure end-to-end qualification never relies on development mocks.

**Acceptance criteria:**

- When browser components are inspected, then they render from typed fixture-backed props and no component performs fetch or constructs EventSource; hooks own transport and subscriptions.
- When qualification configuration runs, then MSW is permitted only for isolated component tests or development and is absent from end-to-end qualification; a guard test fails when a component violates the boundary.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)

### T512: Add Playwright journeys against the real synthetic backend

**Feature:** F005
**Priority:** high
**Type:** feature
**Likely files:** apps/web/playwright.config.ts, apps/web/e2e/synthetic-journeys.spec.ts, apps/web/e2e/fixtures.ts, apps/web/package.json, scripts/test-e2e
**Dependencies:** T503

Exercise the built browser application against the real synthetic backend across happy and failure paths.

**Acceptance criteria:**

- When Playwright runs, then the built browser application completes successful, empty, loading, degraded, failed and recovery journeys against the authenticated real synthetic backend.
- When qualification uses Playwright, then no MSW, intercepted success response or parallel mock business engine is active, and a failed journey stops with its failing step and evidence.

**Verification:**

- `./scripts/test-e2e` (covers 1, 2)

### T513: Automate browser accessibility and responsive visual qualification

**Feature:** F005
**Priority:** high
**Type:** feature
**Likely files:** apps/web/e2e/accessibility.spec.ts, apps/web/e2e/responsive-visual.spec.ts, apps/web/playwright.config.ts, apps/web/tests/screenshot-policy.test.ts
**Dependencies:** T512

Automate keyboard, focus, reduced-motion, contrast, axe, responsive-width and perceptual-diff gates.

**Acceptance criteria:**

- When browser accessibility checks run, then keyboard operation, visible focus, reduced motion, contrast and axe checks pass, and updates preserve focus.
- When responsive visual review runs, then baselines cover 1440, 960 and 390 CSS pixels, reflow is exercised at 320 CSS pixels, and perceptual differences above 0.5% fail unless a reviewer approved the baseline change.

**Verification:**

- `./scripts/test-e2e` (covers 1, 2)
- `npm --prefix apps/web test` (covers 2)

### T514: Verify visual approvals and document optional screen-reader coverage

**Feature:** F005
**Priority:** medium
**Type:** feature
**Likely files:** apps/web/tests/a11y-signoff-policy.test.ts, docs/qualification-signoff.md
**Dependencies:** T513

Keep a reviewable record of approved visual baselines and distinguish optional screen-reader observations from required automated results.

**Acceptance criteria:**

- When a visual baseline changes, then an independent reviewer inspects the unmasked image before replacement and the approval record identifies the image, reviewer, reason, date and automated check.
- When visual approval is incomplete or a required automated check is missing, skipped or failed, promotion remains blocked. Absent screen-reader walkthroughs do not block promotion.

**Verification:**

- `TERMINALQ_ENFORCE_RELEASE_SIGNOFF=1 npm --prefix apps/web test` (covers 1, 2)

### T515: Add explicit live-verification authorization and opt-in local smoke policy

**Feature:** F006
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-qualification/src/live.rs, crates/terminalq-qualification/tests/live_gate_tdd.rs, docs/live-verification.md

Gate every live check behind explicit authorization for capability, destination, data scope and cost.

**Acceptance criteria:**

- When default development or CI runs, then no live provider contact occurs and no charge is incurred; a live request without explicit capability, destination, data-scope and cost authorization is refused.
- When an authorized per-release smoke runs, then the local Anvil adapter is exercised against a local test book with no paid spending, and unverified capabilities are marked unverified in the evidence.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test live_gate_tdd` (covers 1, 2)

### T516: Emit a reviewable immutable release evidence manifest

**Feature:** F006
**Priority:** high
**Type:** feature
**Likely files:** crates/terminalq-qualification/src/evidence.rs, crates/terminalq-qualification/tests/evidence_manifest_tdd.rs
**Dependencies:** T503

Bind every candidate's identity, environment, checks, results and gaps into one manifest.

**Acceptance criteria:**

- When a release candidate is evaluated, then its manifest identifies the build, configuration, contract and fixture revisions, environments, executed checks, results, artifacts and unverified capabilities.
- When evidence is regenerated for the same candidate, then identifiers and digests are stable and any missing or skipped evidence is explicit rather than omitted.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test evidence_manifest_tdd` (covers 1, 2)

### T517: Enforce the release promotion gate on missing or failed evidence

**Feature:** F006
**Priority:** critical
**Type:** feature
**Likely files:** crates/terminalq-qualification/src/promotion.rs, crates/terminalq-qualification/tests/promotion_gate_tdd.rs, .github/workflows/ci.yml
**Dependencies:** T516

Block promotion whenever any required acceptance check fails, is missing or is skipped.

**Acceptance criteria:**

- When any required acceptance check fails, is missing or is skipped, then promotion is blocked and the blocking requirement is identified.
- When a candidate has complete passing required evidence, then promotion eligibility is explicit; a limitation note, retry without diagnosis or unrelated passing test cannot substitute for failed evidence.

**Verification:**

- `cargo test --locked -p terminalq-qualification --test promotion_gate_tdd` (covers 1, 2)

### T518: Author contract validation and traceability gate scripts

**Feature:** F001
**Requirements:** R001, R004
**Priority:** critical
**Type:** feature
**Likely files:** contracts/validate.py, contracts/check_traceability.py, contracts/tests/test_contract_tools.py, scripts/validate-contracts, scripts/check-traceability, scripts/test-contract-tools

Create reusable contract and traceability checks that exit non-zero on invalid specifications, examples or missing mappings.

**Acceptance criteria:**

- When an invalid specification or unvalidated example is supplied, then the contract validator exits non-zero and identifies the discrepancy.
- When a shipping requirement lacks its PRD, acceptance criterion, contract operation or event, fixture scenario or executable test mapping, then the traceability check exits non-zero and names the unresolved reference.
- When the gate tools' own tests run, then they verify both acceptance and rejection paths from controlled fixtures.

**Verification:**

- `./scripts/test-contract-tools` (covers 1, 2, 3)

### T519: Wire contract validation, drift and traceability gates into CI

**Feature:** F001
**Requirements:** R003
**Priority:** critical
**Type:** feature
**Likely files:** apps/web/tests/contract-drift.test.ts, apps/web/src/api/schema.d.ts, apps/web/package.json, .github/workflows/ci.yml
**Dependencies:** T518

Run the contract, generated-type, fixture and traceability gates in continuous integration.

**Acceptance criteria:**

- When an invalid specification, unvalidated example, stale generated client type or missing traceability link appears, then CI fails and identifies the discrepancy.
- When contract artifacts change without regenerating browser types or fixtures, then the drift test fails instead of passing against stale types.

**Verification:**

- `npm --prefix apps/web test` (covers 1, 2)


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
- When reviewers complete the browser journeys across required widths and accessibility modes, then controls remain reachable, updates preserve focus, dissent and provenance remain identifiable, and required automated checks and visual baseline reviews pass.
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
- D007: WCAG 2.2 AA remains the formal release standard. On 2026-12-30 the owner made manual VoiceOver and Orca walkthroughs on Chromium and Firefox optional. Record untested combinations as unverified. Automated accessibility and independent visual review remain required.
- D008: Per release, an opt-in live smoke verifies the local Anvil adapter against a local test book; no paid spending is permitted.
