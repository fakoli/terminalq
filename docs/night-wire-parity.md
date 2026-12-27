# Night Wire Visual Parity, Interaction, Accessibility, and Reflow Qualification

This document defines the automated browser qualification contract for the
Night Wire five-agent finance desk (`PRD-terminalq-06-night-wire`, requirements
`R016` and `R017`, task `T612`).

Every browser test in this suite runs against a **real authenticated synthetic
`tq` backend** bound to an ephemeral `127.0.0.1` loopback port with a real
one-time bootstrap handoff and `HttpOnly; SameSite=Strict; Path=/api/v1`
session cookie. Mock Service Worker (`msw`), Playwright `page.route()`
interception, and external network requests are strictly prohibited.

## Running the Qualification Suite

Run the complete E2E qualification gate (both foundation qualification and the
unmasked Night Wire v2 parity + live interactive suites) from the repository root:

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
| Visual parity, axe, reduced motion, reflow | `apps/web/e2e/night-wire-parity.spec.ts` | Unmasked fold-geometry and token audit (`masthead.y === 0`, hidden ready `#terminalq-runtime-status`, visible `PRIVACY [N]` drawer, collapsed `@desk` threads, 1-line mandate, 3 ledger rows `<= 900px`, mobile `<= 108px` composer & `>= 36px` touch targets), 5-state unmasked PNG baseline parity, `@axe-core/playwright` WCAG 2.2 AA, keyboard walkthrough, `prefers-reduced-motion: reduce`, and `320px` reflow. |
| Live backend interactive journeys | `apps/web/e2e/night-wire-interactions.spec.ts` | Full `3×3` scenario × risk-band matrix, non-destructive re-briefing + row-aligned delta table, collapsed thread toggle preservation (`D001`), `D004` conditional auto-scroll jump pill, no-op mandate saves, book prefill, presentation-only roster filter + `Escape`, `/` focus, `@mention` autocomplete/preview, disclosures, full ledger toggle, honest scope fallback, and live multi-room creation + message send. |
| Committed baselines & manifest | `apps/web/e2e/night-wire-baselines/` | Five unmasked Chromium PNG baselines (`1440×900` default, `1440×900` thread-expanded, `1440×900` privacy-drawer, `1120×800`, `390×844`) and SHA-256 `manifest.json` with zero masked selectors (`D003`). |
| Token & contrast verification | `apps/web/tests/nightwire/contrast-tokens.test.ts` | Parses `docs/provenance/DESIGN.md` and `apps/web/src/nightwire/tokens.css`, verifies every foreground/background text pair meets `>= 4.5:1`, verifies flat geometry across all Night Wire CSS modules, and validates `manifest.json` against the PNGs on disk. |

## Visual Parity Viewports and Baseline Policy

All screenshot assertions pin `maxDiffPixelRatio: 0.005` (`<= 0.5%` perceptual
pixel diff), `animations: "disabled"`, `caret: "hide"`, and
`updateSnapshots: "none"`.

| State / Viewport | Layout Contract | Committed Unmasked Baseline |
| --- | --- | --- |
| `1440×900` (default) | Three-column desktop (`236px \| minmax(0,1fr) \| 290px`), flush `y = 0` `46px` `#E89842` masthead with visible `PRIVACY [N]`, hidden ready `#terminalq-runtime-status`, `DESK` / `ROOMS` / `+ NEW` rail, header `PINNED` jump pill, `24px` Spectral lede, default-collapsed `@desk` specialist thread bar above `askTop`, single-line mandate, book + cap flag, and all 3 ledger rows + toggle + disclaimer `<= 900px`. | `apps/web/e2e/night-wire-baselines/night-wire-1440x900-chromium.png` |
| `1440×900` (thread-expanded) | Desktop `1440×900` with the `@desk` specialist thread expanded inline along the signature amber rail (`aria-expanded="true"`), exposing `MARA` source/query controls and `VIGIL` dissent. | `apps/web/e2e/night-wire-baselines/night-wire-1440x900-thread-expanded-chromium.png` |
| `1440×900` (privacy-drawer) | Desktop `1440×900` with the room-scoped 4-tab `Privacy, Memory & Services` drawer (`SERVICES`, `MEMORY`, `ROOM PRIVACY`, `EXPORTS & PURGE`) open on `ROOM PRIVACY`. | `apps/web/e2e/night-wire-baselines/night-wire-1440x900-privacy-drawer-chromium.png` |
| `1120×800` | Intermediate three-column (`204px \| minmax(0,1fr) \| 262px`), `21px` Spectral lede, zero horizontal overflow. | `apps/web/e2e/night-wire-baselines/night-wire-1120x800-chromium.png` |
| `390×844` | Conversation-first mobile stack (`wire → desk → side`), flush `y = 0` `40px` single-line masthead with visible `PRIVACY [N]` (subtitle, session ID, and clock hidden), `<= 108px` (`96px` target) sticky composer, `>= 36px` touch targets, zero horizontal overflow. | `apps/web/e2e/night-wire-baselines/night-wire-390x844-chromium.png` |
| `960×720` & `320×844` reflow | Compact three-column geometry check at `960×720` plus WCAG 1.4.10 reflow across ready, expanded thread + `<pre>` query block + full ledger, and honest scope-sheet states (`documentElement.scrollWidth <= clientWidth`). | Verified programmatically in `night-wire-parity.spec.ts` |

