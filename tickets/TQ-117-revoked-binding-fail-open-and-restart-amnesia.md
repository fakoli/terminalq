# TQ-117: Revoked `ServiceBinding` Enforcement Fails Open on SQLite Error & Loses State on Restart

- **Severity:** `High`
- **Category:** `Security`
- **Status:** `Open`
- **Area:** `crates/terminalq-api`, `crates/terminalq-live`
- **Discovered By:** `Finance & Live Intelligence Auditor` (`f8eb7377-e121-4345-8c2d-17ccbc32fa2d`)
- **Related:** PRD-04 / PRD-07 revocation invariants

## 1. Bottom Line

In `live_portfolio.rs`, checking `live_revoked_bindings` during `POST /api/v1/portfolio/imports` uses `.unwrap_or(0)`, **failing open** on any SQLite error and allowing revoked bindings to be reused. In addition, `LivePortfolioService::from_config` creates an empty `RuntimeRevocationBus` on startup without reloading `live_revoked_bindings`, and `latest_bundle_for_owner` never checks `live_revoked_bindings` — so revocations are completely forgotten across server restarts.

## 2. Verified Evidence

- `crates/terminalq-api/src/live_portfolio.rs:2161-2167`:
  ```rust
  let sidecar_revoked: i64 = sqlx::query_scalar(
      "SELECT COUNT(*) FROM live_revoked_bindings WHERE binding_id = ?",
  )
  .bind(binding_id)
  .fetch_one(sidecar_pool)
  .await
  .unwrap_or(0);
  ```
- `crates/terminalq-api/src/live_portfolio.rs:1288-1311, 1526-1538` construct a fresh empty `RuntimeRevocationBus::new()` and never hydrate rows from `live_revoked_bindings`.
- `crates/terminalq-api/src/live_portfolio.rs:1543-1590` (`latest_bundle_for_owner`) never filters out bindings listed in `live_revoked_bindings`.
- `live_revoked_bindings` is queried only at line `2162`.

## 3. Root Cause & Impact

A transient DB error or server restart resurrects revoked `ServiceBinding`s, letting `GET /api/v1/portfolio/imports/latest` return revoked holdings and letting `LiveNightWireService` pass revoked `provider_binding_id`s to the orchestrator.

## 4. Where to Adjust Code

- `crates/terminalq-api/src/live_portfolio.rs` -> `commit_single_or_multi_owner_import` (line 2161) -> return `503 Unavailable` on SQLite error instead of `.unwrap_or(0)`.
- `crates/terminalq-api/src/live_portfolio.rs` -> `sidecar_pool` (after `init_sidecar_tables`) -> load all `(binding_id, revoked_at)` rows from `live_revoked_bindings` and replay them onto `self.revocation_bus`.
- `crates/terminalq-api/src/live_portfolio.rs` -> `latest_bundle_for_owner` -> exclude imports whose `provider_binding_id` is revoked.

## 5. Acceptance Criteria & Verification

- [ ] Revoke a binding via `mark_binding_revoked_in_live_store`, drop and recreate `LivePortfolioService::from_config` on the same home, and assert `revocation_bus()` rejects the binding, `latest_bundle_for_owner` omits it, and `POST /api/v1/portfolio/imports` returns `409 BindingRevoked`.
- [ ] Fault-injection test where `live_revoked_bindings` is unreadable/missing returns `503 Unavailable`, never `200`/`201`.
