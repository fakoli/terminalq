# AGENTS.md — TerminalQ Standalone

Canonical instructions for coding agents working in this repository. Read this
file, `README.md`, the relevant PRDs in `prds/`, and `HANDOFF-2026-12-24.md`
before starting work. Before building or changing UI, read `DESIGN.md`. If a session-specific handoff exists, it records the exact
stop point; live tool/git state always wins over prose.

## Mission and scope

TerminalQ Standalone is a fresh, local-first rebuild where **multiple bots join
rooms and work together in chat**, carrying tools, memory, services, and
attributable evidence. Night Wire is the first application profile.

Execute only the owner-approved PRDs:
- `prds/terminalq-01-foundation.md` (foundation rebuild, approved + planned)
- `prds/terminalq-05-qualification.md` (contract/synthetic qualification/release, approved + planned)

`terminalq-02-rooms`, `terminalq-03-runtime`, and `terminalq-04-memory-services`
are **draft** PRDs. Do not approve, plan, or execute them without explicit owner
direction. Withdrawn tasks `terminalq-01-foundation:T101/T105/T113/T116` and
`terminalq-05-qualification:T501` must never be recreated.

This repository imports **no implementation** from the former TerminalQ plugin
repository. The former repository is design provenance only; new code,
contracts, fixtures, migrations, tests, and configuration must be authored here.

## Non-negotiables

- **Synthetic mode is the default.** `tq setup` / `tq start` / `tq diagnose`
  default to synthetic mode. Synthetic mode uses no credentials, makes no
  external network requests, and reproduces identical durable snapshots and
  ordered events for identical scripted inputs from the same initial state.
- **Server owns derived truth.** The browser renders server-provided counts,
  statuses, financial values, verdicts, summaries, warnings, evidence, cap
  status, weights, and mandate text verbatim. No domain arithmetic or domain
  conclusions in frontend code.
- **Secrets stay out of artifacts.** No API keys, bearer tokens, passwords,
  credentials, or secrets in code, browser assets, URLs, logs, transcripts,
  diagnostics, fixtures, or documentation requirements. Browser auth is an
  HttpOnly, SameSite=Strict `tq_session` cookie from a one-time bootstrap
  secret delivered through a launcher-bound channel; cookie path is exactly
  `/api/v1`. Verification checks presence only; never print secret values.
- **Truthful evidence.** Never claim a live capability or completed task from a
  skipped, missing, partial, or stale check. Live verification is explicit,
  capability/destination/data-scope/cost-bound, default-deny, and documented in
  `docs/live-verification.md`.
- **Fresh contract-first workflow.** `contracts/openapi.yaml` (OpenAPI 3.1) and
  `contracts/events.yaml` are the interface authority. Additive changes remain
  in `/api/v1`; breaking changes require a new major version. Do not silently
  rewrite `contracts/v1-baseline.json`, its pinned digest, or frozen baseline
  tests. Update the contract, golden examples, validator, and matrix/scope
  evidence together.
- **Rust workspace rules.** Cargo workspace uses edition 2024, MSRV 1.85,
  resolver 3, and `unsafe_code = "forbid"`. Keep domain crate isolated from
  framework/storage dependencies.
- **UTC timestamps.** Use `datetime.now(timezone.utc)` equivalents in other
  tooling; Rust timestamps are RFC3339 UTC. Compare timezone-aware values only
  with timezone-aware values.
- **Error contract.** REST failures use RFC 9457 Problem responses with stable
  types/status mapping and `Cache-Control: no-store` where required by the
  contract. Provider/adapter failures are contained and mapped at boundaries;
  never leak raw internal errors or secret material.

## Repository map

