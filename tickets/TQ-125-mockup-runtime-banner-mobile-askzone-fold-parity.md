# TQ-125: Night Wire Mockup Parity — Runtime Banner Shift, 30% Mobile Ask Zone, Fold Overflow & Copy/Order Drift

- **Severity:** `High`
- **Category:** `Visual` / `Responsive`
- **Status:** `Open`
- **Area:** `crates/terminalq-api`, `crates/terminalq-finance`, `apps/web/src/nightwire`
- **Discovered By:** `Mockup & Design Parity Auditor` (`ed81714c-d859-4ae8-a7e0-b82ee00df49f`)
- **Related:** [MOCKUP-PARITY-GAPS.md](MOCKUP-PARITY-GAPS.md), `docs/provenance/frontend/mockups/screenshots/{night-wire-desktop.png,night-wire-mobile.png}`, `docs/provenance/DESIGN.md`

## 1. Bottom Line

Side-by-side inspection of the approved Impeccable mockup screenshots vs. the rendered `1440×900` and `390×844` Night Wire baselines reveals **three high-visibility layout defects**:
1. **Top `#terminalq-runtime-status` strip** (`Mode: synthetic Status: ready`) pushes the `100vh` `.nightwire-app` shell down ~28px, breaking flush `y = 0` masthead geometry and clipping bottom rail content on all viewports.
2. **Mobile `390×844` sticky `.nightwire-ask-zone`** consumes ~255px (~30% of the screen), covering `THE MOVE`, `WINDOW`, `DISSENT`, and lede source chips on initial paint.
3. **`1440×900` first-viewport density & copy drift:** Extra framing sentences inflate `ATLAS`'s lede to ~8 lines (clipping `MARA`'s dispatch head to 0 body lines), `Balanced · 15% cap · 10Y · US+DM` wraps onto 2 lines, 2 of 3 `LEDGER` rows + `SHOW FULL LEDGER` fall below the fold, and `FINNHUB EPS differs $0.04` renders **1st** instead of **3rd** as specified by `DESIGN.md`.

## 2. Verified Evidence

- `crates/terminalq-api/src/server.rs:533-544` injects visible `<aside id="terminalq-runtime-status">` above `<div id="root"></div>` even when `status == "ready"`.
- `apps/web/src/styles/global.css:20-35` & `apps/web/src/nightwire/layout.css:21` set `height: 100vh` on `.nightwire-app` (forcing overflow below the fold when the status strip is visible).
- `apps/web/src/nightwire/layout.css:407-411`: `.nightwire-ask-zone { position: sticky; bottom: 0; z-index: 5; }` wraps 3 scenario chips to 2 rows + 3-line keyboard hint on `390×844`.
- `crates/terminalq-finance/src/fixtures/scenarios_matrix.json:4-12, 20, 52-57`: appends `10Y horizon...` and `US + developed...` prose directly into lede body, sets `convened_ms: 69000` (sum vs parallel `0.9s`), and places `FINNHUB EPS differs $0.04` 1st instead of 3rd.
- Minor copy diffs: `opened 09:00 UTC` (`crates/terminalq-store/src/startup.rs:56`) vs `22:41 UTC`; `over cap +7.1 pts` vs `over cap 7.1`; `High confidence` vs `confidence high`; `FILTER · ALL AGENTS` (`apps/web/src/nightwire/LedeCard.tsx:46`) vs `ALL AGENTS`; `Synthetic demo · US+DM coverage · not advice.` vs `Synthetic demo · not advice.`.

## 3. Where to Adjust Code

- `crates/terminalq-api/src/server.rs` -> `web_index()` -> hide visible `#terminalq-runtime-status` when `status == "ready"` (keep `data-mode`/`data-status` attributes, render visibly only when unconfigured/degraded).
- `apps/web/src/nightwire/layout.css` -> `.nightwire-app` -> use `height: 100%;` / `flex: 1 1 auto; min-height: 0;` instead of `100vh`.
- `apps/web/src/nightwire/layout.css` (`@media (max-width: 880px)` / `560px`) & `wire.css` (`.nightwire-ask-hint`) -> compact `.nightwire-ask-zone` on mobile (single horizontally scrollable chip row or collapsible toggle, hide desktop keyboard hints, reduce padding, or keep non-sticky when unfocused).
- `crates/terminalq-finance/src/fixtures/scenarios_matrix.json` -> keep lede body concise (move framing text to tooltip/detail), restore `LOCAL positions` → `FINNHUB quotes` → `FINNHUB EPS differs $0.04` ordering, and review `convened_ms` wall-time semantics.
- `apps/web/src/nightwire/side-rail.css` -> `.nightwire-mandate-status` & vertical padding -> fit status on 1 line and all 3 ledger rows + toggle above the `1440×900` fold.

## 4. Acceptance Criteria & Verification

- [ ] `header.nightwire-masthead` bounding box `y === 0` in ready synthetic mode at `1440×900` and `390×844` (degraded banner still visible without clipping bottom).
- [ ] On `1440×900`, `MARA` headline + >=2 body lines sit above `.nightwire-ask-zone.top`, `.nightwire-mandate-status` fits on 1 line, and all 3 `LEDGER` rows (conflict 3rd) + `SHOW FULL LEDGER` fit without scrolling.
- [ ] On `390×844`, `.nightwire-ask-zone` height `<= 120px` (or unobstructed `.nightwire-verdict` / `.nightwire-dissent-line` on initial paint), `0px` horizontal overflow at `320px`.
- [ ] Rebuild `crates/terminalq-api/assets/web/` and update baselines (`TQ-126`).
