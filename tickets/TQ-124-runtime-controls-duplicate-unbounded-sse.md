# TQ-124: Duplicated, Unbounded SSE Transport & Infinite Reconnect Loop in `useRuntimeControls.ts`

- **Severity:** `High`
- **Category:** `Bug`
- **Status:** `Open`
- **Area:** `apps/web/src/hooks`
- **Discovered By:** `Frontend Architecture & State Auditor` (`4029478f-8802-4796-a98f-4e0de0e4c717`)
- **Related:** `apps/web/src/api/sse.ts`, PRD-03 runtime stream reliability

## 1. Bottom Line

Instead of reusing the hardened `apps/web/src/api/sse.ts` transport, `useRuntimeControls.ts` implements a bespoke `createFetchRuntimeStreamTransport` with an **unbounded line buffer**, missing `cache: "no-store"` and `Content-Type` validation, ignored SSE `id:` lines, no duplicate-key JSON rejection, missing `reader.cancel()` on close, and an **infinite `50ms`/`250ms` reconnect loop** even on `401`/`403`/`404` or `authorization_changed`. Its `refresh()` also lacks an abort-controller generation check, letting stale responses overwrite newer state.

## 2. Verified Evidence

- `apps/web/src/hooks/useRuntimeControls.ts:902-988`:
  - Line 944: unbounded `buffer += decoder.decode(value, { stream: true })` (no `MAX_SSE_FRAME_BYTES`).
  - Lines 918-935: omits `cache: "no-store"`, `Content-Type: text/event-stream` check, and `parseProblemResponse`.
  - Lines 950-965: ignores `id:`, uses bare `JSON.parse(data)`, and doesn't close stream on `reset`.
  - Lines 983-986: `close()` calls `controller.abort()` without `reader.cancel()`.
- `apps/web/src/hooks/useRuntimeControls.ts:1800-1824`: `onReset` schedules `scheduleReconnect(50)` unconditionally; `onClose` schedules `scheduleReconnect(250)` indefinitely; `onError` discards HTTP status (`status: null`).
- `apps/web/src/hooks/useRuntimeControls.ts:1258-1305` (`refresh`): checks `activeRoomRef.current !== targetRoomId` without checking `loadAbortRef.current !== controller`.

## 3. Root Cause & Impact

Transport duplication diverged from `apps/web/src/api/sse.ts`, introducing memory-exhaustion exposure, leaked stream readers, infinite request storms against revoked/expired sessions, and stale-state races.

## 4. Where to Adjust Code

- `apps/web/src/hooks/useRuntimeControls.ts` -> `createFetchRuntimeStreamTransport` & reconnect callbacks -> delete the bespoke SSE parser and reuse `apps/web/src/api/sse.ts` (`MAX_SSE_FRAME_BYTES`, `reader.cancel()`, `cache: "no-store"`, `Content-Type` verification, `parseProblemResponse`, `Last-Event-ID`).
- Stop reconnecting on `401`/`403`/`404`/`authorization_changed`; add bounded backoff + polling fallback; preserve `ApiResponseError.status`.
- Add `loadAbortRef.current !== controller` guard inside `refresh()`.

## 5. Acceptance Criteria & Verification

- [ ] Unit tests in `apps/web/tests/` verify: (1) `401` after `reset` stops reconnecting immediately; (2) >256 KB frame without `\n\n` fails closed; (3) `close()` calls `reader.cancel()`; (4) out-of-order overlapping `refresh()` keeps the newest result.
- [ ] Run `npm --prefix apps/web run typecheck && npm --prefix apps/web test`.
