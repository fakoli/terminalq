# TQ-128: `EventDispatcher` Silently Swallows DB Errors & Tight-Loops Every 250ms Without Backoff

- **Severity:** `Medium`
- **Category:** `Defect` / `Observability`
- **Status:** `Open`
- **Area:** `crates/terminalq-store`
- **Discovered By:** `Store, Transactions & Privacy Auditor` (`efae3497-02eb-4e0f-8157-87ed9ed68e98`)
- **Related:** `crates/terminalq-store/src/dispatch.rs`

## 1. Bottom Line

Every database error inside `EventDispatcher::dispatch_pending` and `advance_cursor` is silently swallowed (`Err(_) => return` / `continue 'rooms`), and `reset_room` return values are discarded. Any transient `SQLITE_BUSY` or persistent sink `Retry` causes a 250ms tight-loop indefinitely with zero logging, metrics, or backoff, head-of-line blocking that room.

## 2. Verified Evidence

- `crates/terminalq-store/src/dispatch.rs:146-148`: `Err(_) => return,`
- `crates/terminalq-store/src/dispatch.rs:167-169`: `Err(_) => continue 'rooms,`
- `crates/terminalq-store/src/dispatch.rs:218-226`: `let _ = publisher.reset_room(&room_id, ReplayReset::SequenceGap);` and `DispatchPublishResult::Retry => continue 'rooms`
- `crates/terminalq-store/src/dispatch.rs:247-258`: `advance_cursor` discards `sqlx::Error` and returns `bool` only.

## 3. Where to Adjust Code

- `crates/terminalq-store/src/dispatch.rs` -> `dispatch_pending` & `advance_cursor` -> add structured error reporting/callback counter, per-room exponential backoff on consecutive `Retry` or DB errors (e.g., `250ms -> 5s`), and handle/log `reset_room` results.

## 4. Acceptance Criteria & Verification

- [ ] Fault-injection test returning persistent `Retry` or DB error verifies backoff interval increases monotonically without starving healthy rooms.
- [ ] Errors are observable via structured counter/hook instead of silently discarded.