```
prds/                         Approved foundation/qualification + draft future PRDs
contracts/                    Fresh authoritative OpenAPI/SSE contract, examples, validator, frozen v1 baseline
docs/astra-review/            GPT-6.3 Astra design reviews (provenance)
docs/live-verification.md     Live-smoke default-deny policy and release gate contract
docs/provenance/              Checksummed design archive (design docs, research, mockups, screenshots, legacy contract docs, tickets)
scripts/validate-contracts    Runs contracts/validate.py via uv; validates spec/events/examples/baseline
scripts/verify-design-provenance  Verifies docs/provenance MANIFEST.sha256
crates/terminalq-domain/      Pure domain types/rules; no API/store/framework entanglement
crates/terminalq-store/       SQLite WAL persistence, migrations, transactions, events, idempotency, delivery cursor
crates/terminalq-runtime/     Synthetic/live runtime behavior, scripted Night Wire submissions, deterministic fixtures
crates/terminalq-api/         Axum REST/SSE server, auth bootstrap/cookie, authorization, problem responses
crates/terminalq-cli/         `tq` binary: setup/start/diagnose, provisioning/backup/restore/startup
apps/web/                     React 19 + TypeScript + Vite browser app, typed API hooks, Vitest/RTL tests, MSW isolated to component fixtures
.github/workflows/ci.yml      Current CI: Rust workspace tests; web typecheck/test/build/audit
prompts/                      Execution prompt artifacts (working notes; currently untracked)
HANDOFF-2026-12-24.md         Session stop-point handoff (untracked; read before resuming execution)
```

Live `tq` commands (run from repo root with the cargo environment below):
```bash
cargo run --locked -p terminalq-cli --bin tq -- setup [--home PATH] [--mode synthetic|live]
cargo run --locked -p terminalq-cli --bin tq -- start [--home PATH] [--mode synthetic|live] [--port N]
cargo run --locked -p terminalq-cli --bin tq -- diagnose [--home PATH] [--mode synthetic|live]
```
Defaults: synthetic mode, loopback `127.0.0.1:7313`, home `$TERMINALQ_HOME` or
`~/.terminalq-standalone`; synthetic and live state live in separate `synthetic/`
and `live/` directories. See `README.md` for environment variables and live-mode
readiness rules.

## Environment and verification

If the workstation's default Cargo home is read-only, prepend the writable shim
and private cache:
```bash
export PATH="$HOME/.cache/terminalq-bin:$PATH"
export CARGO_HOME="$HOME/.cache/terminalq-cargo-home"
```
For parallel Anvil worktrees, assign each concurrent Rust builder slot its own
reusable `CARGO_TARGET_DIR="$HOME/.cache/terminalq-targets/slot-N"` (`slot-1`
through `slot-4`) — or `RUSTC_WRAPPER=sccache` if installed — to avoid cold
multi-gigabyte rebuilds and Cargo lock contention.
Delegated `cargo clippy` can fail with `Read-only file system (os error 30)` — an
environment limit, not a code finding; record it honestly. Offline cargo may
lack a locked crate; do not mistake that for a test pass. Python contract scripts
use `uv run --script` (prefer `uv` over system Python).

Core checks:
```bash
./scripts/validate-contracts                 # OpenAPI 3.1 + events + examples + baseline digest
./scripts/verify-design-provenance           # SHA-256 check of docs/provenance archive
cargo test --locked --workspace              # full Rust workspace
cargo fmt --all -- --check
npm --prefix apps/web run typecheck
npm --prefix apps/web test                   # pretest verifies dependency manifest digest (run it; do not quote stale counts)
npm --prefix apps/web run build
npm --prefix apps/web audit --audit-level=low
git diff --check
```
CI currently runs Rust workspace tests plus web typecheck/test/build/audit. The
contract/traceability/release gates (T502/T503/T519 etc.) are still planned
tasks; do not claim they are wired into CI until implemented and verified.

## Contract and frontend rules

- Contract source of truth is `contracts/openapi.yaml`; SSE event definitions
  are in `contracts/events.yaml`. Golden examples live in `contracts/examples/`.
  `contracts/validate.py` must reject invalid specs, unrecognized/malformed/
  symlinked examples, baseline/digest drift, and validation failures by name.
- `contracts/examples/` currently contains the fresh golden JSON payloads
  (`health`, `preferences`, `problem`, `room-snapshot`, `rooms`, `session`,
  `submission`). The full SSE transcript, traceability matrix, and
  contract-decision docs are task-owned deliverables of open tasks (`T125`,
  `T502`, `T519`, etc.) — do not fabricate them or treat legacy provenance as
  current.
