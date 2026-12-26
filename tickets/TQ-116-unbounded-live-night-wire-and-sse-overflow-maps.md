# TQ-116: Unbounded In-Memory Maps in `LiveNightWireService` (`state_json` Bloat) & Unbounded `pending_overflow` in `SseService`

- **Severity:** `High`
- **Category:** `Defect` / `Security`
- **Status:** `Open`
- **Area:** `crates/terminalq-api`
- **Discovered By:** `API, Auth & SSE Auditor` (`77229e55-2769-4b85-b03c-7a9589da7273`)
- **Related:** Long-running server memory bounds & SQLite write amplification

## 1. Bottom Line

Two unbounded in-memory structures grow indefinitely over server uptime:
1. `LiveNightWireService` stores unbounded `submission_idempotency`, `mandate_idempotency`, and `disclosure_ids` maps inside `LiveRoomState` — serialized in full into `live_night_wire_rooms.state_json` on every mutation — plus unpruned `room_mutation_locks` and `rooms` maps.
2. `SseService` appends to `pending_overflow: HashMap<SubscriptionKey, VecDeque<PendingOverflow>>` on every slow-subscriber overflow and never coalesces or bounds entries if clients never acknowledge with a high `Last-Event-ID`.

## 2. Verified Evidence

- `crates/terminalq-api/src/live_night_wire.rs:241-243`:
  ```rust
  submission_idempotency: HashMap<String, (String, SubmissionResult)>,
  mandate_idempotency: HashMap<String, (String, MandateUpdateResult)>,
  disclosure_ids: HashMap<String, String>,
  ```
- `crates/terminalq-api/src/live_night_wire.rs:295-296, 359-365`: `room_mutation_locks` inserts an `Arc<Mutex<()>>` per `room_id` and never removes idle locks.
- `crates/terminalq-api/src/sse.rs:415, 593-604, 742-755`: `pending_overflow` appends a new `PendingOverflow` item per overflow, removing only inside `acknowledge_snapshot` when `Last-Event-ID >= recovery_floor`.

## 3. Root Cause & Impact

Long-running live sessions experience growing RAM usage, quadratic `state_json` write amplification on every submission/mandate update, and unbounded `pending_overflow` queues if a slow client disconnects without reconnecting at the latest cursor.

## 4. Where to Adjust Code

- `crates/terminalq-api/src/live_night_wire.rs` -> `LiveRoomState` & `room_mutation_lock` -> cap `submission_idempotency` / `mandate_idempotency` via FIFO ring eviction (storing compact digests/IDs rather than unbounded full response payloads in `state_json`), and prune `room_mutation_locks` entries when idle (`Arc::strong_count == 1`).
- `crates/terminalq-api/src/sse.rs` -> `EventHub::publish` & `EventHub::acknowledge_snapshot` -> coalesce `pending_overflow` per `(room_id, principal_id)` to a single highest `recovery_floor: i64` instead of pushing to a `VecDeque`, and bound total tracked keys.

## 5. Acceptance Criteria & Verification

- [ ] Trigger 100 consecutive slow-subscriber overflows for one `(room_id, principal_id)` without acknowledging; assert `pending_overflow` holds at most 1 entry carrying `max(recovery_floor)`.
- [ ] Submit `> N` distinct idempotency keys to `LiveNightWireService`; assert serialized `state_json` and map counts stay strictly bounded.
- [ ] Assert idle `room_mutation_locks` entries are reclaimed.
