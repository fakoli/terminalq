# Live Night Wire Smoke & Redacted Promotion Evidence

TerminalQ tests and CI run offline in synthetic mode by default with zero network
calls and `$0.00` spend. This document specifies the opt-in live Night Wire smoke
binary (`terminalq-live-nightwire-smoke`) and its SHA-256-bound redacted
promotion evidence receipt (`terminalq-07-live-intelligence` R014 / D008),
building on [`docs/live-verification.md`](live-verification.md).

## Default-Deny Gate & Authorization Contract

`LiveSmokeGate::default()` is disabled. Every live Night Wire smoke invocation
must supply **both** the exact environment opt-in and all four explicit
authorization dimensions before any file read, adapter construction, or TCP
socket open occurs:

| Gate / Dimension | Required Value | Fail-Closed Refusal Rule |
| --- | --- | --- |
| Opt-in env | `TERMINALQ_LIVE_OPT_IN=1` | Missing, empty, or any value other than exact `1` refuses before I/O. |
| Capability | `--capability live-night-wire` | Missing or any other capability is refused. |
| Destination | `--destination 127.0.0.1:<port>` (`--destination-name local-anvil`) | Non-`127.0.0.1`, port `0`, hostname, or another name is refused. |
| Data scope | `--data-scope local-test-book` | Real portfolios, other scopes, or missing scope is refused. |
| Cost boundary | `--cost no-paid-spend` | Any paid budget or missing cost authorization is refused. |

Ambient provider API keys (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`,
`OPENROUTER_API_KEY`, `GEMINI_API_KEY`, and any `*_API_KEY` variable) are
ignored and stripped by `LocalAnvilAdapter` and `LiveNightWireOrchestrator`.
Their presence never enables live execution, never attaches credentials to
outbound loopback requests, and never incurs paid spend
(`paid_spend_microunits: 0`).

## Exact Invocation

Run against a local Anvil OpenAI-compatible router listening on `127.0.0.1`:

```bash
TERMINALQ_LIVE_OPT_IN=1 cargo run --locked -p terminalq-live --bin terminalq-live-nightwire-smoke -- \
  --capability live-night-wire \
  --destination 127.0.0.1:9411 \
  --data-scope local-test-book \
  --cost no-paid-spend \
  --book crates/terminalq-live/tests/fixtures/local_test_book.json \
  --model anvil/llm.primary \
  --contract-file contracts/openapi.yaml \
  --receipt-out ./artifacts/live-night-wire-smoke-receipt.json
```

Optional flags:

- `--destination-name local-anvil`: explicit destination name (must equal `local-anvil`).
- `--build-id <id>`: safe ASCII build/release identifier hashed into `build_sha256`.
- `--contract-file <path>`: hashes a bounded contract file alongside the Night Wire prompt JSON schemas into `contract_sha256`.
- `--receipt-out <path>`: atomically writes the redacted receipt JSON (`O_NOFOLLOW`, `0600` on Unix, rejecting symlinks and `..` traversal).
- `--unverified-capability <cap>`: repeatable flag to declare additional unexercised live capabilities.
- `--timeout-secs <1..=120>`: per-agent loopback timeout (defaults to `30`).

## Two-Turn Execution Flow

When authorized, the binary executes four bounded stages:

1. **Local test-book ingestion:** Reads `--book` with symlink-escape and 2 MiB size bounds, computes `book_sha256` over the exact parsed bytes, validates closed JSON/CSV schema and `terminalq-finance` valuations, and rejects synthetic demo totals (`$121,890.05`).
2. **Turn 1 — Five-agent live Night Wire synthesis:** Runs `MARA`, `VIGIL`, `QUILL`, and `LEDGER` in parallel followed by `ATLAS` Chief synthesis under the initial `Balanced` mandate over loopback `127.0.0.1`, with native tool execution disabled and `DenyAllDisclosureVerifier` keeping private test-book findings strictly `owner_only`.
3. **Turn 2 — Versioned mandate re-briefing:** Re-briefs under the `Active` mandate within cache TTL, verifying reuse of fresh cached envelopes while preserving Turn 1 (`version: 1`, `status: superseded`) verbatim in `LiveBriefingHistory`.
4. **Grounding & zero-spend verification:** Requires all 10 agent executions (5 per turn) to pass citation and `terminalq-finance` numerical grounding with `0` discrepancies, `room_published: false`, and `paid_spend_microunits: 0`.

## Redacted Promotion Evidence Receipt Contract

On success, the binary emits a JSON receipt (`schema_version: 1`,
`receipt_kind: "terminalq.live_night_wire_smoke.v1"`) bound by `receipt_sha256`
(SHA-256 over the canonical sorted-key JSON of all other fields).

### Recorded Fields

- **Digests:** `build_sha256`, `contract_sha256`, `book_sha256`, `book_canonical_sha256`, and `receipt_sha256`.
- **Authorization & cost:** redacted `authorization` summary, `paid_spend_microunits: 0`, and `stripped_paid_api_env_var_count` (count of ignored/stripped ambient `*_API_KEY` variables — zero variable names or values emitted).
- **Model & execution telemetry:** `model_identity` (`requested_model` and `observed_actual_models`), `execution` (mandates, version preservation, cached envelope reuse count, `owner_only` visibility, token total, and latencies), and `grounding` (`all_agents_grounded`, `grounded_agents_count: 10`, `grounding_coverage_pct: 100.0`, citation/numeric claim counts, `discrepancies_count: 0`).
- **Capability boundary:** `verified_capabilities: ["live-night-wire"]` and explicit `unverified_capabilities` always containing at minimum:
  - `hosted-model`
  - `live-fred-macro-api`
  - `live-market-quotes-api`
  - `live-sec-edgar-api`
  - `personal-portfolio-book`
  - `room-disclosure-publish`

### Scrubbing & Fail-Closed Redaction Rules

Before returning or writing a receipt, `verify_receipt_redaction` audits every
non-digest field and fails closed if any of the following appear:

- Raw portfolio holdings (symbols, issuer names, share counts, or dollar/market values)
- Prompt bodies or model response prose
- Credential markers or token prefixes (`Bearer`, `Authorization:`, `sk-*`, `ghp_*`, `vault_ref`, `api_key=`, PEM headers)
- Host-local paths or private network identifiers (`/home/`, `/Users/`, `C:\`, `.ts.net`, `100.64.*`)

## Offline Verification

Default test runs execute zero external network calls and verify both the
library API and the compiled `terminalq-live-nightwire-smoke` binary against a
controlled loopback OpenAI-compatible server:

```bash
cargo test --locked -p terminalq-live --test live_smoke_tdd
```
