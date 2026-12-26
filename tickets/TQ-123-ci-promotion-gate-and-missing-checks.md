# TQ-123: CI `promotion-gate` Tests Fabricated Manifests & `.github/workflows/ci.yml` Omits Key Gates

- **Severity:** `High`
- **Category:** `CI/Build`
- **Status:** `Open`
- **Area:** `.github/workflows/ci.yml`, `crates/terminalq-qualification`
- **Discovered By:** `Contracts, CI, MSRV & Docs Auditor` (`ca6ba5a9-de5c-43ba-a2d1-43a385eb3a95`)
- **Related:** Release gating, `AGENTS.md` core checks, [TQ-103](TQ-103-stale-embedded-web-bundle-and-ci-gate.md), [TQ-126](TQ-126-parity-spec-blind-spot-masked-self-baselines.md)

## 1. Bottom Line

The `promotion-gate` job in `.github/workflows/ci.yml` runs only `cargo test --locked -p terminalq-qualification --test promotion_gate_tdd`, which constructs **hardcoded in-memory synthetic manifests** rather than verifying the real `GITHUB_SHA` build/evidence. Meanwhile, CI completely omits `cargo fmt --all -- --check` (currently failing!), `cargo clippy`, embedded `assets/web/` freshness checking, `scripts/test-e2e`, Night Wire Playwright parity/interactions, and `TERMINALQ_ENFORCE_RELEASE_SIGNOFF=1`.

## 2. Verified Evidence

- `.github/workflows/ci.yml:59-67` runs `promotion_gate_tdd` only.
- `crates/terminalq-qualification/tests/promotion_gate_tdd.rs:54-174` uses hardcoded `git_commit: "499f16ad53c61fac01dd244ad973ed62733c6fe9"`, `dependency_lock_sha256: "a".repeat(64)`, and synthetic `CheckEvidence::passed(...)`.
- Absent from `.github/workflows/ci.yml:1-67`:
  - `cargo fmt --all -- --check` *(verified currently exiting `1` on `HEAD 215bd6a`)*
  - `cargo clippy --locked --workspace --all-targets`
  - `git diff --exit-code crates/terminalq-api/assets/web` (`TQ-103`)
  - `./scripts/test-e2e` and Night Wire Playwright (`night-wire-parity.spec.ts`, `night-wire-interactions.spec.ts`)
  - `TERMINALQ_ENFORCE_RELEASE_SIGNOFF=1 npm --prefix apps/web test` (per `docs/qualification-signoff.md:69`)

## 3. Root Cause & Impact

CI creates false confidence: `promotion-gate` reports green even when formatting is broken, embedded web assets are 22 commits stale, E2E fails, or no real release manifest exists for the commit.

## 4. Where to Adjust Code

- `.github/workflows/ci.yml`:
  - `rust` job: add `cargo fmt --all -- --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings`.
  - `web` job: add embedded-bundle freshness assertion (`TQ-103`).
  - Add E2E job running `./scripts/test-e2e` and Night Wire Playwright.
  - Re-scope `promotion-gate` to evaluate a real `EvidenceManifest` bound to `GITHUB_SHA` and actual CI step artifacts (moving unit tests of `promotion_gate_tdd` into the regular `rust` job).

## 5. Acceptance Criteria & Verification

- [ ] PR CI executes `fmt`, `clippy`, embedded bundle freshness, Rust workspace tests (MSRV 1.85), web typecheck/test/build/audit, and Playwright E2E suites.
- [ ] `promotion-gate` rejects a missing or stale-SHA `EvidenceManifest`.
