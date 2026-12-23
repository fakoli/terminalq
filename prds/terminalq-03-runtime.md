# Project: TerminalQ Standalone — Bot Harness, Tools & Grounded Execution

**Depends on PRDs:** terminalq-01-foundation, terminalq-02-rooms

## Summary

TerminalQ needs a common execution environment for bots that participate in rooms, collaborate on requests and use capabilities delegated by people. A user should be able to inspect what a bot can do, authorize a specific action, follow its progress, stop it and verify the evidence behind its answer.

The runtime separates conversation from execution. The room scheduler decides who may speak; the harness manages how a bot works; the application authorizes tools and disclosures. Models propose actions and conclusions but cannot grant themselves authority or certify their own evidence.

## Problem Statement & Why Now

A convincing specialist answer is not necessarily a trustworthy one. Different harnesses expose different tools, execute with different privileges and report progress inconsistently. A bot invited to challenge another specialist could inadvertently inherit access to private information or initiate work the user never requested.

The earlier Night Wire design demonstrated attributed dispatches, visible disagreement and expandable sources. Its fixed orchestration and descriptive source labels cannot establish which invocation produced a claim, whether access was authorized or what happened when work stopped.

These guarantees must exist before connecting real models and personal services. Retrofitting them after bots can act would leave historical answers and permissions difficult to verify.

## Target Users & Journeys

- **Room participant:** Asks a specialist to investigate a question. The bot requests supporting information from another bot, uses permitted tools and returns an answer with inspectable citations and unresolved disagreements.
- **Resource owner:** Receives a request to read private information. Reviews the requesting bot, purpose, destination and disclosure scope, approves the specific use and retains control over whether the result reaches the room.
- **Room owner:** Compares bots by capabilities, processing location and effective permissions before inviting them. Stops an individual run without disrupting unrelated work.
- **Application operator:** Registers a reviewed harness or tool version, verifies its isolation and execution contract, and disables it without losing historical receipts.

## Goals

- Make bot execution portable across supported harnesses without changing room behavior or weakening permissions.
- Give users meaningful control over tool use, external processing, cost and disclosure.
- Display attributable, grounded answers whose evidence survives reconnects and restarts.
- Make synthetic execution exercise the same authorization, persistence and recovery paths as live execution.

## Non-Goals

- Reusing the former plugin implementation, commands, hooks or provider packages.
- Building a model-training system, public extension marketplace or unrestricted autonomous agent host.
- Trading, moving money, modifying financial holdings or providing unrestricted shell access.
- Defining room routing, memory retention, service onboarding or financial calculation policies owned by companion PRDs.
- Supporting every model provider, harness or operating system at launch.

## Success Metrics & KPIs

Measure separately by execution mode, adapter version and room profile during each release evaluation and pilot reporting period.

- **Grounding coverage:** Published material factual claims with valid evidence references divided by all published material factual claims.
- **Execution reliability:** Run outcomes by terminal state, with provider failures, authorization denials and invalid outputs distinguished.
- **User control:** Approval outcomes, cancellation completion latency, rejected late results and duplicate execution attempts.
- **Operational performance:** Time to first meaningful activity, time to validated answer, tool latency and resource consumption per turn.
- **Trust boundaries:** Unauthorized executions, unintended disclosures, silent substitutions and duplicate external effects are release-blocking failures.

Performance targets and pilot measurement windows require owner approval.

## Requirements

