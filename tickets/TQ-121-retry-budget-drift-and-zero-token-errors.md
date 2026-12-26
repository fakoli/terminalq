# TQ-121: Retry Budget Drift — Stale `effective_budget`, Ignored Prompt Tokens, and `tokens_used: 0` on Errors

- **Severity:** `High`
- **Category:** `Bug` / `Cost Control`
- **Status:** `Open`
- **Area:** `crates/terminalq-runtime`
- **Discovered By:** `Runtime, Tools & Isolation Auditor` (`9642a84e-9f34-46f0-93d8-1d7c91f153d5`)
- **Related:** PRD-03 bounded execution & cost guardrails

## 1. Bottom Line

Three compounding bugs let bot runs overshoot their configured token and time budgets:
1. `RunExecutor`'s retry loop passes the **initial** `effective_budget` on every attempt without subtracting `cumulative_usage` from prior tool calls or retries.
2. `LocalAnvilAdapter::build_chat_completions_body` sets `max_tokens = remaining_tokens.clamp(1, 32_768)` without reserving prompt tokens (`system_prompt` + `prompt_payload`).
3. Every error/cancel/timeout/schema-mismatch path in `LocalAnvilAdapter` reports `BudgetUsage { tokens_used: 0, ... }` even when the upstream JSON carried a `usage` object.

## 2. Verified Evidence

- `crates/terminalq-runtime/src/execution/mod.rs:1108-1125, 1156-1174`: passes initial `effective_budget` into `assembled.to_harness_request(...)` on each loop iteration; only checks `budget_exceeded` post-hoc at line `1163`.
- `crates/terminalq-runtime/src/harness/local_anvil.rs:1052-1061`: `let max_tokens = remaining_tokens.clamp(1, 32_768);`.
- `crates/terminalq-runtime/src/harness/local_anvil.rs:751, 827, 870, 966, 1044`: emit `tokens_used: 0` on non-200, JSON/schema parse error, silent-substitution error, timeout, and cancellation.

## 3. Root Cause & Impact

A run that burns 80% of its budget on an invalid attempt still sends the full original `remaining_tokens` (plus uncounted prompt tokens) on retry, silently multiplying compute cost and latency before post-hoc enforcement trips.

## 4. Where to Adjust Code

- `crates/terminalq-runtime/src/execution/mod.rs` -> `RunExecutor` retry loop (lines 1108-1125) -> subtract `cumulative_usage` (`tokens_used`, `elapsed_ms`, `tool_calls_used`) from `harness_req.budget` before every `self.harness.start(harness_req)`.
- `crates/terminalq-runtime/src/harness/local_anvil.rs` -> `build_chat_completions_body` -> estimate prompt tokens for `system_prompt` + `prompt_payload`, fail closed if prompt tokens consume `>= remaining_tokens`, and cap `max_tokens` to `remaining_tokens.saturating_sub(prompt_tokens).clamp(1, 32_768)`.
- `crates/terminalq-runtime/src/harness/local_anvil.rs` -> error paths (lines 870, 966) -> extract `usage` via `extract_tokens_used(&parsed)` before failing on schema/model errors.

## 5. Acceptance Criteria & Verification

- [ ] Loopback mock router returning `usage.total_tokens = 800` with invalid JSON on a `remaining_tokens = 1_000` run records `tokens_used == 800` (not `0`).
- [ ] On `RetryRequired`, assert the second upstream HTTP body sets `max_tokens <= 200 - estimated_prompt_tokens`.
