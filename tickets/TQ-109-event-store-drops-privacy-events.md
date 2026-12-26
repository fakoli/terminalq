# TQ-109: `EventStore::decode_event` Rejects All 5 `PRIVACY_DURABLE_EVENT_TYPES`

- **Severity:** `High`
- **Category:** `Bug`
- **Status:** `Open`
- **Area:** `crates/terminalq-store`, `crates/terminalq-api`
- **Discovered By:** `Store, Transactions & Privacy Auditor` (`efae3497-02eb-4e0f-8157-87ed9ed68e98`)
- **Related:** `contracts/events.yaml`, [TQ-101](TQ-101-cross-principal-privacy-sse-leak.md) (security dependency!)

## 1. Bottom Line

`tx.rs` validates and persists all five `PRIVACY_DURABLE_EVENT_TYPES` (`service.revoked`, `disclosure.requested`, `disclosure.resolved`, `memory.updated`, `deletion.progressed`) into `durable_events`, **but `EventStore::decode_event` omits them from `is_declared_event_type`**. Whenever `EventDispatcher` encounters a room containing any privacy event, `committed_range` fails with `CorruptData("undeclared event type")`, permanently skips the event, and emits a spurious `ReplayReset::SequenceGap`.

> **Security coupling:** Fix **[TQ-101](TQ-101-cross-principal-privacy-sse-leak.md)** in the same change or **before** fixing `TQ-109`! Once `decode_event` allows privacy events through `EventDispatcher`, an unfiltered `crate::sse::SseService` would start broadcasting those owner-only events to other room members.

## 2. Verified Evidence

- `crates/terminalq-store/src/disclosures.rs:43-49` declares `PRIVACY_DURABLE_EVENT_TYPES` (5 event types).
- `crates/terminalq-store/src/tx.rs:1174-1399` validates payloads for all 5 privacy event types.
- `crates/terminalq-store/src/events.rs:770-780`:
  ```rust
  let is_room_event = ROOM_DURABLE_EVENT_TYPES.contains(&event_type.as_str());
  let is_declared_event_type = is_room_event
      || matches!(
          event_type.as_str(),
          "submission.filing" | "contribution.created" | "artifact.published" | "mandate.updated"
      )
      || RUNTIME_DURABLE_EVENT_TYPES.contains(&event_type.as_str());
  if !is_declared_event_type {
      return Err(EventStoreError::CorruptData("undeclared event type"));
  }
  ```
- `crates/terminalq-store/src/dispatch.rs:195-221` calls `publisher.reset_room(&room_id, ReplayReset::SequenceGap)` and skips past `expected_sequence` when `committed_range` returns `CorruptData`.

## 3. Root Cause & Impact

Event-type allowlists were duplicated across `tx.rs`, `events.rs`, and `run_recovery.rs` (`TQ-110`) instead of sharing one authoritative registry. All 5 privacy durable events are un-replayable and break SSE delivery for any room they touch.

## 4. Where to Adjust Code

- `crates/terminalq-store/src/events.rs` -> `decode_event` -> include `crate::disclosures::PRIVACY_DURABLE_EVENT_TYPES.contains(&event_type.as_str())` in `is_declared_event_type` (better: centralize all 26 event names in one shared `const` or helper used by `tx.rs`, `events.rs`, and `run_recovery.rs`).
- Coordinate strictly with `TQ-101` so owner-only privacy filtering is active before `EventDispatcher` delivers these events.

## 5. Acceptance Criteria & Verification

- [ ] Append each of the 5 `PRIVACY_DURABLE_EVENT_TYPES` to a room and assert `EventStore::committed_range`, `EventStore::replay_page`, and `EventDispatcher` decode and dispatch them with zero `CorruptData` errors and zero `SequenceGap` resets.
- [ ] Verify non-owner subscribers receive zero privacy events (`TQ-101`).
- [ ] Run `cargo test --locked -p terminalq-store --test events_tdd --test dispatch_tdd` (or affected store tests).
