# Live verification authorization and local smoke policy

TerminalQ development, tests, and CI are synthetic by default. They do not run a
live adapter, contact a provider, or authorize paid spending. Synthetic success
is evidence about application behavior only; it is not evidence that a live
provider, model, personal service, hosted deployment, or desktop package works.

This policy documents the default-deny live-verification gate implemented in
`crates/terminalq-qualification/src/live.rs` (`terminalq-05-qualification` R016
and D008). Immutable release evidence manifests
(`crates/terminalq-qualification/src/evidence.rs`) bind smoke results via
canonical SHA-256 digests, and fail-closed promotion decisions
(`crates/terminalq-qualification/src/promotion.rs`, enforced by
`promotion_gate_tdd` in CI) evaluate the complete required evidence set.

## Default-deny boundary

`terminalq_qualification::live::LiveVerificationGate::default()` and
`ReleaseSmokeRunner::default()` are disabled. A disabled gate and every
unrecognized opt-in value refuse before a socket can be opened. The production
adapter accepts only a concrete loopback socket, sends no authorization header,
cookie, token, credential, or user data, and does not discover an endpoint
implicitly. Adapter diagnostics are reduced to fixed credential-free categories
before they can enter CLI output or release evidence.

The lifecycle settings `TERMINALQ_LIVE_OPT_IN` and `TERMINALQ_LIVE_ENDPOINT`
configure the opt-in loopback service used for runtime readiness and live
chat. They do **not** authorize release verification. A live-mode
`GET /api/v1/health` response with `status: "ok"` is runtime readiness only —
never live-verification evidence.

`TERMINALQ_LIVE_ROUTER_KEY_FILE` applies only to the explicitly configured
live runtime's loopback chat requests (including planning and scheduled
checks). It is separate from the release smoke adapter. Do not include the
file, its path, or header values in any verification artifact.

