# TQ-137: Documentation Drift Across `contract-decisions.md`, `README.md`, `AGENTS.md` & Missing `--allowed-origin` Docs

- **Severity:** `Low`
- **Category:** `Docs Drift`
- **Status:** `Open`
- **Area:** `README.md`, `AGENTS.md`, `docs/`, `contracts/openapi.yaml`
- **Discovered By:** `Contracts, CI, MSRV & Docs Auditor` (`ca6ba5a9-de5c-43ba-a2d1-43a385eb3a95`)
- **Related:** Commit `215bd6a` (`--allowed-origin`), post-PRD-01–07 state

## 1. Bottom Line

Static documentation froze around `2026-12-24` (`287b9597`) and now actively contradicts `main` (`215bd6a`) and CI:
1. `docs/contract-decisions.md:45, 52, 64` falsely claims CI contract/type-drift gates are pending (`T106`) and falsely claims `X-Content-Type-Options: nosniff` is not emitted by `terminalq-api`.
2. Zero docs or OpenAPI entries exist for `--allowed-origin`, `TERMINALQ_ALLOWED_ORIGIN`, the 10-minute remote bootstrap TTL, or conditional `; Secure` cookies added in `215bd6a`.
3. `AGENTS.md:19-21, 125-140, 247` forbids executing already-landed PRDs 02–04 and lists stale `HEAD` `287b9597`; `README.md:52-67` shows `0` done on PRDs 02–04/06–07; `docs/live-verification.md:9, 130-131` treats landed `T516`/`T517` as future tasks; `docs/night-wire-parity.md:31-36` implies Cargo rebuilds embedded Vite assets automatically.

## 2. Where to Adjust Code

- `docs/contract-decisions.md` (lines 45, 52, 64) -> reflect live CI wiring and `policy_guard.rs:443` `nosniff` header.
- `README.md` (lines 50-68, 126-147) -> refresh PRD status table from live `anvil-rs status` and document `tq start --allowed-origin` / `TERMINALQ_ALLOWED_ORIGIN`.
- `AGENTS.md` (lines 14-23, 41-46, 87-96, 125-140, 243-272) -> remove forbidden-draft wording for landed PRDs, document conditional `Secure` remote cookie, and replace hardcoded stop-point SHA with live git/anvil commands.
- `contracts/openapi.yaml` (`/api/v1/session/bootstrap`) -> document conditional `; Secure` attribute and 10-minute remote TTL.
- `docs/live-verification.md` (lines 9, 130-131) & `docs/night-wire-parity.md` (lines 31-36) -> update to match `evidence.rs`/`promotion.rs` and Vite build prerequisite.

## 3. Acceptance Criteria & Verification

- [ ] `grep -rn "allowed-origin\|ALLOWED_ORIGIN" README.md AGENTS.md contracts/` matches CLI usage in `crates/terminalq-cli/src/main.rs:172`.
- [ ] Zero contradictions remain between `docs/contract-decisions.md`, `.github/workflows/ci.yml`, and `policy_guard.rs`.
- [ ] `./scripts/validate-contracts` and `npm --prefix apps/web run check:types` pass.
