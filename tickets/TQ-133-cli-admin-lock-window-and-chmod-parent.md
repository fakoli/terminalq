# TQ-133: `tq admin migrate` Lock Gap, `chmod 0700` on External Parent Dirs, Missing `DefaultBodyLimit` & Strict JSON

- **Severity:** `Medium`
- **Category:** `Bug` / `Security`
- **Status:** `Open`
- **Area:** `crates/terminalq-cli`, `crates/terminalq-api`
- **Discovered By:** `API, Auth & SSE Auditor` (`77229e55-2769-4b85-b03c-7a9589da7273`)
- **Related:** CLI backup/migration safety & RFC 9457 strict JSON contract

## 1. Bottom Line

Three bounded CLI/API hardening defects:
1. **`tq admin migrate` lock window:** `initialize_application_store` releases `StoreMaintenanceLock` before `execute_migrate` opens a second unprotected pool (no `busy_timeout`, no lock) and runs `sync_sqlx_migration_ledger` (DDL/DML), risking races with `tq start` or concurrent `migrate`.
2. **`tq admin` `chmod 0700`s existing user parent dirs:** Passing `--output /existing/dir/b.tqb` or `--store /existing/dir/store.sqlite3` runs `prepare_private_dir(parent)` → `chmod 0700` on shared/existing directories like `/tmp` or `~/Downloads`, causing `EPERM` or silently breaking directory permissions.
3. **No global `DefaultBodyLimit` & bare `axum::Json` in `routes.rs`/`submission.rs`:** Axum buffers up to `2 MiB` before handler `64 KiB` checks run, and `POST /api/v1/session/bootstrap`, `PUT /api/v1/preferences`, `POST .../submissions`, and `PATCH .../mandate` silently accept duplicate JSON keys last-write-wins instead of returning `400 duplicate_key`.

## 2. Verified Evidence

- `crates/terminalq-cli/src/privacy_admin.rs:788-806` & `crates/terminalq-cli/src/backup.rs:570-586`.
- `crates/terminalq-cli/src/privacy_admin.rs:782-786, 838-845, 919-923, 1254-1267` & `crates/terminalq-cli/src/setup.rs:138-151`.
- Zero `DefaultBodyLimit` references across `crates/`; bare `Json<T>` at `crates/terminalq-api/src/routes.rs:155, 240` and `crates/terminalq-api/src/submission.rs:378, 454`.

## 3. Where to Adjust Code

- `crates/terminalq-cli/src/privacy_admin.rs` -> `execute_migrate` -> execute `sync_sqlx_migration_ledger` inside the same exclusive `StoreMaintenanceLock` scope with `busy_timeout`.
- `crates/terminalq-cli/src/privacy_admin.rs` -> `prepare_private_dir` -> `chmod 0700` only newly created directories or directories managed under `cli_cfg.app.active_root()`; leave pre-existing external parent directories' modes intact (validating non-symlink directory only).
- `crates/terminalq-api/src/server.rs` -> `router_with_components` -> set explicit `DefaultBodyLimit::max(64 * 1024)` (with route-scoped `512 KiB` override for portfolio import); switch `routes.rs` and `submission.rs` to shared `parse_strict_json_body`.

## 4. Acceptance Criteria & Verification

- [ ] Concurrent `tq admin migrate` invocations succeed cleanly with zero unlocked `_sqlx_migrations` write windows.
- [ ] `tq admin backup create --output <0755-dir>/b.tqb` leaves `<0755-dir>` mode unchanged at `0755`.
- [ ] `POST /api/v1/session/bootstrap` with duplicate `"secret"` key returns `400` (`duplicate_key`); `1 MiB` body is rejected early.