Optional [Resend account email](account-access.md#configure-resend) is a
separate live service for enrolled workspaces. Synthetic mode ignores its
settings. The local email journey runs against a test-only in-memory inbox
and builds the provider request without sending it. Health, startup,
diagnostics and a successful local test do not prove delivery. Before a
live send, obtain approval for the sending domain, recipient, message type,
data and cost. Keep addresses, codes, authorization headers and provider
responses out of evidence. Record provider acceptance and confirmed receipt
separately. Physical passkey verification and the public HTTPS origin also
require separate checks.

The optional [sandbox request form](account-access.md#review-sandbox-requests)
sends a name, email address and reason directly to the workspace. Only the
owner’s **Approve and invite** action requests an account email. A preflight
and an invalid, empty form can check the public connection without recording
a request. Use the local inbox to test approval. Do not put a real address
in a live test without explicit authorization.

Runtime health, diagnostics, and CLI lifecycle boundaries remain distinct from
live-verification authorization:

- **`GET /api/v1/health`:** Unauthenticated (`security: []`), emits
  `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`, and reports
  `status` in `ok | degraded | unconfigured` alongside required readiness fields
  (`mode`, `app_version`, `schema_version`, `startup_stage`, `synthetic`,
  `live_configured`, `remediation`, `generated_at`) and optional additive fields
  (`instance_id`, `domain_model_version`, `store_configured`,
  `synthetic_isolated`, and `live_providers` in live mode). No private content
  or credentials are ever returned.
- **`GET /api/v1/diagnostics` and `GET /api/v1/mode`:** Cookie-authenticated
  (`tq_session`), emitting `Cache-Control: no-store` and
  `X-Content-Type-Options: nosniff`, and failing closed with HTTP `401
  UnauthorizedProblem` (`application/problem+json`) when unauthenticated.
- **`tq diagnose [--home PATH] [--mode synthetic|live] [--port N]`:** Checks
  local filesystem metadata and loopback `127.0.0.1:<port>` bind availability.
  When a local TerminalQ instance already owns the port, `tq diagnose` probes
  unauthenticated `GET /api/v1/health` (verifying `status == "ok"`, matching
  `mode`, and matching `instance_id`) plus local disk state without requiring a
  session cookie or reading private data.
- **`tq start [--home PATH] [--mode synthetic|live] [--port N] [--allowed-origin HTTPS_ORIGIN]`:**
  Binds strictly to `127.0.0.1` (default port `7313`). One explicit
  HTTPS origin via `--allowed-origin` or `TERMINALQ_ALLOWED_ORIGIN` enables
  a TLS reverse proxy, enforces exact host and origin checks, suppresses
  browser launch and sets Secure on cookies for that origin. Launcher mode
  writes a private remote handoff file valid for ten minutes. Enrolled
  workspaces require native sign-in and issue no handoff. The switch does
  not create a tunnel, DNS entry or authorization for live verification.
- **Live tools and charts.** An owner chart sends the requested symbol and
  range to the market provider. A bot can independently request market data
  or public pages according to its tools, internet setting and site rules.
  Record authorization separately for outbound tests. A successful live
  conversation or chart says nothing about smoke authorization, commercial
  rights, or a release. See [integration coverage](integration-gap.md).
- **`tq setup` and `tq portfolio import`:** `tq setup [--home PATH] [--mode synthetic|live] [--accounts]`
  prepares isolated mode directories, and `tq portfolio import --file PATH [--targets PATH] [--watchlist PATH] [--home PATH] [--mode live] [--idempotency-key KEY] [--vault-ref REF] [--json]`
  ingests local holdings into the isolated `live/` SQLite store (refusing
  synthetic mode). Neither command authorizes live release smoke execution.

CI and normal developer commands must keep using the default gate. They must
not translate ambient credentials, endpoint variables, `--allowed-origin`, or a
live-mode selection into a live-smoke opt-in.

## Explicit authorization contract

A release owner must make both of these choices for each smoke execution:

1. Pass the exact opt-in value `local-anvil-smoke` to
   `LiveVerificationGate::from_opt_in_value`.
2. Build a `LiveAuthorization` containing all four dimensions below.

| Dimension | Required local-smoke authorization | Refusal rule |
|---|---|---|
| Capability | `local-anvil-adapter` | Any other or missing capability is refused. |
| Destination | Named destination `local-anvil` at a concrete loopback socket | Non-loopback, port 0, another name, or a missing destination is refused. |
| Data scope | `local-test-book` | Real holdings, another book, or a missing scope is refused. |
| Cost | `NoPaidSpend` | Any paid budget, even a small one, or a missing cost decision is refused. |

Authorization is exact and single-purpose. It does not authorize hosted model
calls, market-data providers, personal portfolios, production books, nonlocal
destinations, tools, publishing, trading, or money movement.

## Per-release local Anvil smoke

The `terminalq-live-smoke` binary is the runnable release entry point. It uses
`ReleaseSmokeRunner` and the production `LocalAnvilHttpAdapter`; no recording or
test adapter participates. Every authorization dimension and the path to a
release-owned capability manifest are required command arguments rather than
ambient defaults. For example, create a manifest for the candidate:

```json
{
  "schema_version": 1,
  "release_id": "rc-2026-12-24.1",
  "inventory_complete": true,
  "live_capabilities": [
    "local-anvil-adapter",
    "hosted-model",
    "personal-market-data"
  ]
}
```

Then run:

```bash
cargo run --locked -p terminalq-qualification --bin terminalq-live-smoke -- \
  --opt-in local-anvil-smoke \
  --capability local-anvil-adapter \
  --destination 127.0.0.1:9411 \
  --data-scope local-test-book \
  --cost no-paid-spend \
  --release-manifest ./release-live-capabilities.json
```

The manifest is bounded, closed-schema input and must identify its release,
assert that its inventory is complete, contain unique safe identifiers, and
include every entry in the source-controlled
`REQUIRED_RELEASE_LIVE_CAPABILITIES` configuration. Release IDs may use safe
lowercase ASCII letters, digits, hyphens, and dots, must begin and end with an
ASCII letter or digit, and cannot contain consecutive dots; dotted semver and
calver forms such as `v1.2.3`, `2026.12.24`, and the example
`rc-2026-12-24.1` are accepted. A missing manifest,
`inventory_complete: false`, unsafe release ID, or omission of even one
configured capability fails before any socket opens. The exact manifest bytes
are SHA-256-bound into the evidence. This prevents an invocation from
suppressing an unexercised configured capability to emit `unverified=none`;
introducing a live capability requires updating the source-controlled
configuration and release manifest.

The destination must be the explicitly authorized loopback socket for the local
Anvil test-book service. The adapter sends one bounded, credential-free `POST`
to `/v1/qualification/local-test-book-smoke` with the fixed request:

```json
{"capability":"local-anvil-adapter","data_scope":"local-test-book","cost":"no-paid-spend"}
```

The service must return HTTP 200, exactly one `Content-Type: application/json`,
exactly one matching `Content-Length`, and a closed JSON object containing the
same capability and data scope plus `paid_spend_microunits`. The adapter rejects
non-loopback addresses, redirects/non-200 responses, duplicate framing or
content-type headers, chunked or oversized responses, unknown JSON fields,
mismatched scope/capability, transport failure, and any reported paid spend. A
single end-to-end deadline covers connect, request write, and the complete
response, so a peer cannot extend the smoke indefinitely by sending one byte
inside each per-read timeout.

The gate validates every dimension before opening the socket. The CLI does not
read `TERMINALQ_LIVE_*`, provider-key, or credential variables; the complete
authorization must be present on the invocation.

A successful result marks only `local-anvil-adapter` as verified. Every other
manifest capability is emitted in `unverified_capabilities`, including the
configured hosted-model and personal-market-data capabilities. Unavailable,
skipped, or unexercised capabilities must remain unverified; a synthetic test,
unrelated passing check, limitation note, or retry cannot promote them to
verified.

## Evidence and claims

The gate result records the release identifier, capability-manifest digest,
authorized capability, destination, data scope, cost boundary, verified
capabilities, unverified capabilities, and observed paid spend.
`EvidenceManifest` (`crates/terminalq-qualification/src/evidence.rs`) binds this
result into an immutable, deterministic, content-addressed JSON manifest using
canonical SHA-256 digests (`canonical_sha256` content-integrity verification;
manifests do not carry external cryptographic signatures such as Sigstore or
Ed25519 attestations). `PromotionPolicy` and `PromotionDecision`
(`crates/terminalq-qualification/src/promotion.rs`) evaluate the complete
required evidence set fail-closed and block release promotion whenever any
required check or capability binding is missing, failed, skipped, or unverified.

Note that TerminalQ ships two separate opt-in live smoke binaries with distinct
authorization contracts:

- `terminalq-live-smoke` (this document, in `terminalq-qualification`): requires
  `--opt-in local-anvil-smoke` and sends a single credential-free `POST` to
  `/v1/qualification/local-test-book-smoke` to verify the `local-anvil-adapter`
  qualification path.
- `terminalq-live-nightwire-smoke` (in `terminalq-live`, documented in
  [`docs/live-night-wire-smoke.md`](live-night-wire-smoke.md)): requires
  `TERMINALQ_LIVE_OPT_IN=1` with `--capability live-night-wire` and exercises a
  two-turn local Anvil OpenAI-compatible synthesis and mandate re-brief flow
  against a local test book.

The integration test launches a controlled loopback test-book server and runs the
production binary and adapter end to end. This proves the release path without a
paid API or credential. It does not claim that an uncontacted local Anvil
instance or any other live capability was verified; only a successful,
explicitly authorized invocation against the named release destination may emit
that invocation's `local-anvil-adapter` evidence.

## Verification

```bash
cargo test --locked -p terminalq-qualification --test live_gate_tdd
```

The tests prove that default and malformed opt-ins make zero adapter calls,
each missing authorization dimension fails closed, nonlocal or paid requests
are refused before adapter access, adapter diagnostics cannot expose a secret
marker, safe dotted release IDs match the manifest contract, incomplete or
capability-omitting manifests fail before connection, duplicate response
headers and deadline-extending drip responses fail closed, pre-connect child
failures cancel the controlled server without hanging, the production runner
completes the controlled loopback test-book protocol with zero paid spend, and
every configured unexercised capability remains marked unverified.