### Unmasked Visual Parity (`D003`)

All five committed PNG baselines are captured and compared **completely
unmasked** (`masked_ephemeral_selectors: []` in `manifest.json`, zero `mask`
locators passed to `toHaveScreenshot`). Real session IDs (`ses_<hex>`) are
verified in the DOM and remain visible in the screenshots; ephemeral hex digits
stay well below the strict `0.5%` perceptual pixel diff ceiling while real
layout, typography, masthead, fold, and drawer regressions fail loudly.

### Updating Committed Baselines

Never enable silent snapshot updates in `night-wire.playwright.config.ts`.
After an intentional, reviewed visual change:

1. Regenerate the five unmasked PNGs explicitly against the live synthetic backend:

   ```bash
   cd apps/web
   npx playwright test -c e2e/night-wire.playwright.config.ts e2e/night-wire-parity.spec.ts --update-snapshots
   ```

2. Visually inspect every updated PNG under `apps/web/e2e/night-wire-baselines/`.
3. Update `bytes` and `sha256` entries in `apps/web/e2e/night-wire-baselines/manifest.json`.
4. Re-run both `npm --prefix apps/web test -- tests/nightwire/contrast-tokens.test.ts`
   and the full Playwright suite without `--update-snapshots`.

## Interactive Matrix and Behavioral Coverage

`apps/web/e2e/night-wire-interactions.spec.ts` executes every scenario × risk-band
cell against the live synthetic Rust server (`D001`, `D004`, `D008`):

| Scenario | Conservative (`10%` cap) | Balanced (`15%` cap) | Active (`22%` cap) |
| --- | --- | --- | --- |
| `AAPL · earnings` (`str_aapl_earnings`) | `CAP NOW` (`$14,750`) | `HOLD & TRIM` (`$8,650`) | `HOLD THROUGH` (`no forced trim`, `re-check 07 Jan`, cap still `over` by `0.1 pts`) |
| `Portfolio drift` (`str_portfolio_drift`) | `CAP, THEN REBALANCE` (`$11,200 to BND + cap at 10%`) | `REBALANCE` (`$11,200`) | `TOLERATE DRIFT` (`trim only above 96%`) |
| `NVDA · the print` (`str_nvda_print`) | `HOLD · NO ADD` (`no change · 8.0% weight`) | `HOLD THROUGH PRINT` (`no change · 8.0% weight`) | `HOLD · ADD AFTER` (`add only after guide`) |

Additional live interactive assertions:

- **Non-destructive re-briefing (`D004`):** Effective `PATCH /api/v1/rooms/room_night_wire/mandate`
  updates increment the briefing version, preserve prior briefings in
  `BriefingHistoryBar`, render the `Compare vN` drawer with preserved verdict
  and dispatch counts, and support switching to a superseded version and back.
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
- **Provenance disclosures & conflict-first ledger (`D005`):** Source chips
  expand blue-ruled evidence boxes, `Show query` toggles `<pre>` query blocks,
  and the Ledger shows the flagged conflict row within the initial 3 rows before
  `Show full ledger` expands all entries.
- **Honest scope fallback (`D007`):** Unmatched free-form prompts return
  `status: "unsupported"` with `lede: null`, `dispatches: []`, `artifact_ids: []`,
  and a structured scope sheet card naming the authored scenarios without
  fabricating market claims.

## Accessibility, Contrast, and Reduced Motion

- **Contrast tokens (`contrast-tokens.test.ts`):** Every foreground/background
  text pair from `docs/provenance/DESIGN.md` (including alpha-composited dissent
  tints) is verified `>= 4.5:1`; the non-text `watching` indicator meets
  `>= 3.0:1` (WCAG 1.4.11).
- **Automated WCAG 2.2 AA (`@axe-core/playwright`):** Runs tags `wcag2a`,
  `wcag2aa`, `wcag21a`, `wcag21aa`, and `wcag22aa` with `0` violations across
  desktop ready, expanded disclosures + filtered roster, re-briefed comparison
  drawer, honest scope sheet, and mobile `390×844` states.
- **Keyboard & focus preservation:** Tab traversal verifies `>= 2px` visible
  focus rings on the skip link, roster buttons, ask input (`/`), submit button,
  and mandate select, and proves focus is preserved across roster filters,
  `Escape` reset, and live mandate re-briefing updates.
- **Reduced motion (`prefers-reduced-motion: reduce`):** Verifies dispatch
  filing animations, blur-in filters, transitions, smooth scrolling, and mandate
  status flash animations are suppressed.