- Browser components take typed props; hooks own fetching and SSE subscriptions;
  components must not call `fetch`/`EventSource` directly. Use fetch-based SSE
  reading so bearer/cookie auth works. MSW is allowed only in reviewed rendered
  component tests/dev fixtures; authenticated synthetic backend/interception
  paths fail closed. The server renders all authoritative values verbatim.
- Preserve strict JSON parsing: exact keys, duplicate rejection, identifier/
  timestamp shape, bounded response size (UTF-8 byte cap), integer lexemes
  without precision loss. Error responses surface typed Problem shapes.

## PRDs and Anvil State workflow

Use live Anvil State for all task state; never infer progress from static prose
or old worktrees:
```bash
anvil-rs status --json
anvil-rs prd list --json
anvil-rs list --prd terminalq-01-foundation --json
anvil-rs list --prd terminalq-05-qualification --json
anvil-rs list --waves --prd terminalq-01-foundation --json
anvil-rs show terminalq-01-foundation:T112 --json
```
Always operate in the canonical checkout root (`REPO_ROOT=$(git rev-parse --show-toplevel)`; pass `--cwd "$REPO_ROOT"` or `cd` there first for Anvil
commands). For coordinator decisions use `--actor coordinator-swarm`. Never touch
another session's claims/worktrees.

Task execution gate:
1. Claim a ready task in a fresh isolated worktree under
   `<repo-root>.anvil-rs-worktrees/` using the task's
   worker actor; preserve existing HEAD when fixing a rejected submission.
2. Implement fresh; run the task's literal verification commands plus the
   affected suite, `git diff --check`, and relevant contract/workspace checks.
3. Submit with `anvil-rs submit <prd>:<task> --fresh --wait --json` **without**
   legacy `--cmd`; verify claims/head/check results. Never background commands
   with `&` in foreground terminal calls.
4. Require an independent clean `anvil-review` at the exact frozen head, plus
   three independent angle reviews (behavior/tests, security/compatibility or
   transaction/concurrency, design/PRD fidelity). Concrete reproducible blockers
   only; approve otherwise; never self-review. Re-run reviews whenever the head
   changes; failed/errored review output is not clean evidence.
5. If findings are concrete, `anvil-rs apply <prd>:<task> --reject --reviewer
   anvil-review --rationale "..." --actor coordinator-swarm --prd <prd> --cwd
   "$REPO_ROOT" --json`, then dispatch a fix worker in
   the same worktree and resubmit fresh.
6. On clean review + approvals, merge the task branch with
   `git merge --no-ff`, run integrated `./scripts/validate-contracts`,
   `cargo test --locked --workspace`, and `npm --prefix apps/web test`, then
   `anvil-rs apply <prd>:<task> --landed --commit <merge-sha> --reviewer
   anvil-review ... --actor coordinator-swarm ... --json`, and remove the
   worktree. Record truthful rationale; never rewrite history or force-push.

Review command template (run in background, fresh scratch directory per round):
```bash
cd <worktree>
B=$(git merge-base main HEAD)
OUT="${XDG_CACHE_HOME:-$HOME/.cache}/anvil-review/<fresh-review-dir>"
mkdir -p "$OUT"
env -u ANTHROPIC_API_KEY -u OPENAI_API_KEY -u OPENROUTER_API_KEY -u GEMINI_API_KEY \
  anvil-review run --repo <worktree> --base "$B" --head HEAD --tier light \
  --timeout 900 --max-workers 1 --out "$OUT" --json
```
Review harness defaults live in `.anvil-review.toml` (read strictly from
`base_sha`): primary reviewer `agy` / `gemini-helium-high` (`effort = "high"`),
adjudicator `agy` / `gemini-4-neon-medium` (`effort = "medium"`), fallbacks
`pi` (`anvil/llm.primary`) and `codex` (`gpt-6.3-astra`), cost cap $0.50
(`$1.00` deep). Reuse the same `--out` directory across fix rounds for delta
review, fail fast (do not duplicate `anvil-review` and parallel manual angles
simultaneously; cancel any superseded review immediately on rejection), and
keep shared swarm board messages `<= 2 KB` (write long reports to scratch files
and post summaries + paths).

