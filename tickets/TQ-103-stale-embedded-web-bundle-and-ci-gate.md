# TQ-103: Stale Embedded Web Bundle (`assets/web/`) & Missing CI Freshness Gate

- **Severity:** `Critical`
- **Category:** `Integration Gap` / `CI/Build`
- **Status:** `Open`
- **Area:** `crates/terminalq-api/assets/web`, `apps/web`, `.github/workflows/ci.yml`
- **Discovered By:** `Frontend Architecture & State Auditor` (`4029478f-8802-4796-a98f-4e0de0e4c717`), `Contracts, CI, MSRV & Docs Auditor` (`ca6ba5a9-de5c-43ba-a2d1-43a385eb3a95`)
- **Related:** `apps/web/vite.config.ts:13-14`, `crates/terminalq-api/src/server.rs:58-60`

## 1. Bottom Line

`crates/terminalq-api/assets/web/assets/app.js` was last rebuilt at commit `7c6b98e` (`T612`). **22 subsequent commits** updated `apps/web/src/` (landing `T212`, `T213`, `T214`, `T314`, `T412`, `T413`) without rebuilding the checked-in embedded bundle. Any `tq` binary built from `main` (and `night-wire.playwright.config.ts`) serves a stale pre-`T212` frontend missing newly built UI features, and CI never checks bundle freshness.

## 2. Verified Evidence

- `git log -n 1 --oneline -- crates/terminalq-api/assets/web` → `7c6b98e` (`T612`).
- `git log -n 5 --oneline -- apps/web/src` → `a8547f5` (`T413`), `e522ffa` (`T413`), `214e98f` (`T314`), `f4073c2` (`T314`), `182d065` (`T412`).
- String presence probes confirm `crates/terminalq-api/assets/web/assets/app.js` lacks `ServicesPanel`, `DisclosureApprovalCard`, `CitationChip`, `DeletionStatus`, `Privacy, Services`, and `Recall provenance citations` that already exist in `apps/web/src/`.
- `.github/workflows/ci.yml:32-58`: `rust` and `web` jobs run in parallel; `web` runs `npm --prefix apps/web run build` (writing into `crates/terminalq-api/assets/web/`), discards the output, and never runs `git diff --exit-code crates/terminalq-api/assets/web`.
- `apps/web/e2e/night-wire.playwright.config.ts` compiles `tq` without running `npm --prefix apps/web run build` first (unlike `scripts/test-e2e:28`).

## 3. Root Cause & Impact

Without a CI freshness assertion (or single build artifact handoff between `web` and `rust`), frontend PRs merge with stale embedded assets and `tq start` silently serves mismatched UI code against newer backend routes.

## 4. Where to Adjust Code

- Rebuild and commit `crates/terminalq-api/assets/web/` via `npm --prefix apps/web run build` (after deciding whether to include `TQ-107`/`TQ-108` first).
- `.github/workflows/ci.yml` → `web` job → immediately after `Build browser package`, verify `test -z "$(git status --porcelain -- crates/terminalq-api/assets/web)"` so any drift fails CI.
- `apps/web/e2e/night-wire.playwright.config.ts` and `docs/night-wire-parity.md:31-36` → run `npm --prefix apps/web run build` before `cargo build --locked --offline --bin tq` (or explicitly verify freshness).

## 5. Acceptance Criteria & Verification

- [ ] `npm --prefix apps/web run build && git status --porcelain -- crates/terminalq-api/assets/web` returns empty output on `main`.
- [ ] Embedded `app.js` contains the latest `apps/web/src` Privacy/Services/Memory/Runtime surfaces.
- [ ] CI fails when a commit modifies `apps/web/src/` without regenerating `crates/terminalq-api/assets/web/`.
- [ ] Night Wire Playwright and `scripts/test-e2e` pass against the freshly built `tq` binary.
