# Declarative Qualification Scenarios

This directory contains independently reviewed declarative scenarios executed by
`terminalq-qualification` against the production Rust stack (`terminalq-domain`,
`terminalq-store`, `terminalq-runtime`, `terminalq-api`) in isolated, file-backed
SQLite demo storage.

## Scenario Contract (`schema_version = 1`)

Every scenario JSON file declares five explicit sections (unknown fields are
rejected fail-closed):

1. **`initial_state`** — Synthetic principals, seeded rooms, memberships and the
   acting principal materialized into fresh isolated SQLite storage after
   running production migrations.
2. **`inputs`** — Explicit REST/runtime/tool inputs: preference room selection,
   scripted `SyntheticRuntime` plan, authorized `ScriptedToolBroker` requests,
   and Night Wire REST submission payload (`room_id`, `prompt`,
   `idempotency_key`, `expected_revision`).
3. **`execution_controls`** — Deterministic controls injected into the harness:
   `submission_schedule` (`immediate` or `gated`), `completion_order` for
   `ScriptedScheduler`, `runtime_timestamps` for `ScriptedClock`,
   `runtime_identifiers` for `ScriptedIdentifiers`, `runtime_adapter_responses`,
   `tool_responses`, `tool_invocation_ids`, `tool_timestamps`,
   `heartbeat_timestamp`, `heartbeat_interval_ms`, and `sse_timeout_ms`.
4. **`expected_transitions`** — Ordered observable transitions across rooms
   preserving `room_id`, `room_seq`, `event_id`, `event_type`, `entity_id`,
   `entity_revision`, `cause_kind`, `actor_principal_id`, and `occurred_at`.
5. **`expected_outcome`** — Independently reviewed final canonical durable state:
   - `api_snapshots`: canonical `health`, `authenticated_principal`,
     `preferences`, `night_wire_submission`, `night_wire_room_snapshot`, and
     `scripted_room_snapshot`.
   - `durable_events`: ordered SQLite durable event envelopes (`scripted_room`,
     `night_wire`), 1:1 HTTP SSE frames (`scripted_room_sse`, `night_wire_sse`),
     and the deterministic `night_wire_heartbeat` frame.
   - `adapter_invocations`: ordered `runtime` adapter invocations and authorized
     `tools` broker invocations.

## Canonical Comparison Rules

- **No raw SQLite byte comparisons:** SQLite database files include nondeterministic
  page layout, WAL headers, and temp-path metadata. Scenarios compare canonical
  key-sorted JSON across API snapshots, durable events, SSE frames, and recorded
  adapter invocations.
- **Preserve meaningful semantics:** Identifiers (`event_id`, `resource_id`,
  `submission_id`, `contribution_id`, `artifact_id`, `invocation_id`),
  canonical UTC timestamps (`occurred_at`, `captured_at`, `generated_at`, `at`),
  strict room sequence ordering (`room_seq = 1..=N`), and causation
  (`cause.kind`, `cause.actor_principal_id`, `cause.request_id`) are preserved
  and compared verbatim.
- **Fail-closed on mismatch:** If a fixture violates a domain rule (such as a
  bot owning a room, an outsider invoking a room tool, a stale revision, or an
  unscripted adapter call) or if observed output diverges from
  `expected_transitions` or `expected_outcome`, qualification fails with the
  exact mismatch path and diff. Never auto-accept generated output without
  independent review.
- **Offline hygiene:** Credential-shaped fields and external network URLs are
  rejected before execution.

## Running the Scenario Matrix

```bash
cargo test --locked -p terminalq-qualification --test scenario_matrix_tdd
```

## Checked-In Scenarios

| File | Scenario ID | Family | Description |
| --- | --- | --- | --- |
| `night-wire.json` | `night-wire-standard` | `night_wire` | Full end-to-end Night Wire filing, scripted runtime dispatch, authorized tool brokerage, authoritative snapshot, durable SQLite events, SSE replay, and deterministic heartbeat. |