Delegation rules: all Hermes subagents use `llm.primary` via provider `anvil`
(never gpt-5.6-sol/openai-codex). `delegation.max_concurrent_children` is 3.
Reviewer batches of 3 count against that cap; do not exceed it or double-dispatch
the same review. Reviewer prompts must include exact base/head, repo/worktree
path, claimed test counts/checks, PRD/acceptance focus, and the instruction:
concrete reproducible blockers only; approve otherwise. Keep angle reviewers
independent and do not reuse a reviewer that did not record a completed verdict.

Known review/worktree hygiene:
- Check `git status --short --untracked-files=all` and remove reviewer/worker
  temporary probe test files before committing or landing.
- Historical backup/review worktrees and scratch review directories exist; they
  are not proof of current state. Trust live Anvil state and current git.
- A working tree may be dirty with a reviewer's uncommitted probe (for example
  `T112`'s worktree had a temporary test in `crates/terminalq-cli/src/backup.rs`);
  discard unreviewed probe diffs before continuing and re-run checks.

## Design provenance archive

`docs/provenance/` preserves byte-for-byte copies of the approved design
documents, research, frontend/backend design docs, self-contained Night Wire
mockup, desktop/mobile mockup screenshots, legacy contract design docs, and
design tickets. `docs/provenance/MANIFEST.sha256` tracks 37 entries; verify with
`./scripts/verify-design-provenance`.

Authority order: PRDs > fresh root `contracts/` > current code/tests > provenance.
Provenance files are reference-only and are **not** implementation source. Do
not copy code, tests, fixtures/examples, package configs, or legacy validator
code from the former repository. Legacy `docs/provenance/contracts/openapi.yaml`
and its matrix describe the retired thread model — never treat them as current
contract. If provenance is deliberately updated, update its README reason and
regenerate `MANIFEST.sha256`; do not edit provenance to match implementation.

## Current stop-point snapshot (2026-12-24)

Always re-check live state; this is only navigation context:
- Main HEAD: `287b95978a67fb783a092cd8f698969c30dd4ac4` (latest merge is foundation
  T115; qualification T511 and T515 also landed; verify `git log --first-parent`).
- Landed tasks include T119/T120/T121/T122/T123/T110/T103/T104/T124/T111/T102/
  T114/T126/T127/T108/T515/T511/T115. `T102` and earlier merge history may
  contain multiple merge commits; trust `anvil-rs show` `landed: true`.
- Only two tasks are `status: done` but **unlanded**:
  - `terminalq-01-foundation:T112` head `31cfc64b86f6a628b1b8efe29f49b34032ceefbb`, claim `CLM-903e8398a34d`,
    worktree `wt-terminalq-01-foundation-t112-fix11`. `r17` review failed with
    Error (Stage 3 verifier cancelled); behavior/design angles approved, but
    transactional angle never completed (owner exit twice). Worktree had an
    uncommitted probe in `backup.rs`; discard it, rerun review + transactional
    angle at exact head.
  - `terminalq-05-qualification:T518` head `290193325ec44c3ac4603c6fab496f858010b3d5`, claim `CLM-2070c6bba8a1`,
    clean worktree `wt-terminalq-05-qualification-t518`. `r21` clean; three
    fresh angle reviewers at `2901933` not yet run (prior angles at `268f16b`
    found evidence-forgery/fake-runner issues addressed by fix21).
- 23 ready tasks remain (foundation 8: T106/T107/T109/T117/T118/T125/T128/T129;
  qualification 15: T502–T510, T512–T514, T516, T517, T519). T125 is ready now
  because T123 landed; T106 waits on T125; T502/T503/T519 wait on T518 status
  done and should be started after landing/approval flow. Draft PRDs 02–04 are
  not executable.
- Local working notes (`HANDOFF-2026-12-24.md` and `prompts/`) remain
  untracked session artifacts; do not assume untracked notes are landed history.

For full command details/history and next-step order, read
`HANDOFF-2026-12-24.md` and then verify everything against live git and Anvil.
