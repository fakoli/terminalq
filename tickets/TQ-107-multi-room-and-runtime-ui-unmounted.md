# TQ-107: Multi-Room, Runtime, Tool Receipt & Approval UI Suite Built but Unmounted from `main.tsx`

- **Severity:** `High`
- **Category:** `UX/Reachability` / `Integration Gap`
- **Status:** `Open`
- **Area:** `apps/web/src`
- **Discovered By:** `Frontend Architecture & State Auditor` (`4029478f-8802-4796-a98f-4e0de0e4c717`), `Mockup & Design Parity Auditor` (`ed81714c-d859-4ae8-a7e0-b82ee00df49f`)
- **Related:** `docs/astra-review/02-room-ux.md`, [MOCKUP-PARITY-GAPS.md](MOCKUP-PARITY-GAPS.md), PRD-02 / PRD-03

## 1. Bottom Line

The entire multi-room and runtime UI suite exists on disk with Vitest unit tests, yet has **zero imports** from `main.tsx`, `App.tsx`, `TerminalQApp.tsx`, or `NightWireWorkspace.tsx`. Users visiting `/` in `tq start` are locked into a single `night_wire` desk view and cannot switch rooms, create/invite rooms, search/pin messages, inspect bot capabilities, view tool receipts, see attributed handoffs, or approve runtime tool calls.

## 2. Verified Evidence

- `apps/web/src/main.tsx:11-15` renders only `<App productName="TerminalQ" />`.
- `apps/web/src/App.tsx:917-940` mounts only `<TerminalQApp />` + `<AppPrivacyController />`.
- `apps/web/src/TerminalQApp.tsx:157-197` renders only `<NightWireWorkspace />` or `<NightWireShell />`.
- Import-graph search across `apps/web/src/` finds `[]` importers for:
  - Components: `RoomsWorkspaceLayout.tsx`, `RoomsRail.tsx`, `RoomComposer.tsx`, `RoomInspector.tsx`, `MessageThreadList.tsx`, `HandoffCard.tsx`, `TurnActivityBar.tsx`, `RebriefComparison.tsx`, `RoomCreateDialog.tsx`, `RoomInviteDialog.tsx`, `RoomSearchPinsPanel.tsx`, `BotCapabilityBadge.tsx`, `ToolApprovalCard.tsx`, `ToolReceiptCard.tsx`.
  - Hooks: `useRoomsWorkspace.ts`, `useRuntimeControls.ts`, `useRoomStream.ts`, `useDeskSnapshot.ts`.
- `apps/web/e2e/` specs visit only `/` with zero assertions covering any multi-room or runtime component.

## 3. Root Cause & Impact

Individual PRD-02/PRD-03 frontend tasks built standalone, well-tested components without completing top-level shell routing inside `TerminalQApp.tsx`. The shipped product feels single-desk rather than the multi-bot, multi-room workspace defined in `README.md` and `docs/astra-review/02-room-ux.md`.

## 4. Where to Adjust Code

- `apps/web/src/TerminalQApp.tsx` -> `TerminalQAppView` -> add workspace view/room routing mounting `RoomsWorkspaceLayout` (backed by `useRoomsWorkspace`, `useRoomStream`, `RoomCreateDialog`, `RoomInviteDialog`) for multi-room navigation and `general` rooms, preserving the Night Wire shell aesthetic.
- `apps/web/src/nightwire/NightWireWorkspace.tsx` -> integrate `ToolReceiptCard`, `ToolApprovalCard`, `HandoffCard`, and `BotCapabilityBadge` into dispatch cards and `DeskRail` selection drawer so Night Wire rooms also gain PRD-03 observability and approval flows.
- `apps/web/e2e/` -> add Playwright journeys booting `tq start --mode synthetic` covering room creation, switching, draft preservation, bot capability inspection, and receipt viewing.

## 5. Acceptance Criteria & Verification

- [ ] From `/` in `tq start --mode synthetic`, a user can open the room switcher, create a room, invite/inspect a bot, switch back to `Night Wire` without losing unsent drafts, and view tool receipts/approvals.
- [ ] Zero horizontal overflow across `1440×900`, `960×720`, `390×844`, and `320px` reflow.
- [ ] `npm --prefix apps/web run typecheck && npm --prefix apps/web test && npm --prefix apps/web run build` and new Playwright E2E spec pass.
- [ ] Rebuild embedded `crates/terminalq-api/assets/web/` (`TQ-103`).
