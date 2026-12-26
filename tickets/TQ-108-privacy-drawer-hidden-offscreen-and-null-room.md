# TQ-108: Privacy, Services & Deletions Drawer Hidden Off-Screen (`left: -9999px`) with `privacyRoomId = null`

- **Severity:** `High`
- **Category:** `UX/Reachability` / `A11y`
- **Status:** `Open`
- **Area:** `apps/web/src`
- **Discovered By:** `Frontend Architecture & State Auditor` (`4029478f-8802-4796-a98f-4e0de0e4c717`), `Mockup & Design Parity Auditor` (`ed81714c-d859-4ae8-a7e0-b82ee00df49f`)
- **Related:** PRD-04 privacy controls, `docs/astra-review/02-room-ux.md`, [MOCKUP-PARITY-GAPS.md](MOCKUP-PARITY-GAPS.md)

## 1. Bottom Line

Even after rebuilding the stale embedded web bundle (`TQ-103`), the `"Privacy & Memory"` drawer toggle in `App.tsx` is visually hidden off-screen at `left: -9999px; width: 1px; height: 1px;` until keyboard focus lands on it. Worse, `main.tsx` omits `privacyRoomId`, so `AppPrivacyController` defaults to `privacyRoomId = null` — disabling room privacy policy loading, room-scoped filtering, active citations, and causing policy/promote/renew actions to silently return `null`.

## 2. Verified Evidence

- `apps/web/src/App.tsx:187-200` defines `TOGGLE_HIDDEN_STYLE` with `position: "fixed", left: "-9999px", width: "1px", height: "1px", overflow: "hidden"`.
- `apps/web/src/App.tsx:468-478` applies `style={drawerOpen || toggleFocused ? TOGGLE_VISIBLE_STYLE : TOGGLE_HIDDEN_STYLE}`.
- `apps/web/src/main.tsx:11-15` renders `<App productName="TerminalQ" />` without `privacyRoomId`, `roomRevision`, `roomExpiresAt`, or `activeCitations`.
- `apps/web/src/App.tsx:881-889` defaults `privacyRoomId = null`, `activeCitations = []`, `roomRevision = 1`, `roomExpiresAt = null`.
- `apps/web/src/hooks/useMemoryControls.ts:561-563, 1003-1005, 1048-1050, 1107-1109`: skips `getRoomPrivacyPolicy` when `roomId` is null, and `updateRoomPrivacyPolicy` / `promoteTemporaryRoom` / `renewTemporaryRoom` silently execute `if (!targetRoomId) { return null; }`.
- `apps/web/src/hooks/usePrivacyServices.ts:365` drops room filtering on `listDisclosures` when `roomId` is null.

## 3. Root Cause & Impact

Pointer and touch users have zero visible affordance to reach Memory, Services, Disclosures, or Deletions controls, and keyboard users who stumble onto it get a room-disconnected drawer where room-scoped mutations silently no-op.

## 4. Where to Adjust Code

- `apps/web/src/App.tsx` -> `TOGGLE_HIDDEN_STYLE` / `AppPrivacyDrawerInner` -> replace the off-screen toggle with a visible, flat (`0px` radius) Night Wire masthead or rail control (optionally showing pending disclosure/suggestion count badge when `> 0`).
- `apps/web/src/App.tsx` & `apps/web/src/TerminalQApp.tsx` -> lift/share active `roomId`, `roomRevision`, `roomExpiresAt`, and `activeCitations` from `useLastRoom` / `NightWireWorkspace` into `AppPrivacyController`.
- `apps/web/src/hooks/useMemoryControls.ts` -> surface explicit disabled state or error message when room-scoped actions lack a `roomId`, instead of silently returning `null`.

## 5. Acceptance Criteria & Verification

- [ ] At `1440×900` and `390×844`, a visible `"Privacy & Memory"` trigger renders inside the viewport (`width > 0`, `height > 0`, unobstructed) without requiring Tab focus.
- [ ] Clicking the trigger loads `GET /api/v1/rooms/{activeRoomId}/privacy-policy` and room-scoped suggestions/disclosures for the selected room.
- [ ] `@axe-core/playwright` passes WCAG 2.2 AA with drawer closed and open.
- [ ] Add Vitest/Playwright regression tests asserting visible button placement and non-null active `roomId` propagation.
