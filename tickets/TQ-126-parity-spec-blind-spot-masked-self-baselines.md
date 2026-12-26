# TQ-126: `night-wire-parity.spec.ts` Compares Self-Captured Masked Baselines Instead of Mockup Parity

- **Severity:** `High`
- **Category:** `E2E` / `Verification Blind Spot`
- **Status:** `Open`
- **Area:** `apps/web/e2e`
- **Discovered By:** `Mockup & Design Parity Auditor` (`ed81714c-d859-4ae8-a7e0-b82ee00df49f`)
- **Related:** [MOCKUP-PARITY-GAPS.md](MOCKUP-PARITY-GAPS.md), [TQ-125](TQ-125-mockup-runtime-banner-mobile-askzone-fold-parity.md)

## 1. Bottom Line

`apps/web/e2e/night-wire-parity.spec.ts` validates screenshots only against self-captured PNGs of the *already-built* app (`apps/web/e2e/night-wire-baselines/*.png`), never checking mockup geometry or unobstructed-fold visibility. Worse, `manifest.json` masks `.nightwire-session`, `.nightwire-thread-id`, and `.nightwire-session-meta` with opaque `#120F0B` rectangles, baking blank black boxes over the masthead, wire header, and bottom-left footer in every committed baseline image.

## 2. Verified Evidence

- `apps/web/e2e/night-wire-parity.spec.ts:323-330`: `toHaveScreenshot("night-wire-${viewport.name}.png", ...)` compares self-generated captures only.
- `apps/web/e2e/night-wire-baselines/manifest.json:6-10` masks `.nightwire-session`, `.nightwire-thread-id`, and `.nightwire-session-meta` with `maskColor: "#120F0B"`, visibly erasing the session/thread metadata in all 4 PNGs.
- `apps/web/e2e/night-wire-parity.spec.ts:200-213` checks `.nightwire-dispatch` against `window.innerHeight` rather than `.nightwire-ask-zone.top`, letting the sticky ask bar overlap `MARA` (desktop) and `THE MOVE`/`WINDOW`/`DISSENT` (mobile) silently.
- Duplicate legacy snapshot dir `apps/web/e2e/responsive-visual.spec.ts-snapshots/` covers `.nw-*` (`NightWireShell`), separate from `.nightwire-*` (`NightWireWorkspace`).

## 3. Root Cause & Impact

Layout regressions (`TQ-125`) passed all automated checks and became permanently blessed baselines.

## 4. Where to Adjust Code

- `apps/web/e2e/night-wire-parity.spec.ts` -> add explicit layout assertions:
  - `header.nightwire-masthead` top `=== 0` in ready mode.
  - At `1440×900`, `MARA` dispatch head & first body lines end above `.nightwire-ask-zone.top`, and all 3 `.nightwire-ledger-row` elements (including `[data-status="flag"]`) + `.nightwire-ledger-toggle` sit inside the viewport.
  - At `390×844`, `.nightwire-dissent-line` / `.nightwire-verdict` are unobstructed by `.nightwire-ask-zone`.
- `apps/web/e2e/night-wire-baselines/manifest.json` -> use deterministic seeded IDs or text replacement in E2E fixtures (and/or save unmasked review captures separately) so baselines remain visually readable instead of opaque black boxes.

## 5. Acceptance Criteria & Verification

- [ ] `night-wire-parity.spec.ts` fails if `#terminalq-runtime-status` shifts the masthead, if `.nightwire-ask-zone` overlaps the lede/dissent on mobile, or if the 3rd ledger row drops below the `1440×900` fold.
- [ ] Unmasked desktop (`1440×900`) and mobile (`390×844`) captures display session/thread IDs cleanly.
