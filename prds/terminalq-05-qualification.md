# Project: TerminalQ Standalone — Deterministic Qualification, Contracts & Release

## Summary

Establish reproducible proof that TerminalQ’s standalone room application satisfies its contracts, preserves durable work, enforces permissions, and remains usable across supported browsers and assistive technologies. It depends on PRDs 1–4 for product behavior; qualification begins with the foundation and gates every increment.

Build qualification infrastructure afresh in the new repository. The former plugin’s Night Wire mockup, contracts, and backend documents are design provenance, not inherited implementation or evidence of completion.

Synthetic mode runs the real application with controlled external dependencies. Separately authorized live qualification establishes actual adapter capabilities without implicit billing or overstating what fixtures prove.

## Problem Statement & Why Now

The previous persistence design allowed synthetic responses to bypass SQLite. A successful browser demonstration could therefore conceal broken migrations, authorization, scheduling, transaction boundaries, or restart recovery.

Rooms multiply these risks: parallel bots share conversation state, permissions change during execution, and reconnecting clients replay historical events. Qualification must establish these boundaries before live services or private data enter the application.

A shared release standard also prevents independently implemented foundation, conversation, runtime, and memory features from passing isolated tests while failing their combined journeys.

## Target Users & Journeys

- Developers change a contract, author representative scenarios, implement the behavior, and reproduce failures locally through supported commands.
- Reviewers follow a requirement through its contract, fixture, test, and build-specific evidence.
- Users install a credential-free synthetic application, exchange messages with bots, exercise approvals, and restart without losing acknowledged work.
- Release owners inspect correctness, accessibility, recovery, and separately recorded live evidence before promoting an artifact.

## Goals

- Every interface change is rejected by CI when the spec, examples, matrix entries, or generated types disagree.
- Two clean runs of a pinned scenario produce matching canonical state and events through real persistence and authorization.
- Synthetic browser acceptance runs without credentials or external network while exercising the real database, scheduler, approval, and SSE paths.
- Release evidence records build, configuration, contract/fixture versions, executed checks, and remaining gaps; mandatory failures block promotion.

## Non-Goals

- Reusing plugin implementation, preserving its API compatibility, or migrating its private data.
- Proving model intelligence, investment quality, or factual accuracy through authored responses.
- Exhaustive performance benchmarking, distributed deployment qualification, or desktop packaging.
- Replacing the behavior and permission decisions owned by PRDs 1–4.

## Success Metrics & KPIs

For every candidate, report requirement coverage, executed scenario coverage, contract/type drift, deterministic comparison results, and mandatory gate outcomes. Release requires complete evidence for included requirements and no failed mandatory acceptance criteria.

Track flaky outcomes, isolation failures, duplicate side effects, lost acknowledged writes, recovery discrepancies, and accessibility defects. A rerun does not erase an earlier failure; explain and resolve nondeterminism before acceptance.

Measure request acknowledgement, first visible response, terminal completion, reconnect recovery, and restore duration with workload and environment metadata. Performance targets and supported configurations require owner approval; fixture timings are not live latency evidence.

## Requirements

