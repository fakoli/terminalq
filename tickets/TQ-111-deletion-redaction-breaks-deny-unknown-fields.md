# TQ-111: Deletion/Backup Replay Redaction Breaks `#[serde(deny_unknown_fields)]` Deserialization

- **Severity:** `High`
- **Category:** `Bug`
- **Status:** `Open`
- **Area:** `crates/terminalq-store`
- **Discovered By:** `Store, Transactions & Privacy Auditor` (`efae3497-02eb-4e0f-8157-87ed9ed68e98`)
- **Related:** PRD-04 deletion & temporary-room purge, [TQ-109](TQ-109-event-store-drops-privacy-events.md), [TQ-113](TQ-113-unwired-lifecycle-recovery-expiry-purge-workers.md)

## 1. Bottom Line

`purge_saved_memory_replay_payloads` and `purge_temporary_room_replay_tx` in `deletion_journal.rs` rewrite `durable_events.payload_json` to insert `"redacted_for_deletion": true` (or replace the object with `{redacted_for_deletion, room_id_digest, purged_at}`). Every payload validator in `tx.rs` uses `#[serde(deny_unknown_fields)]`, so any subsequent read through `EventStore::decode_event` or `validate_persisted_event_payload` fails with `CorruptData`, causing `EventDispatcher` to skip rows and emit `SequenceGap` resets.

## 2. Verified Evidence

- `crates/terminalq-store/src/deletion_journal.rs:4183-4210` (`purge_saved_memory_replay_payloads`) injects `"redacted_for_deletion": true` and replaces values with `"[redacted:deleted]"`.
- `crates/terminalq-store/src/deletion_journal.rs:4463-4475` (`purge_temporary_room_replay_tx`) replaces the entire payload:
  ```rust
  let redacted_payload = serde_json::json!({
      "redacted_for_deletion": true,
      "room_id_digest": compute_resource_digest(room_id),
      "purged_at": now_iso,
  }).to_string();
  ```
- `crates/terminalq-store/src/tx.rs` (lines `43-50`, `62-71`, `130-137`, `155-167`, `217-232`, `249-265`, `282-302`, `319-333`, `358-371`, `393-406`, `426-441`, `476-491`, `513-525`): every persisted payload struct enforces `#[serde(deny_unknown_fields)]`.

## 3. Root Cause & Impact

Purge/redaction wrote an undeclared tombstone shape into `durable_events` without coordinating with the strict contract decoders in `tx.rs` and `events.rs`. Forgetting a memory or purging an expired temporary room corrupts replay for that room's event history.

## 4. Where to Adjust Code

- `crates/terminalq-store/src/tx.rs` (`validate_persisted_event_payload`) and `crates/terminalq-store/src/events.rs` (`decode_event`, `validate_room_event_payload`) -> explicitly recognize a strict closed-schema redacted tombstone shape (e.g., `RedactedDeletionTombstone { redacted_for_deletion: bool, ... }` with `deny_unknown_fields` and zero user content) **before** running full event deserialization.
- `crates/terminalq-store/src/deletion_journal.rs` -> ensure `purge_temporary_room_replay_tx` also advances `durable_event_retention_floors` when appropriate (matching `encrypted_backup.rs:1875-1891`).

## 5. Acceptance Criteria & Verification

- [ ] Append room event referencing a `memory_id`, forget the memory, run `PurgeWorker::run_once`, then call `EventStore::committed_range` and `EventStore::replay_page` — assert zero `CorruptData` errors and zero leaked user content.
- [ ] Repeat for an expired temporary room purged via `sweep_expired_temporary_rooms`.
- [ ] Assert arbitrary malformed JSON (or extra fields alongside `redacted_for_deletion: true`) still fails closed with `CorruptData`.
