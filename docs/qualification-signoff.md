# Qualification Manual Sign-Off and Visual Baseline Policy

This record tracks the manual accessibility sign-off and visual baseline
approval gates for TerminalQ release candidates (`PRD-terminalq-05-qualification`,
decisions `D005` and `D007`, requirement `R015`, task `T514`).

**Current promotion gate status:** `pending manual sign-off` — promotion is
blocked until all required manual screen-reader checks and visual baseline
approvals below are recorded by human reviewers.

## Release Gate Policy (Fail-Closed)

1. **Formal accessibility standard:** Release candidates must meet **WCAG 2.2 AA**
   (`D007`). Automated axe-core, keyboard, focus, reduced-motion, contrast, and
   `320` CSS px reflow checks run in `apps/web/e2e/accessibility.spec.ts` and
   `apps/web/e2e/responsive-visual.spec.ts` (`T513`).
2. **Manual screen-reader matrix:** Every release candidate requires explicit
   human sign-off across all four assistive-technology combinations:
   - **macOS VoiceOver** with **Chromium**
   - **macOS VoiceOver** with **Firefox**
   - **Linux Orca** with **Chromium**
   - **Linux Orca** with **Firefox**
3. **Visual baseline change approval (`D005`):** Automated responsive visual
   qualification pins `maxDiffPixelRatio: 0.005` (at most `0.5%` perceptual
   pixel diff) and `updateSnapshots: "none"` in `apps/web/playwright.config.ts`,
   enforced by `apps/web/tests/screenshot-policy.test.ts` (`T513`) across `1440`,
   `960`, and `390` CSS px viewports plus `320` CSS px reflow. Every committed
   baseline creation or update under
   `apps/web/e2e/responsive-visual.spec.ts-snapshots/` must record:
   - the baseline filename,
   - a concrete reason for the change,
   - the approving reviewer's identifier,
   - the approval date (`YYYY-MM-DD`), and
   - the `T513` automated check reference.
4. **Fail-closed promotion rule:** If any required screen-reader matrix cell or
   visual baseline approval is missing, marked `pending` / `pending manual sign-off`,
   or uses placeholder reviewer/date values, the policy check fails and release
   promotion remains blocked.

## Manual Screen-Reader Sign-Off Matrix

| Screen Reader | Browser | Status | Reviewer | Date | Notes |
| --- | --- | --- | --- | --- | --- |
| macOS VoiceOver | Chromium | pending manual sign-off | pending | pending | Awaiting manual WCAG 2.2 AA release-candidate walkthrough |
| macOS VoiceOver | Firefox | pending manual sign-off | pending | pending | Awaiting manual WCAG 2.2 AA release-candidate walkthrough |
| Linux Orca | Chromium | pending manual sign-off | pending | pending | Awaiting manual WCAG 2.2 AA release-candidate walkthrough |
| Linux Orca | Firefox | pending manual sign-off | pending | pending | Awaiting manual WCAG 2.2 AA release-candidate walkthrough |

## Visual Baseline Approval Log

| Baseline | Reason | Status | Approving Reviewer | Date | Automated Check Reference |
| --- | --- | --- | --- | --- | --- |
| `night-wire-1440-chromium.png` | Initial 1440px desktop three-column baseline committed in T513 | pending manual sign-off | pending | pending | T513 (`apps/web/tests/screenshot-policy.test.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |
| `night-wire-960-chromium.png` | Initial 960px compact three-column baseline committed in T513 | pending manual sign-off | pending | pending | T513 (`apps/web/tests/screenshot-policy.test.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |
| `night-wire-390-chromium.png` | Initial 390px mobile stacked baseline committed in T513 | pending manual sign-off | pending | pending | T513 (`apps/web/tests/screenshot-policy.test.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |

## Verification

Run the policy verification test suite during development:

```bash
npm --prefix apps/web test
```

Enforce the fail-closed release-promotion gate (fails whenever manual sign-off
or any visual baseline approval is missing or pending):

```bash
TERMINALQ_ENFORCE_RELEASE_SIGNOFF=1 npm --prefix apps/web test
```

`apps/web/tests/a11y-signoff-policy.test.ts` parses this document directly and
enforces the fail-closed promotion gate against `apps/web/playwright.config.ts`.