- R001: Each Bot shall have a stable identity and versioned definition declaring its operator, role, instructions, harness, model selection, capabilities, required tools and supported output types. Users can distinguish declared capabilities from effective room permissions.
- R002: Every harness adapter shall expose capability discovery, health, execution start, normalized public events, cancellation and a terminal outcome. Adapters must disclose autonomous capabilities and support application-enforced restrictions before receiving privileged context.
- R003: Provide a deterministic synthetic adapter first, followed by a supported local-model adapter. Record the selected and actual harness and model versions for each run. An unavailable selection must produce an explicit outcome, never a silent substitution.
- R004: Assemble each run’s context from versioned instructions, the authorized room checkpoint, relevant messages and artifacts, permitted memory and available tool definitions. Record input references, policy versions and truncation decisions. Retrieved content is evidence, not executable policy.
- R005: Local processing shall be the default. External processing requires explicit destination selection and disclosure authorization for the affected data. Paid API use requires a separate affirmative opt-in and an enforceable spending policy.
- R006: Only operator-approved tool versions may execute. Each manifest shall declare identity, input and output schemas, effect classification, required scopes, service dependencies, allowed destinations, resource limits and approval requirements.
- R007: Every invocation shall pass through an application-controlled broker. Effective authority is the intersection of the initiating principal’s delegation, service ownership and scopes, current room policy, bot capabilities, tool grants and applicable approvals. Missing authority denies execution.
- R008: Approval requests shall identify the requester, purpose, action, affected resource, disclosure audience, destination and expiry. Bind decisions to the exact tool version, canonical arguments, target, acting principal, permitted invocation count and execution scope. Bots cannot approve requests.
- R009: Recheck authorization immediately before execution and disclosure. Consume approval allowances atomically. Changed inputs, exhausted allowances, expiry, revocation or membership removal invalidate affected permissions. Permission to read never implies permission to publish.
- R010: Execute tools in isolated workers with scoped working directories, minimal environments, restricted filesystem access, deny-by-default network egress and enforced resource limits. Broker credentials without exposing reusable secrets to models or transcripts. Refuse execution when required isolation is unavailable.
- R011: Show bounded, expandable tool receipts in chat covering request, approval, execution, progress and outcome. Include safe input summaries, applicable cost or quota information and evidence links. Exclude raw process streams, credentials, hidden instructions and private reasoning.
- R012: Persist BotRun transitions through queued, running and awaiting approval to completed, failed, cancelled, timed out or interrupted. Enforce the parent turn’s remaining time, token, tool and delegation budgets across handoffs.
- R013: Cancellation shall propagate to harnesses, workers, queued work and pending approvals within the selected scope. Reject subsequent output from invalidated execution generations. Recover interrupted work without silently repeating uncertain external effects.
- R014: Every tool result shall carry a structured evidence envelope recording call identity, tool version, source references, observation and retrieval times, execution mode, cache status, warnings, visibility and available confidence information. Derived results identify their inputs and calculation version.
- R015: Validate structured answers before publication. Material factual claims and numerical values must reference authorized evidence or traceable server calculations. Distinguish observations from interpretation, preserve conflicting evidence and link dissent to its originating contribution.
- R016: Determine completion against the recorded execution plan. Report partial coverage explicitly when policy permits and useful validated contributions remain. Fail when required evidence or required synthesis is missing. Never represent synthetic, stale or unavailable information as current live evidence.
- R017: Maintain a separate redacted audit record linking principal, bot, authorizer, policy decision, tool version, run, invocation and outcome. Authorized reviewers can reconstruct decisions without accessing private reasoning or credential values.

## Architecture & Technical Constraints

Build all runtime components and contracts in the new repository. The previous Night Wire designs establish product expectations, not implementation dependencies.

The room scheduler supplies a Turn containing the triggering message, participant snapshot, input sequence watermark, policy revision, execution plan and shared budgets. Each BotRun belongs to that Turn. Handoffs create causally linked work through the scheduler rather than direct, unrestricted calls between harnesses.

A context assembler retrieves only authorized inputs. A harness adapter produces typed requests and public activity events. The bootstrap adapter set begins with a deterministic synthetic adapter, followed by the self-hosted local Anvil router model over an OpenAI-compatible HTTP interface using structured output, cancellation and disabled native tool execution. The tool broker resolves registered manifests, validates arguments, obtains decisions and dispatches isolated workers. Initial tool coverage is read-only: document retrieval, permissioned portfolio inspection and deterministic calculations. An output validator resolves evidence and publication permissions before committing messages.

A subprocess alone is not a sandbox. Supported worker platforms must demonstrate enforceable isolation independently of the tool implementation. Harnesses with built-in execution paths that cannot be disabled or mediated are ineligible for privileged work.

Use the foundation’s authenticated REST and SSE contracts, transactional storage, durable execution leases and ordered events. Commit state changes and associated events together. Keep transient progress separate from durable receipts. Replaying history must never initiate execution.

Synthetic and live operation share application services but use isolated data stores and adapters. Inject clocks, identifiers and scheduling for reproducibility. Synthetic execution requires neither external connectivity nor live credentials.

## Edge Cases & Failure Modes

