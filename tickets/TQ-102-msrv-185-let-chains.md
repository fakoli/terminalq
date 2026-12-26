# TQ-102: MSRV 1.85 Broken by Rust 1.88+ `let`-Chains in 11 Production Sites

- **Severity:** `Critical`
- **Category:** `CI/Build` / `Bug`
- **Status:** `Open`
- **Area:** `crates/terminalq-runtime`, `crates/terminalq-store`, `crates/terminalq-api`, `crates/terminalq-live`
- **Discovered By:** `Contracts, CI, MSRV & Docs Auditor` (`ca6ba5a9-de5c-43ba-a2d1-43a385eb3a95`)
- **Related:** `Cargo.toml:8` (`rust-version = "1.85"`), `.github/workflows/ci.yml:35` (`dtolnay/rust-toolchain@1.85.0`)

## 1. Bottom Line

The workspace declares MSRV `1.85` in `Cargo.toml` and pins `dtolnay/rust-toolchain@1.85.0` in GitHub Actions CI, while local development runs `rustc 1.98.1`. **11 production `let`-chain sites** (stabilized in Rust 1.88) break compilation under Rust 1.85.0, guaranteeing CI failure on both the `rust` and `promotion-gate` jobs. (No `Cargo.lock` dependency exceeds MSRV 1.85 — all 292 registry crates checked clean.)

## 2. Verified Evidence

`grep -rnE "&&\s*let\s+" crates/ --include="*.rs"` at `HEAD` (`215bd6a`):

1. `crates/terminalq-runtime/src/scheduler.rs:384-385` (`result.completion.publishable && let Some(validated) = ...`)
2. `crates/terminalq-runtime/src/scheduler.rs:1454-1458` (`CoordinatorSynthesisPolicy::AutoWhenCoordinatorConfigured && let Some(coord_id) = ...`)
3. `crates/terminalq-runtime/src/scheduler.rs:1674-1675` (`if let Some((prefix, rest)) = ... && let Some(parsed) = ...`)
4. `crates/terminalq-store/src/turns.rs:2000-2002` (`current_status == RoomBotRunStatus::Queued && let Some(seq) = ...`)
5. `crates/terminalq-store/src/turns.rs:2677-2679` (`state.room_kind == RoomKind::Temporary && let Some(expires_at) = ...`)
6. `crates/terminalq-store/src/turns.rs:3808-3809` (`if let Some((prefix, rest)) = ... && let Some(parsed) = ...`)
7. `crates/terminalq-store/src/user_room_state.rs:1178-1179` (`room.room_kind == RoomKind::Temporary && let Some(ref expires_at) = ...`)
8. `crates/terminalq-api/src/rooms_state.rs:615-616` (`if let Some(session) = ... && let Ok(pid) = ...`)
9. `crates/terminalq-api/src/rooms_turns.rs:875-877` (`list.versions.is_empty() && let Ok(sql_versions) = ...`)
10. `crates/terminalq-live/src/adapters/market_quotes.rs:856-857` (`http_err.is_transient_outage() && let Some(cached) = ...`)
11. `crates/terminalq-live/src/cache.rs:351-352` (`if let Some(binding_id) = ... && let Some(&epoch) = ...`)

## 3. Root Cause & Impact

Without a local `1.85` toolchain check, Rust 1.88+ `let`-chain syntax slipped into four crates while compiling silently on `rustc 1.98.1`. Every CI run using `dtolnay/rust-toolchain@1.85.0` fails to compile.

## 4. Where to Adjust Code

- Rewrite each of the 11 `let`-chain expressions listed above into nested `if` / `if let` blocks (or `match` / `.and_then(...)`) preserving identical short-circuit behavior.
- *(Alternative product decision)*: If Rust 1.88+ is intentionally adopted, bump `Cargo.toml:8` (`rust-version`) and `.github/workflows/ci.yml:35` together — never leave them split.

## 5. Acceptance Criteria & Verification

- [ ] `grep -rnE "&&\s*let\s+" crates/ --include="*.rs"` returns `0` matches.
- [ ] `cargo +1.85.0 check --locked --workspace` and `cargo +1.85.0 test --locked --workspace` (or CI `rust` job) pass cleanly.
- [ ] Add a pre-commit / CI guard note reminding developers using newer local toolchains to verify MSRV `1.85`.
