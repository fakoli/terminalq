# Live verification authorization and local smoke policy

TerminalQ development, tests, and CI are synthetic by default. They do not run a
live adapter, contact a provider, or authorize paid spending. Synthetic success
is evidence about application behavior only; it is not evidence that a live
provider, model, personal service, hosted deployment, or desktop package works.

This policy implements PRD `terminalq-05-qualification` R016 and D008. Release
evidence manifests and promotion decisions are separate tasks (T516 and T517).

## Default-deny boundary

`terminalq_qualification::live::LiveVerificationGate::default()` and
`ReleaseSmokeRunner::default()` are disabled. A disabled gate and every
unrecognized opt-in value refuse before a socket can be opened. The production
adapter accepts only a concrete loopback socket, sends no authorization header,
cookie, token, credential, or user data, and does not discover an endpoint
implicitly. Adapter diagnostics are reduced to fixed credential-free categories
before they can enter CLI output or release evidence.

The existing lifecycle settings `TERMINALQ_LIVE_OPT_IN` and
`TERMINALQ_LIVE_ENDPOINT` only describe whether `tq` live-mode readiness can
reach a configured loopback service. They do **not** authorize release
verification. A ready live-mode health report is not live-verification evidence.

CI and normal developer commands must keep using the default gate. They must
not translate ambient credentials, endpoint variables, or a live-mode selection
into the live-smoke opt-in.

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
test adapter participates. Every authorization dimension is a required command
argument rather than an ambient default:

```bash
cargo run --locked -p terminalq-qualification --bin terminalq-live-smoke -- \
  --opt-in local-anvil-smoke \
  --capability local-anvil-adapter \
  --destination 127.0.0.1:9411 \
  --data-scope local-test-book \
  --cost no-paid-spend \
  --release-capability local-anvil-adapter \
  --release-capability hosted-model
```

The destination must be the explicitly authorized loopback socket for the local
Anvil test-book service. The adapter sends one bounded, credential-free `POST`
to `/v1/qualification/local-test-book-smoke` with the fixed request:

```json
{"capability":"local-anvil-adapter","data_scope":"local-test-book","cost":"no-paid-spend"}
```

The service must return HTTP 200, `Content-Type: application/json`, an exact
`Content-Length`, and a closed JSON object containing the same capability and
data scope plus `paid_spend_microunits`. The adapter rejects non-loopback
addresses, redirects/non-200 responses, chunked or oversized responses, unknown
JSON fields, mismatched scope/capability, transport failure, and any reported
paid spend. Timeouts and response-size bounds keep the smoke finite.

The gate validates every dimension before opening the socket. The CLI does not
read `TERMINALQ_LIVE_*`, provider-key, or credential variables; the complete
authorization must be present on the invocation.

A successful result marks only `local-anvil-adapter` as verified. Every other
declared live capability is deduplicated and emitted in
`unverified_capabilities`. Unavailable, skipped, or unexercised capabilities
must remain unverified; a synthetic test, unrelated passing check, limitation
note, or retry cannot promote them to verified.

## Evidence and claims

The gate result records the authorized capability, destination, data scope,
cost boundary, verified capabilities, unverified capabilities, and observed
paid spend. T516 will bind this result into the immutable release evidence
manifest. T517 will decide promotion from the complete required evidence set.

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
marker, the production runner completes the controlled loopback test-book
protocol with zero paid spend, and every other declared capability remains
marked unverified.
