# Live verification authorization and local smoke policy

TerminalQ development, tests, and CI are synthetic by default. They do not run a
live adapter, contact a provider, or authorize paid spending. Synthetic success
is evidence about application behavior only; it is not evidence that a live
provider, model, personal service, hosted deployment, or desktop package works.

This policy implements PRD `terminalq-05-qualification` R016 and D008. Release
evidence manifests and promotion decisions are separate tasks (T516 and T517).

## Default-deny boundary

`terminalq_qualification::live::LiveVerificationGate::default()` is disabled.
A disabled gate and every unrecognized opt-in value refuse before the injected
adapter is called. The qualification crate contains no network client, reads no
credentials, and does not discover an adapter implicitly.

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

A release runner may call `run_local_anvil_smoke` only after recording the
release owner's authorization above. The runner supplies:

- the explicit authorization record;
- the complete set of live capabilities declared for that release; and
- an injected `LocalAnvilSmokeAdapter` implementation for the local test book.

The gate validates every dimension before exposing a request to the adapter.
The adapter receives the authorized loopback destination, local-test-book scope,
and `NoPaidSpend` boundary. It must report observed paid spend; any nonzero
amount invalidates the smoke result.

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

No production `LocalAnvilSmokeAdapter` or release runner is introduced by T515.
The test suite uses an in-memory recording adapter and performs no live network
request. Until a separately reviewed runner and adapter execute an authorized
smoke for a specific release, all live capabilities remain unverified.

## Verification

```bash
cargo test --locked -p terminalq-qualification --test live_gate_tdd
```

The tests prove that default and malformed opt-ins make zero adapter calls,
each missing authorization dimension fails closed, nonlocal or paid requests
are refused before adapter access, the authorized local test-book path is the
only exercised capability, and all other declared capabilities remain marked
unverified.
