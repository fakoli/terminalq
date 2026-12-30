# Night Wire Visual Parity, Interaction, Accessibility, and Reflow Qualification

This document defines the automated browser qualification contract for the
Night Wire five-agent finance desk (`PRD-terminalq-06-night-wire`, requirements
`R016` and `R017`, task `T612`). The current [visual system](../DESIGN.md) governs the appearance
of both Night Wire and the saved briefing. The design archive is read-only.

Night Wire parity uses a **real authenticated synthetic
`tq` backend** bound to an ephemeral `127.0.0.1` loopback port with a real
one-time bootstrap handoff and `HttpOnly; SameSite=Strict; Path=/api/v1`
session cookie. Mock Service Worker (`msw`), Playwright `page.route()`
interception, and external network requests are strictly prohibited.

The main Playwright project also covers [workspace accounts](../apps/web/e2e/native-accounts.spec.ts).
It enrolls a temporary owner and signs three independent browser contexts
into the same synthetic service. It checks sign-in, consent, room roles,
draft separation, revocation and restart. A separate launcher journey
checks that new rooms appear without stealing focus or the active room.
These tests exercise the browser and server together. They do not approve
live feeds, visual changes, release promotion or human screen-reader checks.

## Running the Qualification Suite

Run the complete E2E qualification gate (both foundation qualification and the
unmasked Night Wire v2 parity and interactive suites) from the repository root:

```bash
npm --prefix apps/web run typecheck
npm --prefix apps/web test -- tests/nightwire/contrast-tokens.test.ts
./scripts/test-e2e
```

Or run the isolated Night Wire Playwright configuration directly:

```bash
cd apps/web
npx playwright test -c e2e/night-wire.playwright.config.ts e2e/night-wire-parity.spec.ts e2e/night-wire-interactions.spec.ts
```

`apps/web/e2e/night-wire.playwright.config.ts` resolves the compiled `tq` binary
from `TERMINALQ_TQ_BIN` when set, or performs an incremental
`cargo build --locked --offline --bin tq` once per Playwright worker so shared
`CARGO_TARGET_DIR` caches always serve the current checkout's embedded web
assets, and resolves the local Chromium executable automatically.

## Isolation from Foundation Qualification (`T512` / `T513`)

Night Wire qualification is isolated in dedicated files so it never collides
with `apps/web/playwright.config.ts` or the foundation snapshots under
`apps/web/e2e/responsive-visual.spec.ts-snapshots/`:

| Surface | Path | Responsibility |
| --- | --- | --- |
| Playwright config & backend launcher | `apps/web/e2e/night-wire.playwright.config.ts` | Isolated config (`maxDiffPixelRatio: 0.005`, `updateSnapshots: "none"`, `trace: "off"`) plus real synthetic `tq` bootstrap helper. |
| Visual parity, axe, reduced motion, reflow | `apps/web/e2e/night-wire-parity.spec.ts` | First viewport and token checks, five unmasked comparisons, WCAG 2.2 AA axe scans, reduced motion, keyboard operation and 320px reflow. Includes an unsent first draft, room chat, inspector, bot settings, mobile plugin names and focus return. |
| Live backend interactive journeys | `apps/web/e2e/night-wire-interactions.spec.ts` | Full `3×3` scenario × risk-band matrix, non-destructive re-briefing + row-aligned delta table, collapsed thread toggle preservation (`D001`), `D004` conditional auto-scroll and New reply action, no-op mandate saves, book prefill, presentation-only roster filter + `Escape`, `/` focus, `@mention` autocomplete/preview, disclosures, full ledger toggle, honest scope fallback, and live multi-room creation + message send. |
| Committed baselines & manifest | `apps/web/e2e/night-wire-baselines/` | Five unmasked Chromium PNG baselines (`1440×900` default, `1440×900` thread-expanded, `1440×900` privacy-drawer, `1120×800`, `390×844`) and SHA-256 `manifest.json` with zero masked selectors (`D003`). |
| Token & contrast verification | `apps/web/tests/nightwire/contrast-tokens.test.ts` | Parses root `DESIGN.md` and `apps/web/src/nightwire/tokens.css`, verifies every foreground/background text pair meets `>= 4.5:1`, verifies flat geometry across all Night Wire CSS modules, and validates `manifest.json` against the PNGs on disk. |

## Visual Parity Viewports and Baseline Policy

All screenshot assertions pin `maxDiffPixelRatio: 0.005` (`<= 0.5%` perceptual
pixel diff), `animations: "disabled"`, `caret: "hide"`, and
`updateSnapshots: "none"`.

| State / Viewport | Layout Contract | Committed Unmasked Baseline |
| --- | --- | --- |
| `1440×900` (default) | A 68px white header at the top, 245px desk and 347px inspector frame the conversation. The 25px Lato brief, decision, dissent, sources and closed thread fit above the composer. The inspector shows the mandate, portfolio, cap warning, first three ledger rows, toggle and disclaimer. | `night-wire-1440x900-chromium.png` |
| `1440×900` (thread-expanded) | Opening replies brings the first specialist into view. Check MARA’s sources, query controls, VIGIL’s dissent and the upward disclosure icon. | `night-wire-1440x900-thread-expanded-chromium.png` |
| `1440×900` (privacy-drawer) | Open Privacy on Room privacy. Verify scope, revision and navigation to Services, Memory and Exports & deletion. Escape returns to the trigger. | `night-wire-1440x900-privacy-drawer-chromium.png` |
| `1120×800` | A 207px desk and 268px inspector leave room for the 25px heading and complete thread trigger. The disclaimer fits. | `night-wire-1120x800-chromium.png` |
| `390×844` | A two-row 102px header, full-width conversation and 23px heading. Read full analysis starts closed. Decision, signed dissent, sources and thread stay above the dock. Menu actions open the rails and privacy. | `night-wire-390x844-chromium.png` |
| `960×720` and `320×844` | Verify compact columns at 960px. At 320px check the phone reading order, disclosure, query, ledger, privacy, scope sheet, chat and bot controls without horizontal page scrolling. The phone composer is at most 108px high. Its field, send button and example targets are at least 36px high. | Programmatic checks |

