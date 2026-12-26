# TQ-110: `RunRecoveryStore::decode_replayed_event` Omits Room & Privacy Event Types

- **Severity:** `High`
- **Category:** `Bug`
- **Status:** `Open`
- **Area:** `crates/terminalq-store`
- **Discovered By:** `Store, Transactions & Privacy Auditor` (`efae3497-02eb-4e0f-8157-87ed9ed68e98`)
- **Related:** [TQ-109](TQ-109-event-store-drops-privacy-events.md), [TQ-113](TQ-113-unwired-lifecycle-recovery-expiry-purge-workers.md)

## 1. Bottom Line

`RunRecoveryStore::decode_replayed_event` duplicates `events.rs::decode_event` instead of reusing it, omitting all 12 `ROOM_DURABLE_EVENT_TYPES` and all 5 `PRIVACY_DURABLE_EVENT_TYPES` and skipping `validate_room_event_payload`. Calling `RunRecoveryStore::replay_room_history_readonly` on any room created via `RoomLifecycleStore::create_room` (which emits `room.updated`) immediately fails with `CorruptData("undeclared event type")`.

## 2. Verified Evidence

- `crates/terminalq-store/src/run_recovery.rs:782-800`:
  ```rust
  let is_declared_event_type = matches!(
      event_type.as_str(),
      "submission.filing" | "contribution.created" | "artifact.published" | "mandate.updated"
  ) || RUNTIME_DURABLE_EVENT_TYPES.contains(&event_type.as_str());
  if !is_declared_event_type {
      return Err(EventStoreError::CorruptData("undeclared event type"));
  }
  ```
- Only invokes `crate::tx::validate_persisted_event_payload(...)` (missing `validate_room_event_payload`).

## 3. Root Cause & Impact

Copy-pasting event decoding logic inside `run_recovery.rs` caused it to fall behind PRD-02 (`ROOM_DURABLE_EVENT_TYPES`) and PRD-04 (`PRIVACY_DURABLE_EVENT_TYPES`). Read-only restart history replay fails on real multi-bot rooms.

## 4. Where to Adjust Code

- `crates/terminalq-store/src/events.rs` -> expose `pub(crate) fn decode_event(...)` as the single shared decoder (including `PRIVACY_DURABLE_EVENT_TYPES` per `TQ-109` and redacted-tombstone handling per `TQ-111`).
- `crates/terminalq-store/src/run_recovery.rs` -> `decode_replayed_event` -> delete the duplicate implementation and delegate directly to `crate::events::decode_event`.

## 5. Acceptance Criteria & Verification

- [ ] Create a room via `RoomLifecycleStore::create_room`, record a `message.created`, a `botrun.status`, and a `memory.updated` event, then call `RunRecoveryStore::replay_room_history_readonly`.
- [ ] Assert all events replay cleanly with `executions_initiated == 0`.