- R001: Every interface change follows OpenAPI 3.1 and the SSE specification → examples → contract matrix → generated types → implementation. Contracts include authorization, errors, lifecycle transitions, and compatibility behavior.
- R002: CI rejects invalid examples, undocumented response/event shapes, generated-type drift, and incompatible changes within the new application’s `/api/v1`. Breaking changes require `/api/v2`; additive changes must preserve existing consumer behavior.
- R003: Each included requirement across PRDs 1–5 maps to contract operations, events or internal invariants, scenario fixtures, executable assertions, and evidence. Missing or stale references fail traceability validation.
- R004: Synthetic mode uses the real database, migrations, application services, scheduler, authorization, durable event log, and SSE transport. Only external models/services and sources of time, identifiers, randomness, and scheduling decisions are controlled.
- R005: Synthetic execution uses isolated temporary or explicitly selected demo storage, synthetic principals, and pinned fixtures. It cannot access real credentials or private stores. Runtime egress is blocked except communication between the test browser and application.
- R006: Identical initial state and ordered inputs produce identical canonical state and public event sequences. Identifiers remain unique within a run; separate submissions remain distinct unless their idempotency contract requires replay.
- R007: The scenario matrix covers membership/invites; parallel bot replies, handoffs and bounds; tools and approval denial; memory visibility/forget; service grants/revocation; failures/cancellation; duplicate submissions; stream recovery; restart; and migration/restore.
- R008: CI gates include static and dynamic contracts, property tests, frontend typecheck/build, component behavior, transactional concurrency/idempotency, isolation/revocation, recovery/restore, and Playwright against the real synthetic backend.
- R009: Concurrency tests use real transactions and controlled interleavings to verify atomic acceptance, request-content conflicts, scoped idempotency, stale-write rejection, and cancellation fencing. External outcomes that remain uncertain are not blindly retried.
- R010: Isolation tests verify authorized reads, mutations, context assembly, tools, artifacts, caches, polling, replay, and live delivery. Revocation prevents subsequent unauthorized access; restored data cannot resurrect forgotten content contrary to the deletion policy.
- R011: SSE tests verify framing, heartbeat, ordered delivery, duplicate handling, snapshot watermarks, replay-to-live continuity, gap detection, reset, polling fallback, and authorization changes. Playback never executes tools.
- R012: Recovery tests interrupt work around commits, notifications, approvals, and external effects; restart must preserve acknowledged state and apply the specified interrupted-work policy. Migration and restore tests verify schema, content, permissions, deletion records, and subsequent application use.
- R013: Components accept fixture-driven props; hooks own I/O through shared clients. Optional MSW supports development only and cannot satisfy integration acceptance. End-to-end tests use no MSW, substituted API responses, or fake event bus.
- R014: Qualification includes keyboard-complete journeys, visible focus, reduced motion, automated axe checks, manual screen-reader review, responsive views at 1440/960/390 CSS pixels, and 320-pixel reflow. Changed visual baselines require review.
- R015: Live checks require explicit destination and data authorization. Paid AI calls require authorization for that specific run; ambient keys never enable execution. Failures remain visible without synthetic fallback or silent model substitution.
- R016: Every release records build identity, configuration, contract/schema/fixture versions, checks, artifacts, review outcomes, and gaps. Failed mandatory criteria block promotion; a limitation note cannot substitute for passing evidence.

## Architecture & Technical Constraints

Use one qualification path through the production composition root. Fixture adapters supply external responses; the real scheduler consumes injected clock and dispatch decisions. Boundary controls must not replace scheduling, authorization, persistence, or publication logic.

Build fresh fixture databases through production migrations and normal application operations. Preserve separate historical database fixtures for upgrade tests. Compare canonical logical state rather than SQLite file bytes; never normalize away identities, revisions, authorization decisions, or causal ordering.

Maintain the following minimum scenario families:

| Family | Required variations and observable outcomes |
|---|---|
| Rooms | Empty room, invite acceptance, expired/revoked invite, leave/remove, history visibility, concurrent rooms |
| Bots | Explicit recipients, parallel replies, causal handoff, configured bounds, unavailable participant, partial completion |
| Tools | Exact-action approval, denial, expiry, changed arguments, grant revocation before execution, uncertain effect |
| Memory/services | Private and room scopes, denied recall/disclosure, correction, forget, cache invalidation, reconnect/revoke |
| Submission | Concurrent identical retries, changed payload, different principals/rooms, fresh repeated messages |
| Transport | Disconnect during output, duplicate events, retention gap, reset/refetch, polling, slow consumer |
| Durability | Commit-before-notify interruption, running-work restart, pending approval restart, migration failure, restore |

Each scenario declares seed state, actors, ordered actions, injected failures, expected durable state, public events, and forbidden effects. Schedule permutations supplement golden runs so determinism does not conceal races.

