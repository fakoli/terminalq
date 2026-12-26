# TQ-112: Primary SQLite Pools Omit `busy_timeout` & Two `begin_immediate` Helpers Use Fragile `ROLLBACK` Sequence

- **Severity:** `High`
- **Category:** `Defect` / `Concurrency`
- **Status:** `Open`
- **Area:** `crates/terminalq-store`
- **Discovered By:** `Store, Transactions & Privacy Auditor` (`efae3497-02eb-4e0f-8157-87ed9ed68e98`)
- **Related:** Observed transient `database is locked` flake in `rooms_schema_tdd`

## 1. Bottom Line

While `preferences.rs`, `live_portfolio.rs`, and `cli/src/backup.rs` configure `.busy_timeout(Duration::from_secs(5))`, the **primary store pool** (`startup.rs::open_local`), `PrivacyJournal::open`, `tx.rs::lazy_pool`, and `encrypted_backup.rs` leave SQLite's `busy_timeout` at `0ms`. Under any concurrent write or `VACUUM INTO` snapshot, SQLite fails immediately with `SQLITE_BUSY` (`database is locked`). Separately, two `begin_immediate` helpers execute a fragile 3-step `BEGIN` → `ROLLBACK` → `BEGIN IMMEDIATE` sequence instead of `pool.begin_with("BEGIN IMMEDIATE")`.

## 2. Verified Evidence

- Missing `.busy_timeout(...)`:
  - `crates/terminalq-store/src/startup.rs:660-666` (`open_local`, `max_connections(5)`)
  - `crates/terminalq-store/src/deletion_journal.rs:842-847` (`PrivacyJournal::open`, `max_connections(2)`)
  - `crates/terminalq-store/src/tx.rs:1899-1906` (`lazy_pool`)
  - `crates/terminalq-store/src/encrypted_backup.rs:508-514` (`create_encrypted_backup` `source_pool`)
- Fragile `begin_immediate`:
  - `crates/terminalq-store/src/deletion_journal.rs:3702-3709`:
    ```rust
    let mut tx = pool.begin().await?;
    sqlx::query("ROLLBACK").execute(&mut *tx).await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *tx).await?;
    Ok(tx)
    ```
  - `crates/terminalq-store/src/user_room_state.rs:1124-1130`: identical 3-step pattern.

## 3. Root Cause & Impact

At `0ms` `busy_timeout`, any transient write-lock overlap across pooled connections or processes produces immediate `database is locked` errors (directly matching observed flakes in `rooms_schema_tdd`). In the 3-step `begin_immediate` helpers, a `SQLITE_BUSY` failure on `BEGIN IMMEDIATE` leaves `sqlx::Transaction::drop` issuing a spurious `ROLLBACK` when no transaction is active.

## 4. Where to Adjust Code

- Define one shared `pub const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);` in `crates/terminalq-store/src/lib.rs` (or `startup.rs`) and apply `.busy_timeout(SQLITE_BUSY_TIMEOUT)` in:
  - `crates/terminalq-store/src/startup.rs` -> `open_local`
  - `crates/terminalq-store/src/deletion_journal.rs` -> `PrivacyJournal::open`
  - `crates/terminalq-store/src/tx.rs` -> `lazy_pool`
  - `crates/terminalq-store/src/encrypted_backup.rs` -> `create_encrypted_backup`
- Replace `begin_immediate` bodies in `crates/terminalq-store/src/deletion_journal.rs:3702` and `crates/terminalq-store/src/user_room_state.rs:1124` with `pool.begin_with("BEGIN IMMEDIATE").await`.

## 5. Acceptance Criteria & Verification

- [ ] Concurrency test spawning parallel writers on `open_local` and `PrivacyJournal::open` (plus concurrent `create_encrypted_backup`) completes with zero `SQLITE_BUSY` failures.
- [ ] Verify `begin_immediate` handles write-lock contention cleanly via `begin_with("BEGIN IMMEDIATE")`.
- [ ] Run `cargo test --locked -p terminalq-store -- --test-threads=1`.