### Unmasked comparison and approval (D003 and D005)

The five PNGs in `apps/web/e2e/night-wire-baselines/` and three saved-view PNGs
in `apps/web/e2e/responsive-visual.spec.ts-snapshots/` are unmasked. The
authenticated session handle is asserted in Session details. Nothing is
removed from the DOM to stabilize an image.

1. With updates disabled, collect Playwright’s actual PNGs outside the baseline
   directories. Check each view against the approved design, including content,
   reading order, disclosure state, line breaks, controls and the fold.
2. An independent reviewer must inspect the unmasked captures. Fix material
   issues and submit fresh captures for review. Obtain named human approval
   for the exact files and record it in [the sign-off log](qualification-signoff.md).
3. Only then copy the reviewed bytes into the matching baseline paths. Update
   `bytes` and `sha256` for the five Night Wire entries in `manifest.json`.
4. Run the contrast and manifest tests and both browser suites with updates
   disabled. A passing pixel comparison measures stability. It cannot establish
   that a design is readable or that the release is approved.

## Interactive Matrix and Behavioral Coverage

`apps/web/e2e/night-wire-interactions.spec.ts` executes every scenario × risk-band
cell against the running synthetic Rust server (`D001`, `D004`, `D008`):

| Scenario | Conservative (`10%` cap) | Balanced (`15%` cap) | Active (`22%` cap) |
| --- | --- | --- | --- |
| `AAPL · earnings` (`str_aapl_earnings`) | `CAP NOW` (`$14,750`) | `HOLD & TRIM` (`$8,650`) | `HOLD THROUGH` (`no forced trim`, `re-check 07 Jan`, cap still `over` by `0.1 pts`) |
| `Portfolio drift` (`str_portfolio_drift`) | `CAP, THEN REBALANCE` (`$11,200 to BND + cap at 10%`) | `REBALANCE` (`$11,200`) | `TOLERATE DRIFT` (`trim only above 96%`) |
| `NVDA · the print` (`str_nvda_print`) | `HOLD · NO ADD` (`no change · 8.0% weight`) | `HOLD THROUGH PRINT` (`no change · 8.0% weight`) | `HOLD · ADD AFTER` (`add only after guide`) |

Additional synthetic interaction checks

- **Non-destructive re-briefing (`D004`):** Effective `PATCH /api/v1/rooms/room_night_wire/mandate`
  updates increment the briefing version, preserve prior briefings in
  `BriefingHistoryBar`, show prior and revised values together with
  preserved verdicts and dispatch counts, and support switching to a superseded version and back.
- **No-op mandate save (`D004`):** Submitting an unchanged `{ risk_band, horizon, coverage }`
  returns `changed: false`, `rebrief_status: "unchanged"`, and emits no new
  briefing version or room revision.
- **Book prefill:** Clicking a holding row or symbol button prefills
  `Brief the desk on {SYMBOL}.` and focuses `#nightwire-ask-input` without
  auto-submitting.
- **Separated filtering vs. addressing (`D010`):** Desk rail clicks and `Escape`
  filter dispatches strictly client-side with zero `/api/v1/` requests while
  keeping authoritative server counts intact and preserving ask draft text.
  Pressing `/` focuses `#nightwire-ask-input`, and `@risk @macro` populates
  `addressed_principal_ids: ["prn_vigil_bot", "prn_mara_bot"]` independently of
  the active roster filter.
- **Provenance disclosures & conflict-first ledger (`D005`):** Source controls
  expand inline evidence, `Show query` toggles `<pre>` query blocks,
  and the Ledger shows the flagged conflict row within the initial 3 rows before
  `Show full ledger` expands all entries.
- **Honest scope fallback (`D007`):** Unmatched free-form prompts return
  `status: "unsupported"` with `lede: null`, `dispatches: []`, `artifact_ids: []`,
  and a structured scope sheet card naming the authored scenarios without
  fabricating market claims.

## Accessibility, Contrast, and Reduced Motion

- **Contrast tokens (`contrast-tokens.test.ts`):** Every foreground/background
  text pair from the root `DESIGN.md` (including alpha-composited dissent
  tints) is verified `>= 4.5:1`; the non-text `watching` indicator meets
  `>= 3.0:1` (WCAG 1.4.11).
- **Automated WCAG 2.2 AA (`@axe-core/playwright`):** Runs tags `wcag2a`,
  `wcag2aa`, `wcag21a`, `wcag21aa`, and `wcag22aa` with `0` violations across
  desktop ready, expanded disclosures + filtered roster, re-briefed comparison
  table, scope sheet, phone brief, room chat, inspector, privacy and bot settings.
- **Keyboard & focus preservation:** Tab traversal verifies `>= 2px` visible
  focus rings on the skip link, roster buttons, ask input (`/`), submit button,
  and mandate select, and proves focus is preserved across roster filters,
  `Escape` reset, and live mandate re-briefing updates.
- **Reduced motion (`prefers-reduced-motion: reduce`):** Verifies dispatch
  filing animations, blur-in filters, transitions, smooth scrolling, and mandate
  status flash animations are suppressed.