Provenance records identify adopted ideas from `contracts/contract-matrix.md`, `backend/docs/05-persistence.md`, `backend/docs/07-testing-and-contracts.md`, and `frontend/docs/05-accessibility.md`. Their old endpoints, numerical targets, and implementation prescriptions are not automatically adopted.

## Edge Cases & Failure Modes

Fixtures can agree with an incorrect implementation. Property assertions independently verify invariants, while contract reviews validate intended behavior.

Virtual time can conceal real transport and shutdown defects. Browser and process-restart tests therefore exercise actual sockets and processes, retaining bounded wall-clock test deadlines.

Permission changes can race with queued work or replay. Tests position revocation before authorization-sensitive boundaries and verify both persisted results and delivered content.

A restore can succeed structurally while losing artifacts or restoring deleted memory. Acceptance includes semantic inspection and subsequent authorized application journeys.

Visual noise, flaky tests, and unavailable manual review must remain visible. Automatic baseline replacement, silent skips, and retry-until-green cannot establish completion.

## Acceptance Criteria

- When a contract changes without matching examples, matrix entries, or generated types, then CI rejects the candidate.
- When the same pinned scenario runs from clean storage twice, then canonical state and public events match while distinct submissions retain distinct identities.
- When synthetic qualification runs without credentials and with external networking blocked, then real persistence, authorization, scheduling, and browser journeys complete.
- When concurrent retries share an idempotency scope, then acceptance follows the contract without duplicate work, and changed content produces the specified conflict.
- When grants are revoked or memory forgotten, then subsequent context, REST, stream, polling, cache, and restore paths enforce the resulting restrictions.
- When a bot fails, reaches a bound, or is cancelled, then the declared outcome appears without unauthorized continuation or stale publication.
- When streaming disconnects or replay becomes unavailable, then recovery yields authorized canonical state without duplicated messages or repeated tool execution.
- When the process stops after a committed mutation but before notification, then restart exposes the durable mutation and its event.
- When a supported database is migrated or restored, then required state survives and normal room journeys pass.
- When users navigate by keyboard or screen reader at required layouts, then conversation, approvals, errors, and recovery remain operable without focus theft or essential-content loss.
- When a candidate has failed mandatory checks or missing required evidence, then promotion remains blocked regardless of live-smoke success.

## Risks

- Deterministic fixtures may underrepresent real adapters; separate live capability evidence limits claims. Excessive scenario duplication can slow maintenance; reuse seeds while keeping independent assertions.
- A broad platform matrix may exceed available review capacity. Declare supported combinations explicitly rather than implying universal support.
- Changing contracts and baselines together can conceal regressions. Review semantic changes and rendered outcomes alongside generated diffs.

## Rollout, Observability & Rollback

Introduce contract and synthetic gates with the foundation, then add cross-PRD scenarios as each increment becomes executable. An increment is accepted only after its combined journeys pass.

Candidate evidence includes artifact identity, source revision, dependency/configuration versions, fixture seeds, schedule identifiers, executed checks, screenshots, manual review records, and separately labeled live results. Operational telemetry records lifecycle and failure metadata without private content or credentials.

On contract, isolation, durability, or accessibility failure, stop promotion. For a released regression, use the last qualified compatible artifact. Database changes require the tested restore procedure rather than an assumed downgrade; preserve evidence and disclose recovery boundaries before replacing data.

## Open Questions

- Which operating systems, architectures, browsers, and assistive-technology combinations are supported initially? Recommend a narrow declared matrix.
- What latency and recovery targets apply, under which workload and hardware conditions?
- Which CI combinations run on every change versus release qualification? Recommend mandatory core journeys on every change and the complete supported matrix before release.
- What visual-difference tolerance is acceptable? Recommend reviewed baselines and no automatic approval of changed screenshots.
- Should optional MSW development support exist? Recommend adding it only when real synthetic-backend startup impedes iteration.
- Which accessibility conformance level and manual review cadence are required? Recommend WCAG 2.2 AA and manual screen-reader acceptance for changed journeys before release.
- Which live adapters require smoke evidence, how recent must it be, and who authorizes execution? Recommend opt-in checks before claiming support for changed adapters.