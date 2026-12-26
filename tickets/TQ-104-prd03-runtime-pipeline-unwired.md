# TQ-104: PRD-03 Runtime Execution Pipeline Unwired in `tq start`

- **Severity:** `Critical`
- **Category:** `Integration Gap`
- **Status:** `Open`
- **Area:** `crates/terminalq-api`, `crates/terminalq-runtime`
- **Discovered By:** `Runtime, Tools & Isolation Auditor` (`9642a84e-9f34-46f0-93d8-1d7c91f153d5`)
- **Related:** PRD-02 / PRD-03 multi-bot execution, `POST /api/v1/rooms/{room_id}/messages`, `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel`

## 1. Bottom Line

The entire PRD-03 execution pipeline (`TurnScheduler`, `RunExecutor`, `LocalAnvilAdapter`, `SyntheticHarness`, `ContextAssembler`, `ToolBroker`, `ContainerWorkerBackend`, and `RuntimeCancellationRegistry::register_harness`/`register_worker`) exists only as library code with **zero callers** inside `crates/terminalq-api/src/`, `crates/terminalq-cli/src/`, or `crates/terminalq-store/src/`. Sending a message or handoff in a multi-bot room persists SQLite rows and wakes `EventDispatcher`, but no background executor ever runs the bot or registers cancellable handles.

## 2. Verified Evidence

- `crates/terminalq-api/src/rooms_messages.rs:269-349` (`create_message`) writes to `self.store.create_message(...)` and immediately returns `201 Created` without notifying any scheduler.
- `crates/terminalq-api/src/server.rs:998-1005` constructs `RoomsMessagesState` and `RoomsTurnsState` (with `runtime_cancel_hook`) but never instantiates `TurnScheduler`, `RunExecutor`, `ContextAssembler`, `ToolBroker`, or `SyntheticHarness`/`LocalAnvilAdapter`.
- `crates/terminalq-api/src/runtime_routes.rs:219-245` defines `register_harness` and `register_worker`, which are never called in production — so `/runs/{run_id}/cancel` updates DB status and iterates over an always-empty registry.
- *(Verified as wired: `RevocationBus`, `HandoffCoordinator`, `MandateRebriefEngine`, `RuntimeCancellationHook`, `CredentialBroker` in `privacy_admin.rs`, and Night Wire's dedicated `NightWireSubmissionService` / `LiveNightWireService`.)*

## 3. Root Cause & Impact

PRD-02 and PRD-03 tasks built and tested storage/API routes and runtime executors independently, leaving the server composition step (`server.rs`) unwired. General multi-bot rooms cannot actually run bots, execute approved tools, or cancel live in-flight harness/worker processes in `tq start`.

## 4. Where to Adjust Code

- `crates/terminalq-api/src/server.rs` -> `PreparedServerServices::start_dispatcher` / `router_with_components` -> instantiate and supervise a `TurnScheduler` worker loop wired to `TurnStore`, `RevocationBus`, `ContextAssembler`, `RunExecutor` (`SyntheticHarness` in synthetic mode, `LocalAnvilAdapter` in opt-in live mode), `ToolBroker`, and `RuntimeCancellationRegistry`.
- `crates/terminalq-api/src/rooms_messages.rs` -> `create_message` (and `rooms_turns.rs` -> `create_handoff`) -> wake the scheduler after committing queued runs.
- `crates/terminalq-runtime/src/execution/mod.rs` -> `RunExecutor::execute` -> register/unregister live `HarnessCancelHandle` and `WorkerCancellationToken` entries in `RuntimeCancellationRegistry` on execution start/exit.

## 5. Acceptance Criteria & Verification

- [ ] End-to-end test booting `router_with_auth_and_services` (synthetic mode): create a room with a bot member, `POST /api/v1/rooms/{room_id}/messages` addressing the bot, and assert `BotRun` transitions `queued -> running -> completed` with a committed bot contribution delivered over SSE.
- [ ] Cancelling an active in-flight run via `POST /api/v1/rooms/{room_id}/runs/{run_id}/cancel` signals the registered harness/worker handle and transitions cleanly without orphan tasks.
- [ ] Shutdown cleanly aborts/joins the `TurnScheduler` loop without panics or leaked handles.
