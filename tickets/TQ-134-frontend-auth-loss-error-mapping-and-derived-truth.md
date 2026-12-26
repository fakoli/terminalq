# TQ-134: Missing `401`/`403` Auth-Loss Clearing, Misleading `useLastRoom` Error Mapping & `ToolReceiptCard` Derived-Truth Violation

- **Severity:** `Medium`
- **Category:** `Bug` / `Defect`
- **Status:** `Open`
- **Area:** `apps/web/src/hooks`, `apps/web/src/components`
- **Discovered By:** `Frontend Architecture & State Auditor` (`4029478f-8802-4796-a98f-4e0de0e4c717`)
- **Related:** `AGENTS.md` ("Server owns derived truth"), session-expiry hygiene

## 1. Bottom Line

Three subtle frontend state/contract bugs:
1. **`useMemoryControls` & `usePrivacyServices` retain sensitive data after `401`/`403`:** On refresh failure, both hooks set an error banner without clearing previously loaded `memories`, `suggestions`, `deletions`, `roomPrivacyPolicy`, `services`, or `disclosures` (unlike `useRoomStream` and `useNightWireDesk`).
2. **`useLastRoom.ts` bare `fetch()` & wrong error classification:** Omits `cache: "no-store"` and maps HTTP `200` malformed/oversized/schema-drifted snapshot responses to `"unavailable"` (`"The saved room is no longer available."`) instead of `"error"`. *(Dead bare `fetch(` also exists in `useDeskSnapshot.ts:615`.)*
3. **`ToolReceiptCard.tsx` violates server-owns-derived-truth:** `formatUsdMicros` returns `` `0.00 ${currency} (local)` `` when `micros <= 0`, fabricating an execution-locality claim from cost alone (misleading for free-tier, cached, or unmetered remote calls). *(Minor related formatting: `MemoryPanel.tsx:1501,1854` `Math.round(confidence * 100)%`, `DeletionStatusPanel.tsx:685` `Math.ceil(purge_target_seconds / 60)m`.)*

## 2. Verified Evidence

- `apps/web/src/hooks/useMemoryControls.ts:606-616` & `apps/web/src/hooks/usePrivacyServices.ts:394-404`.
- `apps/web/src/hooks/useLastRoom.ts:111-118, 176-182`.
- `apps/web/src/components/ToolReceiptCard.tsx:188-194`.

## 3. Where to Adjust Code

- `apps/web/src/hooks/useMemoryControls.ts` & `usePrivacyServices.ts` -> on `ApiResponseError` status `401`/`403`, clear cached arrays/details/selection IDs and invoke optional `onAuthorizationLost`.
- `apps/web/src/hooks/useLastRoom.ts` -> add `cache: "no-store"` (or route through `createApiClient`) and return `safeState("error", ERROR_NOTICE)` on snapshot parse/size/drift failures.
- `apps/web/src/components/ToolReceiptCard.tsx` -> remove the `(local)` inference; display `0.00 ${currency}` (or a server-supplied locality label verbatim).

## 4. Acceptance Criteria & Verification

- [ ] `401`/`403` refresh clears cached sensitive lists in both memory and privacy-services hooks.
- [ ] HTTP `200` malformed snapshot JSON in `useLastRoom` transitions to `"error"`, not `"unavailable"`.
- [ ] `ToolReceiptCard` with `estimated_cost_micros: 0` and remote egress never renders `"(local)"`.
- [ ] `npm --prefix apps/web run typecheck && npm --prefix apps/web test` pass.
