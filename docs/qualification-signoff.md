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
   `960`, and `390` CSS px viewports plus `320` CSS px reflow. Before updating either
   `apps/web/e2e/responsive-visual.spec.ts-snapshots/` or
   `apps/web/e2e/night-wire-baselines/`, have an independent reviewer inspect
   the actual unmasked PNGs and resolve any visual holds. Matching pixels
   establish repeatability only. Each entry below must record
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
| `night-wire-1440-chromium.png` | Saved briefing on the new three-column desktop with one session disclosure and a draft-only composer | approved | fakoli | 2026-12-29 | T513 (`apps/web/tests/screenshot-policy.test.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |
| `night-wire-960-chromium.png` | Compact saved view with a readable participant list, narrow brief and inspector | approved | fakoli | 2026-12-29 | T513 (`apps/web/tests/screenshot-policy.test.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |
| `night-wire-390-chromium.png` | Phone saved briefing with a collapsed rationale and explicit draft-only status | approved | fakoli | 2026-12-29 | T513 (`apps/web/tests/screenshot-policy.test.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |
| `night-wire-1440x900-chromium.png` | Quiet workspace with the question, signed decision, visible dissent, source links and portfolio | approved | fakoli | 2026-12-29 | T612 / T513 (`apps/web/e2e/night-wire-parity.spec.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |
| `night-wire-1440x900-thread-expanded-chromium.png` | First specialist in view, open chevron points up and the signed objection stays in context | approved | fakoli | 2026-12-29 | T612 / T513 (`apps/web/e2e/night-wire-parity.spec.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |
| `night-wire-1440x900-privacy-drawer-chromium.png` | Room-scoped privacy panel with policy, memory and sharing choices | approved | fakoli | 2026-12-29 | T612 / T513 (`apps/web/e2e/night-wire-parity.spec.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |
| `night-wire-1120x800-chromium.png` | Compact desktop with the thread control and full disclaimer in view | approved | fakoli | 2026-12-29 | T612 / T513 (`apps/web/e2e/night-wire-parity.spec.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |
| `night-wire-390x844-chromium.png` | Phone decision, dissent, sources and replies above the dock with Read full analysis closed | approved | fakoli | 2026-12-29 | T612 / T513 (`apps/web/e2e/night-wire-parity.spec.ts`, `maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`) |

## Quiet professional workspace review

The owner selected direction B and the phone disclosure on 2026-12-28.
The independent Impeccable finish reviewer inspected all eight unmasked
Chromium images and held the expanded thread. The first review also
flagged tool identifiers wrapping in the inspector and text glyphs in
plugin actions. After correction, open disclosures point up, tool IDs have
separate lines and add actions use the shared icon. The review packet also
records the owner-selected design and phone behavior.

On 2026-12-29 UTC the reviewer returned `ship` for those four corrections.
Only the expanded thread PNG changed in the second set. The owner approved
all eight exact images as `fakoli` before installation. The SHA-256 of the
eight filename-sorted `sha256sum` lines (basenames only, LF endings) is
`27bb73eed489b7f541e281508b8edd89e87a16e90a20bc025c84eff4bbed31d2`.
This approval covers the visual baselines. All four manual assistive
technology walkthroughs remain pending.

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
