# TQ-101: Orphaned `AuthorizedPrivacySseService` & Cross-Principal Privacy Event Leak in Synthetic Mode

- **Severity:** `Critical`
- **Category:** `Security` / `Integration Gap`
- **Status:** `Open`
- **Area:** `crates/terminalq-api`, `crates/terminalq-store`
- **Discovered By:** `API, Auth & SSE Auditor` (`77229e55-2769-4b85-b03c-7a9589da7273`)
- **Related:** PRD-04 privacy isolation, `contracts/events.yaml` (`service.revoked`, `disclosure.*`, `memory.updated`, `deletion.progressed`)

## 1. Bottom Line

In `Mode::Synthetic`, `server.rs` wires memory, services, disclosures, and deletion routes to an **orphaned** `AuthorizedPrivacySseService` that is never mounted on any HTTP route, while mounting the unfiltered `crate::sse::SseService` for `GET /api/v1/rooms/{room_id}/events`. As a result, owner-only privacy events persisted to `durable_events` are broadcast to **every room member** (both live and on `Last-Event-ID` replay), while revocation watermarks and `reset(authorization_changed)` never reach live subscribers.

## 2. Verified Evidence

- `crates/terminalq-api/src/server.rs:1010-1015` attaches `services_disclosure_state.sse().clone()` (`AuthorizedPrivacySseService`) to `memory_state` and `privacy_lifecycle_state`.
- `crates/terminalq-api/src/server.rs:1038` mounts `crate::services_disclosure_routes::router(services_disclosure_state)` (REST only — **not** `authorized_sse_router` or `router_with_authorized_sse`).
- `crates/terminalq-api/src/server.rs:1074-1076` mounts `crate::sse::router(auth, sse)` using `crate::sse::SseService` when `live_night_wire.is_none()`.
- `crates/terminalq-api/src/sse.rs:661-770` (`EventHub::publish`) handles `room.expired` and `member.removed`, but performs **zero** owner-only filtering on `PRIVACY_DURABLE_EVENT_TYPES` (`service.revoked`, `disclosure.requested`, `disclosure.resolved`, `memory.updated`, `deletion.progressed`).
- `crates/terminalq-store/src/events.rs:501-556, 583-610` (`replay_page_at`, `committed_range`) return persisted privacy events without filtering by `payload.owner_principal_id`.

## 3. Root Cause & Impact

Two incompatible SSE hubs exist side by side:
1. `AuthorizedPrivacySseService` has zero subscribers, so `publish_authorized`, `notify_service_revoked`, and `signal_authorization_changed` are dead no-ops.
2. `crate::sse::SseService` receives all `durable_events` via `EventDispatcher` and serves reconnect replays without checking `payload.owner_principal_id`, leaking other principals' owner-only metadata (`owner_principal_id`, `requester_bot_id`, `content_sha256`, `target_id_digest`) and missing revocation resets.

*(Note: compound bug with [TQ-109](TQ-109-event-store-drops-privacy-events.md) — once `EventStore::decode_event` stops dropping privacy events, this cross-principal leak immediately activates for every shared room! Fix both together.)*

## 4. Where to Adjust Code

- `crates/terminalq-api/src/server.rs` -> `router_with_components` -> consolidate onto a single authorized SSE hub mounted at `GET /api/v1/rooms/{room_id}/events` rather than creating a second unmounted `AuthorizedPrivacySseService`.
- `crates/terminalq-api/src/sse.rs` -> `EventHub::publish` (and subscriber auth checks) -> enforce owner-only delivery for all 5 `PRIVACY_DURABLE_EVENT_TYPES` using `payload.owner_principal_id`, and emit `reset(reason: "authorization_changed")` plus durable revocation watermark tracking on `service.revoked`.
- `crates/terminalq-store/src/events.rs` -> `replay_page_at` -> filter privacy event rows strictly to the authenticated `owner_principal_id`.
- `crates/terminalq-api/src/services_disclosure_routes.rs` -> `ServicesDisclosureState` -> reuse the single mounted SSE service instead of constructing an isolated hub.

## 5. Acceptance Criteria & Verification

- [ ] Two-member room test (owner + non-owner reader) in `Mode::Synthetic`: trigger `service.revoked`, `disclosure.requested`, `memory.updated`, and `deletion.progressed`.
- [ ] Assert non-owner receives **zero** owner-only privacy events live and via `Last-Event-ID: 0` replay.
- [ ] Assert owner receives all 5 event types in order with zero spurious `SequenceGap` resets.
- [ ] Assert revoking a service sends `reset` with `reason: "authorization_changed"` to affected active SSE streams.
- [ ] Run `cargo test --locked -p terminalq-api --test sse_tdd --test services_disclosure_api_tdd --test deletion_api_tdd`.