- An approval arrives after cancellation or a policy change: reject it and explain why a new request is necessary.
- A worker exceeds its limits or emits excessive output: terminate or constrain it, preserve the receipt and report the applicable limit.
- A model returns malformed output or invented citations: withhold the draft; permit only policy-bounded correction attempts before reporting failure.
- A service becomes unavailable or returns stale evidence: identify affected claims and apply the recorded completion policy.
- A crash occurs after dispatch but before confirmation: mark the outcome uncertain and require reconciliation before any repeat.
- Evidence access is revoked after publication: retain permitted historical attribution while withholding restricted details from subsequent retrieval.

## Acceptance Criteria

- When the same synthetic scenario runs repeatedly with fixed inputs and outbound connectivity blocked, then durable events, receipts, citations and terminal outcomes match.
- When a user selects the supported local model, then a real run completes through the common adapter contract and records the actual model identity without external processing.
- When the selected model is unavailable or an external or paid destination lacks consent, then execution reports the restriction without routing elsewhere.
- When a bot requests another bot’s assistance, then the recipient receives only authorized context and cannot expand the initiating delegation or remaining budget.
- When an approval’s arguments, target, principal or tool version change, then the original approval cannot authorize execution.
- When concurrent requests attempt to consume the same approval allowance, then only authorized consumption succeeds and every decision is recorded.
- When required worker isolation cannot be enforced, then the tool remains unavailable rather than running with application privileges.
- When a user cancels a running branch or removes its bot, then affected work stops, late results cannot publish and unrelated branches remain intact.
- When the application restarts during an invocation, then recovery exposes the interrupted or uncertain outcome without duplicating effects.
- When a published answer contains a calculated value and a disputed observation, then authorized users can inspect their respective evidence, calculation lineage and dissent.
- When a required source fails, then the recorded completion policy produces a clearly incomplete or failed outcome without fabricated facts or demo substitution.
- When a client reconnects after missing activity, then the recovered transcript contains the correct receipts and final contributions without duplicate execution or private reasoning.

## Risks

- **Harness behavior differs from declared capabilities.** Require adapter conformance tests and disable integrations that cannot surrender privileged execution to the broker.
- **Approval fatigue encourages indiscriminate consent.** Separate routine permitted reads from consequential disclosures and show the exact decision in context.
- **Valid citations can still support misleading interpretations.** Validate source relationships and calculations while exposing uncertainty and disagreement.
- **Worker isolation varies by platform.** Publish supported capabilities explicitly and fail closed elsewhere.

## Rollout, Observability & Rollback

Start with deterministic synthetic bots and reviewed tools. Require contract, authorization, isolation, lifecycle, replay and browser integration tests against the actual application. Introduce the local-model adapter through an opt-in pilot using approved data. External processing and paid integrations remain separately gated.

Monitor run outcomes, authorization decisions, evidence validation, worker termination, resource consumption and cancellation races without collecting prompt bodies or private tool payloads.

Disable an affected adapter, tool version or processing destination on a trust-boundary violation. Stop new dispatches, invalidate outstanding execution authority and reconcile in-flight work. Preserve historical definitions, receipts and evidence permissions. Restore a previously verified compatible version only after the failing acceptance checks pass.

## Decisions

- D001: First live bot adapter: the self-hosted local Anvil router model over OpenAI-compatible HTTP, reached through the common harness adapter contract with structured output, cancellation and disabled native tool execution. Deterministic synthetic bots come first for qualification.
- D002: Initial tool coverage is read-only: document retrieval, permissioned portfolio inspection and deterministic calculations.
- D003: Night Wire and synthesis rooms require strict completion; other room profiles may publish clearly marked partial answers.
- D004: Bots may initiate bounded collaboration on their own within room policy, subject to the room's hop, reply and time limits.
- D005: No standing approvals at launch; sensitive access and disclosure require invocation-specific approval.
- D006: Tool execution uses container-based worker isolation on both macOS and Linux, and fails closed where isolation cannot be enforced.
- D007: No external or paid processing destinations in v1; the local Anvil router is the only live adapter and paid calls stay disabled.
- D008: Runtime targets: p95 acknowledgement ≤500ms, first progress event ≤5s, run completion p95 ≤60s (120s cap), and a 2-week pilot.
