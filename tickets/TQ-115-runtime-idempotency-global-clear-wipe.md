# TQ-115: Global `guard.clear()` Wipes Runtime Idempotency Cache Across All Principals

- **Severity:** `High`
- **Category:** `Security` / `Defect`
- **Status:** `Open`
- **Area:** `crates/terminalq-api`
- **Discovered By:** `API, Auth & SSE Auditor` (`77229e55-2769-4b85-b03c-7a9589da7273`), `Runtime, Tools & Isolation Auditor` (`9642a84e-9f34-46f0-93d8-1d7c91f153d5`)
- **Related:** `runtime_routes.rs` idempotency & replay protection

## 1. Bottom Line

`RuntimeRoutesState::record_idempotency` calls `guard.clear()` once the shared `HashMap` hits `MAX_IDEMPOTENCY_ENTRIES` (`1_024`), wiping cached idempotency records for **every principal and every runtime operation** simultaneously. An authenticated caller issuing 1,024 unique `Idempotency-Key` values defeats `409 conflicting_idempotency_key` protection across the entire server, allowing duplicate mutations to execute.

## 2. Verified Evidence

- `crates/terminalq-api/src/runtime_routes.rs:739-755`:
  ```rust
  if guard.len() >= MAX_IDEMPOTENCY_ENTRIES {
      guard.clear();
  }
  guard.insert(
      (principal_id.as_str().to_owned(), operation, key.as_str().to_owned()),
      CachedIdempotentMutation { ... },
  );
  ```
- Contrast with `services_disclosure_routes.rs` and `memory_routes.rs`, which use `BoundedIdempotencyMap` with FIFO `VecDeque` eviction.

## 3. Root Cause & Impact

A global `clear()` shortcut was used instead of FIFO/LRU eviction or durable SQLite storage, creating a trivial cross-principal idempotency-eviction attack and unexpected duplicate mutations under high key volume.

## 4. Where to Adjust Code

- `crates/terminalq-api/src/runtime_routes.rs` -> `RuntimeRoutesState` (`idempotency` field + `record_idempotency`) -> replace `HashMap` + `guard.clear()` with a shared FIFO/LRU bounded map (reusing `BoundedIdempotencyMap` pattern, ideally partitioned per principal or durable in SQLite `idempotency_records`).

## 5. Acceptance Criteria & Verification

- [ ] Insert 1 idempotency key for principal A, then insert `MAX_IDEMPOTENCY_ENTRIES` distinct keys for principal B (with per-principal partitioning or LRU).
- [ ] Replay principal A's original key with a modified payload and assert `409` (`conflicting_idempotency_key`) instead of re-executing and returning `200`.
- [ ] Run `cargo test --locked -p terminalq-api --test runtime_api_tdd`.
