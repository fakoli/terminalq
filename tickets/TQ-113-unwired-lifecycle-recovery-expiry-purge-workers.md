# TQ-113: Restart Recovery, Temporary-Room Expiry Sweep, `PurgeWorker` & Idempotency Pruning Unwired in `tq start`

- **Severity:** `High`
- **Category:** `Integration Gap` / `Privacy`
- **Status:** `Open`
- **Area:** `crates/terminalq-api`, `crates/terminalq-cli`, `crates/terminalq-store`
- **Discovered By:** `Store, Transactions & Privacy Auditor` (`efae3497-02eb-4e0f-8157-87ed9ed68e98`)
- **Related:** PRD-02 / PRD-03 / PRD-04 durability & purge SLAs, [TQ-110](TQ-110-run-recovery-omits-room-and-privacy-events.md), [TQ-111](TQ-111-deletion-redaction-breaks-deny-unknown-fields.md)

## 1. Bottom Line

Three critical store maintenance entrypoints exist solely as library APIs with **zero callers** in `terminalq-api/src/` or `terminalq-cli/src/`:
1. `RunRecoveryStore::recover_on_restart` (`run_recovery.rs:286`)
2. `RoomLifecycleStore::sweep_expired_temporary_rooms` (`room_lifecycle.rs:2044`)
3. `PurgeWorker::run_once` (`deletion_journal.rs:3007, 3046`)

Additionally, `idempotency_records` (`idempotency.rs`) has no TTL/pruning entrypoint anywhere in the workspace.

## 2. Verified Evidence

- `crates/terminalq-api/src/server.rs:455-478` runs only `NightWireSubmissionService::reconcile_orphaned_progress()` in `Mode::Synthetic`.
- `crates/terminalq-api/src/privacy_lifecycle_routes.rs:471, 589` records journal entries via `DeletionCoordinator` without running `PurgeWorker`.
- `crates/terminalq-cli/src/start.rs:314-324` spawns only bootstrap-file cleanup and the HTTP server.
- Repo-wide search confirms zero production callers of `recover_on_restart`, `sweep_expired_temporary_rooms`, or `PurgeWorker`.

## 3. Root Cause & Impact

- After a crash/restart, in-flight `bot_runs`, `tool_calls`, and stale `bot_run_leases` remain stuck instead of transitioning to `interrupted`/`uncertain`.
- Expired temporary rooms are blocked on read/replay, yet their content is **never purged automatically** within the 60-minute SLA (`MAX_TEMPORARY_PURGE_WITHIN_MINUTES`).
- Forgotten-memory `deletion_jobs` stay stuck in `pending` across derivative surfaces (`summaries`, `caches`, `derived_artifacts`, `replay_payloads`) indefinitely instead of completing within `DEFAULT_PURGE_TARGET_SECONDS` (`<= 3600s`).
- `idempotency_records` grows unboundedly in persistent rooms.

## 4. Where to Adjust Code

- `crates/terminalq-api/src/server.rs` -> `initialize_services_with_ownership_and_preferences` -> run `RunRecoveryStore::recover_on_restart` once after acquiring `LocalStoreOwnership` and before serving requests.
- `crates/terminalq-api/src/server.rs` -> `PreparedServerServices::start_dispatcher` (abort cleanly on shutdown) -> spawn a supervised periodic task invoking `RoomLifecycleStore::sweep_expired_temporary_rooms` and `PurgeWorker::run_once` (e.g., every 60s), plus periodic `idempotency_records` pruning once a TTL policy is declared.
- *(Prerequisite)* Fix [TQ-110](TQ-110-run-recovery-omits-room-and-privacy-events.md) and [TQ-111](TQ-111-deletion-redaction-breaks-deny-unknown-fields.md) first so recovery replay and post-purge reads succeed cleanly!

## 5. Acceptance Criteria & Verification

- [ ] Server startup integration test verifies pre-existing `running` `bot_runs` and stale leases transition to `interrupted`/`uncertain`.
- [ ] Integration test verifies an expired temporary room is automatically purged and tombstoned within one sweep tick.
- [ ] Integration test verifies a forgotten memory via `DELETE /api/v1/memories/{id}` reaches `completed` across all 7 purge surfaces.
