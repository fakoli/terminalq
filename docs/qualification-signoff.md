# Browser qualification and visual baseline approval

**Current promotion gate status:** `approved` for the eight visual baselines
listed below. This record covers the visual review only. The candidate
must also pass the automated checks and the applicable
[release evidence requirements](live-verification.md).

On 2026-12-30 the owner (`fakoli`) approved making manual screen-reader
walkthroughs optional. The decision changes the release policy. It supplies
no manual test results.

## Release checks

- **WCAG 2.2 AA** remains the accessibility standard under D007 and R015.
  Run the [browser checklist](accessibility-checklist.md) for keyboard
  operation, focus, reduced motion, contrast, axe and 320px reflow.
- **Visual review** under D005 requires independent inspection of each
  changed, unmasked PNG before replacement. Record the file, reason,
  approving reviewer, date and T513 check. Keep `maxDiffPixelRatio: 0.005`
  and `updateSnapshots: "none"`. A screenshot comparison measures
  repeatability. Reviewers judge the appearance.
- **Fail-closed policy.** Release promotion remains blocked if a required
  automated check is missing, skipped or failed, if visual approval is
  incomplete, or if the images differ from the approved set.

## Optional screen-reader coverage

The four manual combinations are unverified for this release. There is
no human screen-reader prerequisite. When someone performs a walkthrough,
record the candidate, reviewer, date, result and any issues in the
[accessibility checklist](accessibility-checklist.md). Automated checks
and audio recordings cannot establish a manual pass.

| Screen reader | Chromium | Firefox |
| --- | --- | --- |
| macOS VoiceOver | Unverified | Unverified |
| Linux Orca | Unverified | Unverified |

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

**Approved image set** `27bb73eed489b7f541e281508b8edd89e87a16e90a20bc025c84eff4bbed31d2`

The digest is the SHA-256 of the `sha256sum` lines for the PNGs in
`apps/web/e2e/responsive-visual.spec.ts-snapshots/` and
`apps/web/e2e/night-wire-baselines/`, sorted by basename with LF endings.
After independent approval, record the new digest alongside the reviewed
files. A matching digest identifies the reviewed bytes.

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
all eight exact images as `fakoli` before installation.

## Verification

Run the release checks with the candidate browser bundle and executable.

```bash
TERMINALQ_ENFORCE_RELEASE_SIGNOFF=1 npm --prefix apps/web test
./scripts/test-e2e
```

CI sets the same flag for the browser package tests.
`apps/web/tests/a11y-signoff-policy.test.ts` verifies this record against
the committed PNGs and Playwright settings. The release operator also runs
the authenticated browser journeys and retains the candidate evidence.
