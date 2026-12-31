# AGENTS.md — TerminalQ Standalone

Canonical instructions for contributors and coding agents working in this
repository. Read this file, `README.md`, `DESIGN.md` (before changing UI), and
the relevant PRDs in `prds/` before starting work. Live git and test state
always win over static prose.

For research results, managed resets and account email, read **Research origin**,
**Managed test bed** and **Resend actions** in [DESIGN.md](DESIGN.md#components)
before changing any surface, including the CLI. Keep these TerminalQ rules
in one place. Run `npm --prefix apps/web test` and `sh scripts/check-test-bed`.
For a managed reset, also run `scripts/check-reset-parity PATH` with the
trusted controller source as PATH. This checks both choices with fictional
counts and replaces the maintenance operation. For live execution records,
run `cargo test --locked -p terminalq-api --test runtime_wiring_tdd` against
its local test server.

## Mission and scope

TerminalQ Standalone is a fresh, local-first application where **multiple bots
join rooms and work together in chat**, carrying tools, memory, services, and
attributable evidence. Night Wire is the first application profile.

PRDs 01–10 cover the original application. See
`prds/terminalq-11-native-accounts.md` for opt-in identity and sharing.

This repository imports **no implementation** from the former TerminalQ plugin
repository. The former repository is design provenance only; code, contracts,
fixtures, migrations, tests, and configuration are authored here.

## Non-negotiables

- **Synthetic mode is the default.** `tq setup` / `tq start` / `tq diagnose`
  default to synthetic mode. Synthetic mode uses no provider credentials, makes no
  external network requests, and reproduces identical durable snapshots and
  ordered events for identical scripted inputs from the same initial state.
- **Server owns derived truth.** The browser renders server-provided counts,
  statuses, financial values, verdicts, summaries, warnings, evidence, cap
  status, weights, and mandate text verbatim. No domain arithmetic or domain
  conclusions in frontend code.
- **Credentials stay out of artifacts.** No API keys, bearer tokens, passwords,
  or credentials in code, browser assets, URLs, logs, transcripts, diagnostics,
  fixtures, or documentation requirements. Browser auth is an HttpOnly,
  SameSite=Strict `tq_session` cookie (with `; Secure` for HTTPS remote origins)
  scoped to exactly `/api/v1`. Use the one-time launcher handoff by default.
  In a workspace enrolled with `tq setup --accounts`, only native sign-in
  issues sessions. Keep the directory outside the room database and never
  fall back to launcher access on a directory error. Preserve the mode-specific
  enrollment record in the home directory across setup, restart and restore.
  Passkeys and passwords issue the same session. Keep email codes and
  device proofs out of URLs, traces, screenshots, examples and event payloads.
  Exercise email locally using the test-only inbox in `scripts/test-e2e`.
  Never configure a real sender or recipient for a synthetic test.
  Check credential presence only and never print values.
- **Truthful evidence.** Never claim a live capability or completed check from a
  skipped, missing, partial, or stale run. Live verification is explicit,
  capability/destination/data-scope/cost-bound, default-deny, and documented in
  `docs/live-verification.md`.
- **Contract-first workflow.** `contracts/openapi.yaml` (OpenAPI 3.1) and
  `contracts/events.yaml` are the interface authority. Additive changes remain
  in `/api/v1`; breaking changes require a new major version. Do not silently
  rewrite `contracts/v1-baseline.json`, its pinned digest, or frozen baseline
  tests. Update the contract, golden examples, validator, and matrix/scope
  evidence together.
- **Rust workspace rules.** Cargo workspace uses edition 2024, MSRV 1.85,
  resolver 3, and `unsafe_code = "forbid"`. Keep the domain crate isolated from
  framework/storage dependencies.
- **UTC timestamps.** Rust timestamps are RFC3339 UTC; Python tooling uses
  `datetime.now(timezone.utc)`. Compare timezone-aware values only with
  timezone-aware values.
- **Error contract.** REST failures use RFC 9457 Problem responses with stable
  types/status mapping and `Cache-Control: no-store` where required by the
  contract. Provider/adapter failures are contained and mapped at boundaries;
  never leak raw internal errors or credential material.

## Repository map

```
prds/                         PRDs (01–11) with decision logs
contracts/                    Authoritative OpenAPI/SSE contract, examples, validator, frozen v1 baseline
docs/astra-review/            Pre-PRD architecture and UX design reviews (provenance)
docs/live-verification.md     Live-smoke default-deny policy and release gate contract
docs/provenance/              Checksummed design archive (design docs, research, mockups, screenshots, legacy contract docs, tickets)
scripts/validate-contracts    Runs contracts/validate.py via uv; validates spec/events/examples/baseline
scripts/check-contract-compat Checks OpenAPI additive compatibility against contracts/v1-baseline.json
scripts/check-traceability    Verifies contract-matrix traceability
scripts/verify-design-provenance  Verifies docs/provenance MANIFEST.sha256
crates/terminalq-domain/      Pure domain types/rules; no API/store/framework entanglement
crates/terminalq-finance/     Pure valuation, cap, and drift finance engine
crates/terminalq-store/       SQLite WAL persistence, migrations, transactions, events, idempotency, delivery cursor
crates/terminalq-runtime/     Synthetic/live runtime behavior, scripted Night Wire submissions, deterministic fixtures
crates/terminalq-live/        Isolated live portfolio ingestion, read-only market/FRED/SEC adapters, conflict ledger
crates/terminalq-api/         Axum REST/SSE server, auth bootstrap/cookie, authorization, problem responses, embedded web assets
crates/terminalq-cli/         `tq` binary: setup/start/diagnose, provisioning/backup/restore/startup
crates/terminalq-qualification/ Deterministic qualification harness and promotion gates
apps/web/                     React 19 + TypeScript + Vite browser app, typed API hooks, Vitest/RTL tests, Playwright E2E
.github/workflows/ci.yml      CI: contracts, traceability, provenance, MSRV 1.85, Rust fmt/clippy/test, web typecheck/test/build/audit
```

Local `tq` commands (run from repo root):
```bash
cargo run --locked -p terminalq-cli --bin tq -- setup [--home PATH] [--mode synthetic|live] [--accounts]
cargo run --locked -p terminalq-cli --bin tq -- start [--home PATH] [--mode synthetic|live] [--port N] [--allowed-origin URL]
cargo run --locked -p terminalq-cli --bin tq -- diagnose [--home PATH] [--mode synthetic|live]
```
Defaults: synthetic mode, loopback `127.0.0.1:7313`, home `$TERMINALQ_HOME` or
`~/.terminalq-standalone`; synthetic and live state live in separate `synthetic/`
and `live/` directories. See `README.md` for environment variables and live-mode
readiness rules.

## Environment and verification

Python contract scripts use `uv run --script` (prefer `uv` over system Python).

Core checks:
```bash
./scripts/validate-contracts                 # OpenAPI 3.1 + events + examples + baseline digest
./scripts/check-contract-compat              # Additive compatibility vs contracts/v1-baseline.json
./scripts/check-traceability                 # Contract-matrix traceability
./scripts/verify-design-provenance           # SHA-256 check of docs/provenance archive
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace              # full Rust workspace
sh scripts/check-account-policy
sh scripts/check-member-access
python3 -m unittest discover -s crates/terminalq-api/tests -p '*account_directory*.py'
npm --prefix apps/web run check:types        # Generated API types match the contract
npm --prefix apps/web run typecheck
npm --prefix apps/web test                   # pretest verifies dependency manifest digest
npm --prefix apps/web run build
npm --prefix apps/web audit --audit-level=low
./scripts/test-e2e                           # Includes native accounts and the local email journey
./scripts/test-e2e --account-email           # Focused, private test inbox with no provider call
./scripts/test-e2e --account-firefox         # Account and email journeys, excludes the Chromium virtual device
git diff --check
```

CI (`.github/workflows/ci.yml`) runs contract, traceability, and provenance
checks, MSRV 1.85 `cargo check`, Rust `fmt`/`clippy`/tests, web
typecheck/test/build/audit plus embedded `crates/terminalq-api/assets/web/`
freshness, and promotion-gate checks.

## Contract and frontend rules

- Contract source of truth is `contracts/openapi.yaml`; SSE event definitions
  are in `contracts/events.yaml`. Golden examples live in `contracts/examples/`.
  `contracts/validate.py` rejects invalid specs, unrecognized/malformed/
  symlinked examples, baseline/digest drift, and validation failures by name.
- Regenerate browser declarations with `npm --prefix apps/web run generate:types`
  after OpenAPI changes. Keep catalog, bot settings, chart, account and invitation
  operations in the same matrix as the rest of the API. See the
  [integration inventory](docs/integration-gap.md) for capability boundaries.
- When `apps/web/src/**` changes, rebuild the embedded static bundle with
  `npm --prefix apps/web run build` so `crates/terminalq-api/assets/web/` stays
  in sync.
- Browser components take typed props; hooks own fetching and SSE subscriptions;
  components must not call `fetch`/`EventSource` directly. Use fetch-based SSE
  reading so bearer/cookie auth works. MSW is allowed only in reviewed rendered
  component tests/dev fixtures; authenticated synthetic backend/interception
  paths fail closed. The server renders all authoritative values verbatim.
- Preserve strict JSON parsing: exact keys, duplicate rejection, identifier/
  timestamp shape, bounded response size (UTF-8 byte cap), integer lexemes
  without precision loss. Error responses surface typed Problem shapes.

## Contributor workflow

- Work on focused feature branches and open pull requests against `main`.
- Run all affected verification commands above plus `git diff --check` before
  merging.
- Keep `git status --short` clean of temporary scratch files or probe tests
  before committing.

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
