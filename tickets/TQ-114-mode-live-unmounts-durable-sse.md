# TQ-114: `Mode::Live` Unmounts `crate::sse::router` & Orphans `EventDispatcher`

- **Severity:** `High`
- **Category:** `Integration Gap`
- **Status:** `Open`
- **Area:** `crates/terminalq-api`
- **Discovered By:** `API, Auth & SSE Auditor` (`77229e55-2769-4b85-b03c-7a9589da7273`)
- **Related:** `Mode::Live`, [TQ-101](TQ-101-cross-principal-privacy-sse-leak.md)

## 1. Bottom Line

In `Mode::Live`, `server.rs` mounts all SQLite-backed room/memory/service/disclosure routers and starts `EventDispatcher` publishing into `services.sse`, **but skips mounting `crate::sse::router(auth, sse)`**. Instead, `GET /api/v1/rooms/{room_id}/events` routes solely to `live_night_wire::live_room_events`, which reads only the Night Wire sidecar `LiveEventLog`. Every durable SQLite room, message, turn, membership, memory, disclosure, and deletion event is silently dropped in live mode.

## 2. Verified Evidence

- `crates/terminalq-api/src/server.rs:1066-1077`:
  ```rust
  if let Some(live_nw) = live_night_wire {
      app = app.merge(crate::live_night_wire::router(auth, live_nw));
  } else {
      app = app.merge(crate::submission::router(...));
      if let Some(sse) = sse {
          app = app.merge(crate::sse::router(auth, sse));
      }
  }
  ```
- `crates/terminalq-api/src/live_night_wire.rs:599, 1555-1565`: `live_room_events` subscribes strictly to `state.service.portfolio.event_log().await`.
- `crates/terminalq-api/src/server.rs:263-267`: `EventDispatcher` is still started unconditionally in `Mode::Live`, draining into an unmounted `SseService` with zero subscribers.

## 3. Root Cause & Impact

When `live_night_wire.is_some()`, a mutually exclusive `if/else` replaced the durable SQLite SSE route for **all** rooms instead of multiplexing live Night Wire sidecar rooms and durable SQLite rooms. Live-mode users cannot stream events for any regular room or privacy update.

## 4. Where to Adjust Code

- `crates/terminalq-api/src/server.rs` -> `router_with_components` -> unify `GET /api/v1/rooms/{room_id}/events` dispatch so live Night Wire rooms serve their sidecar event stream (or persist to the unified `durable_events` log!) and all durable SQLite rooms serve the unified owner-filtered SSE stream (`TQ-101`).
- Ensure `EventDispatcher` never spins against an unreachable `SseService`.

## 5. Acceptance Criteria & Verification

- [ ] Build the router in `Mode::Live`, create a durable SQLite room, subscribe to `GET /api/v1/rooms/{room_id}/events`, post a message and revoke a service, and assert committed durable events arrive over SSE.
- [ ] Confirm live Night Wire room events continue streaming without regression.
