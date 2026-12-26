# TQ-127: `MemoryStore::recall_memories` Queries Cross-Owner FTS5 Matches & Leaks `denied_audit_count`

- **Severity:** `Medium`
- **Category:** `Security` / `Store`
- **Status:** `Open`
- **Area:** `crates/terminalq-store`
- **Discovered By:** `Store, Transactions & Privacy Auditor` (`efae3497-02eb-4e0f-8157-87ed9ed68e98`)
- **Related:** PRD-04 memory isolation (`crates/terminalq-store/src/memory_store.rs`)

## 1. Bottom Line

`MemoryStore::load_memory_candidates` does not constrain FTS5 matches to memories owned by the caller or belonging to rooms where the caller is an active member. For every unrelated principal's private memory matching a search token, `recall_memories` persists a `denied` audit row in `memory_recall_audit` and increments `MemoryRecallOutcome::denied_audit_count` — creating both a token-existence oracle against other users' private memories and victim audit-table bloat. *(Rated Medium because no HTTP route calls `recall_memories` directly at `HEAD 215bd6a`.)*

## 2. Verified Evidence

- `crates/terminalq-store/src/memory_store.rs:3022-3066` (`load_memory_candidates`): filters only `memories_fts MATCH ?`, `m.status NOT IN ('forgetting', 'forgotten')`, and optional `scope`/`room_id`/`bot_id`/`confirmation_status` — no `owner_principal_id` or room-membership predicate.
- `crates/terminalq-store/src/memory_store.rs:2599-2688, 2781`: inserts a `denied` row via `insert_recall_audit_row(...)` and increments `denied_audit_count += 1`.
- `crates/terminalq-store/src/memory_store.rs:261`: exposes `denied_audit_count` in `MemoryRecallOutcome`.

## 3. Root Cause & Impact

Late post-FTS authorization checking without SQL candidate scoping turns private cross-principal rows into observable audit counts and persistent audit noise whenever `recall_memories` is exposed.

## 4. Where to Adjust Code

- `crates/terminalq-store/src/memory_store.rs` -> `load_memory_candidates` -> add SQL scope filter restricting candidates to `(m.owner_principal_id = ? OR m.room_id IN (SELECT room_id FROM room_members WHERE principal_id = ? AND status = 'active'))` (matching exact table/status names in `memory_store.rs` / `membership.rs`).
- `crates/terminalq-store/src/memory_store.rs` -> `recall_memories` -> audit only authorized-scope denials (e.g., owner-excluded or room-policy-denied), and avoid returning cross-principal `denied_audit_count`.

## 5. Acceptance Criteria & Verification

- [ ] Seed Principal A with a `user_private` memory containing a unique token; call `recall_memories` as Principal B with that token.
- [ ] Assert `denied_audit_count == 0` and zero rows inserted in `memory_recall_audit` for Principal A's memory.
- [ ] Confirm authorized room-policy/excluded denials still record expected audit rows.
