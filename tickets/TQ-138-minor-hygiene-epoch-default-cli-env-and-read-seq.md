# TQ-138: Minor Hygiene — `revocation_epoch` Default Drift, Non-UTF-8 CLI Env, `tq diagnose` Parse, `event_seq` & `cargo fmt`

- **Severity:** `Low`
- **Category:** `Defect` / `Hygiene`
- **Status:** `Open`
- **Area:** `crates/terminalq-store`, `crates/terminalq-cli`, `apps/web/src`, workspace formatting
- **Discovered By:** `Store` (`efae3497-02eb-4e0f-8157-87ed9ed68e98`), `API/CLI` (`77229e55-2769-4b85-b03c-7a9589da7273`), `Frontend` (`4029478f-8802-4796-a98f-4e0de0e4c717`)

## 1. Bottom Line

Five clean, small hygiene defects bundled into one low-risk sweep:
1. **`revocation_epoch` absent-row default drift (`0` vs `1`):** SQL schema (`0040_privacy_services_memory.sql:15-16`) enforces `DEFAULT 1 CHECK (revocation_epoch >= 1)`, `encrypted_backup.rs:1360-1365` defaults to `1`, while `memory_lifecycle.rs:244-264`, `deletion_journal.rs:3711-3735`, and `privacy_lifecycle_routes.rs:466-468` return `0` when no row exists (causing an apparent `0 -> 1` jump on first insert).
2. **Non-UTF-8 `TERMINALQ_PORT` / `TERMINALQ_ALLOWED_ORIGIN` silently ignored:** `crates/terminalq-cli/src/config.rs:104-107, 127-130` use `_ => DEFAULT_PORT` / `_ => None`, silently swallowing `VarError::NotUnicode`.
3. **`tq diagnose` unvalidated substring health check:** `crates/terminalq-cli/src/diagnose.rs:36-67` matches `"\"status\":\"ready\""` over raw HTTP bytes capped at 8 KB without checking HTTP `200`, `Content-Type`, or parsing JSON.
4. **`RoomsWorkspaceLayout` conflates `contribution.order` with `event_seq`:** `apps/web/src/components/RoomsWorkspaceLayout.tsx:487, 745, 1331` sends `max(contribution.order)` as `last_read_seq` in `onMarkAllRead` instead of server `watermark.event_seq`.
5. **`cargo fmt --all -- --check` currently exits `1`:** Formatting drift exists (e.g., `crates/terminalq-api/src/policy_guard.rs:298` and `crates/terminalq-api/tests/remote_origin_tdd.rs:13, 50, 226`).

## 2. Where to Adjust Code

- Standardize absent-row `revocation_epoch` default to `1` across `memory_lifecycle.rs`, `deletion_journal.rs`, `encrypted_backup.rs`, and `privacy_lifecycle_routes.rs` (one shared constant/helper).
- `crates/terminalq-cli/src/config.rs` -> match `VarError::NotPresent` vs `VarError::NotUnicode(_)` explicitly and return `CliConfigError`.
- `crates/terminalq-cli/src/diagnose.rs` -> `running_terminalq_is_ready` -> verify HTTP `200` status line, split headers/body, and parse JSON fields with `serde_json`.
- `apps/web/src/components/RoomsWorkspaceLayout.tsx` -> pass `watermark.event_seq` (or explicit `maxEventSeq` prop) to `onMarkAllRead`.
- Run `cargo fmt --all` once alongside CI enforcement (`TQ-123`).

## 3. Acceptance Criteria & Verification

- [ ] Fresh owner without a `privacy_policy_epochs` row returns identical default epoch across all readers.
- [ ] Non-UTF-8 `TERMINALQ_PORT` / `TERMINALQ_ALLOWED_ORIGIN` return explicit CLI errors.
- [ ] Mock `HTTP/1.1 503` containing `"status":"ready"` returns `false` from `running_terminalq_is_ready`.
- [ ] `RoomsWorkspaceLayout` test with `watermark.event_seq = 12` and 3 contributions sends `12` to `onMarkAllRead`.
- [ ] `cargo fmt --all -- --check` exits `0`.
