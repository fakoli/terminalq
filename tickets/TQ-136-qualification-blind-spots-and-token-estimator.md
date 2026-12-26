# TQ-136: Qualification Blind Spots & Conservative Token Estimation

- **Severity:** `Low`
- **Category:** `Improvement` / `Qualification`
- **Status:** `Open`
- **Area:** `crates/terminalq-qualification`, `crates/terminalq-runtime`
- **Discovered By:** `Contracts, CI, MSRV & Docs Auditor` (`ca6ba5a9-de5c-43ba-a2d1-43a385eb3a95`), `Runtime, Tools & Isolation Auditor` (`9642a84e-9f34-46f0-93d8-1d7c91f153d5`)
- **Related:** `docs/qualification-isolation.md`, `docs/live-verification.md`, `context/truncation.rs`

## 1. Bottom Line

Four narrower-than-advertised qualification/budgeting guarantees to tighten:
1. **Detached SSE heartbeat verification:** `harness.rs` creates a standalone `SseService` with a detached `EventHub`; `scenario.rs` tests heartbeats there rather than through the real HTTP `/api/v1/rooms/{room_id}/events` route.
2. **Cooperative-only `IsolationGuard`:** `isolation.rs` guards only the harness's own `GET /api/v1/health` probe and file check — it does not OS-block outbound sockets from server/runtime code during qualification.
3. **Unkeyed SHA-256 evidence manifests:** `evidence.rs` and `promotion.rs` verify content consistency only (`canonical_sha256`), with zero cryptographic signature/provenance verification (Sigstore/Ed25519).
4. **Live smoke divergence & `estimate_tokens` undercount:** `LOCAL_ANVIL_SMOKE_PATH` exists only in `live.rs` (tested against mocks, separate opt-in semantics from `terminalq-live-nightwire-smoke`), and `estimate_tokens` (`ceil(utf8_bytes / 4)`) undercounts JSON, XML-escaped, and CJK tokens by up to ~2×.

## 2. Verified Evidence

- `crates/terminalq-qualification/src/harness.rs:167-176, 1021-1035` & `scenario.rs:703-726`.
- `crates/terminalq-qualification/src/isolation.rs:1712-1778`.
- `crates/terminalq-qualification/src/evidence.rs` & `promotion.rs` (no signature verification).
- `crates/terminalq-qualification/src/live.rs:35` (`LOCAL_ANVIL_SMOKE_PATH`).
- `crates/terminalq-runtime/src/context/truncation.rs:28-34` (`(text.len() as u64).div_ceil(4)`).

## 3. Where to Adjust Code

- `crates/terminalq-api/src/server.rs`, `crates/terminalq-qualification/src/{harness.rs,scenario.rs}` -> inject deterministic clock/heartbeat interval into router-mounted `ServerServices` SSE so heartbeat framing is verified over real HTTP SSE.
- `crates/terminalq-qualification/src/{isolation.rs,evidence.rs,promotion.rs}` & `docs/qualification-isolation.md` -> document cooperative vs OS-enforced isolation accurately and consider CI-signed attestations (Sigstore/Ed25519) for promotion manifests.
- `crates/terminalq-runtime/src/context/truncation.rs` -> `estimate_tokens` -> switch to a conservative monotonic estimator (e.g., counting ASCII punctuation/whitespace and non-ASCII bytes conservatively or `ceil(bytes / 2)` fallback when no tokenizer is attached).

## 4. Acceptance Criteria & Verification

- [ ] `scenario.rs` asserts heartbeat frames arriving over real HTTP `open_sse_stream`.
- [ ] `docs/qualification-isolation.md` accurately describes enforced vs cooperative boundaries.
- [ ] `estimate_tokens` tested against minified JSON, XML-escaped HTML, and CJK samples without >15% undercount.
