# TerminalQ Standalone — Deep-Dive Audit Ticket Backlog (`TQ-101`–`TQ-138`)

Self-contained engineering tickets produced by a 7-session read-only deep-dive audit of `terminalq-standalone` at commit `215bd6a`, plus a visual, interactive, and multi-room UX comparison against the approved Night Wire mockup (`docs/provenance/frontend/mockups/`).

> **Note:** Legacy design tickets `TQ-001`–`TQ-025` live read-only under `docs/provenance/tickets/`. New post-build tickets start at **`TQ-101`** to avoid ID collisions. No tracked source files were modified to produce this backlog.

**Severity rubric:**
- **Critical** — Active security/privacy leak, broken CI compilation, stale production binary UI, or completely unwired core product path.
- **High** — Major defect, contract drift, silent data/event loss, security fail-open, or major mockup/UX parity break.
- **Medium** — Robustness, precision, consistency, or interactive parity gap with clear remediation.
- **Low** — Hygiene, documentation drift, or minor edge-case cleanup.

---

## Concluded Review Sessions Ledger

All 7 parallel read-only audit sessions reported back against `HEAD` (`215bd6a`) and were formally concluded and closed after cross-verification:

| Session Role | Conversation ID | Scope Audited | Status | Key Tickets |
| --- | --- | --- | --- | --- |
| **API, Auth & SSE Auditor** | `77229e55-2769-4b85-b03c-7a9589da7273` | `crates/terminalq-api/src/*.rs`, `crates/terminalq-cli/src/*.rs` | Concluded | `TQ-101`, `TQ-114`, `TQ-115`, `TQ-116`, `TQ-133`, `TQ-138` |
| **Store, Transactions & Privacy Auditor** | `efae3497-02eb-4e0f-8157-87ed9ed68e98` | `crates/terminalq-store/src/*.rs`, `migrations/`, `crates/terminalq-domain/src/*.rs` | Concluded | `TQ-109`, `TQ-110`, `TQ-111`, `TQ-112`, `TQ-113`, `TQ-127`, `TQ-128`, `TQ-138` |
| **Runtime, Tools & Isolation Auditor** | `9642a84e-9f34-46f0-93d8-1d7c91f153d5` | `crates/terminalq-runtime/src/**/*.rs` + API wiring | Concluded | `TQ-104`, `TQ-119`, `TQ-120`, `TQ-121`, `TQ-129`, `TQ-136` |
| **Finance & Live Intelligence Auditor** | `f8eb7377-e121-4345-8c2d-17ccbc32fa2d` | `crates/terminalq-finance/src/*.rs`, `crates/terminalq-live/src/**/*.rs` + live API/CLI | Concluded | `TQ-105`, `TQ-106`, `TQ-117`, `TQ-118`, `TQ-130`, `TQ-131`, `TQ-132` |
| **Frontend Architecture & State Auditor** | `4029478f-8802-4796-a98f-4e0de0e4c717` | `apps/web/src/**/*`, `apps/web/e2e/*`, `crates/terminalq-api/assets/web/*` | Concluded | `TQ-103`, `TQ-107`, `TQ-108`, `TQ-124`, `TQ-134`, `TQ-138` |
| **Contracts, CI, MSRV & Docs Auditor** | `ca6ba5a9-de5c-43ba-a2d1-43a385eb3a95` | `contracts/*`, `crates/terminalq-qualification/src/*`, `.github/workflows/ci.yml`, docs | Concluded | `TQ-102`, `TQ-103`, `TQ-122`, `TQ-123`, `TQ-136`, `TQ-137` |
| **Mockup & Design Parity Auditor** | `ed81714c-d859-4ae8-a7e0-b82ee00df49f` | `docs/provenance/frontend/mockups/*`, `01–03` specs, `02-room-ux.md` vs `apps/web` baselines | Concluded | `TQ-107`, `TQ-108`, `TQ-125`, `TQ-126`, `TQ-135` |

See also: **[MOCKUP-PARITY-GAPS.md](MOCKUP-PARITY-GAPS.md)** for the full side-by-side comparison of the approved Impeccable mockup & specs vs the built application, **[UI-DESIGN-SPEC.md](UI-DESIGN-SPEC.md)** for the resolved Night Wire v2 UX & implementation specification, and **[`mockups/night-wire-v2.html`](mockups/night-wire-v2.html)** for the verified self-contained interactive UI prototype.

---

## Prioritized Ticket Index (38 Tickets)

### Critical (6)

| ID | Title | Area | Status |
| --- | --- | --- | --- |
| [TQ-101](TQ-101-cross-principal-privacy-sse-leak.md) | Orphaned `AuthorizedPrivacySseService` & cross-principal privacy event leak in synthetic mode | Security / API / SSE | Open |
| [TQ-102](TQ-102-msrv-185-let-chains.md) | MSRV 1.85 broken by Rust 1.88+ `let`-chains in 11 production sites | CI / Build / Rust | Open |
| [TQ-103](TQ-103-stale-embedded-web-bundle-and-ci-gate.md) | Embedded web bundle (`assets/web/`) stale across 22 commits (T212–T413) with zero CI freshness gate | Build / CI / Web | Open |
| [TQ-104](TQ-104-prd03-runtime-pipeline-unwired.md) | PRD-03 runtime execution pipeline (`TurnScheduler`, `RunExecutor`, tools, cancel handles) unwired in `tq start` | Runtime / API | Open |
| [TQ-105](TQ-105-split-brain-portfolio-persistence.md) | Split-brain portfolio persistence makes `tq portfolio import` invisible to `--mode live` API & Night Wire | Live / CLI / API | Open |
| [TQ-106](TQ-106-live-mode-empty-sources-and-deny-all-verifier.md) | Production `--mode live` hardcodes `EmptyLiveObservationSource`, `DenyAllDisclosureVerifier`, and empty provider registry | Live / API | Open |

### High (20)

| ID | Title | Area | Status |
| --- | --- | --- | --- |
| [TQ-107](TQ-107-multi-room-and-runtime-ui-unmounted.md) | Multi-room, runtime, tool receipt, and approval UI suite built but completely unmounted from `main.tsx` | Web / UX | Open |
| [TQ-108](TQ-108-privacy-drawer-hidden-offscreen-and-null-room.md) | Privacy, Services, Disclosures & Deletions drawer trigger hidden off-screen (`left: -9999px`) with `privacyRoomId = null` | Web / UX / A11y | Open |
| [TQ-109](TQ-109-event-store-drops-privacy-events.md) | `EventStore::decode_event` rejects all 5 `PRIVACY_DURABLE_EVENT_TYPES`, causing dropped events and `SequenceGap` resets | Store / SSE | Open |
| [TQ-110](TQ-110-run-recovery-omits-room-and-privacy-events.md) | `RunRecoveryStore::decode_replayed_event` omits `ROOM_DURABLE_EVENT_TYPES` and `PRIVACY_DURABLE_EVENT_TYPES` | Store / Recovery | Open |
| [TQ-111](TQ-111-deletion-redaction-breaks-deny-unknown-fields.md) | Deletion/backup replay redaction mutates `durable_events.payload_json` into shapes rejected by `#[serde(deny_unknown_fields)]` | Store / Privacy | Open |
| [TQ-112](TQ-112-sqlite-missing-busy-timeout-and-begin-immediate.md) | Primary SQLite pools omit `busy_timeout(...)` and two `begin_immediate` helpers use fragile `BEGIN`/`ROLLBACK`/`BEGIN IMMEDIATE` | Store / Concurrency | Open |
| [TQ-113](TQ-113-unwired-lifecycle-recovery-expiry-purge-workers.md) | Restart recovery, temporary-room expiry sweep, `PurgeWorker`, and idempotency pruning never wired into `tq start` | Store / API / Privacy | Open |
| [TQ-114](TQ-114-mode-live-unmounts-durable-sse.md) | `Mode::Live` unmounts `crate::sse::router` and orphans `EventDispatcher`, dropping durable SQLite room & privacy SSE events | API / SSE / Live | Open |
| [TQ-115](TQ-115-runtime-idempotency-global-clear-wipe.md) | Global `guard.clear()` wipes runtime idempotency cache across all principals, defeating replay & conflict protection | Security / API | Open |
| [TQ-116](TQ-116-unbounded-live-night-wire-and-sse-overflow-maps.md) | Unbounded in-memory maps in `LiveNightWireService` (`state_json` bloat) and unbounded `pending_overflow` in `SseService` | API / SSE / Memory | Open |
| [TQ-117](TQ-117-revoked-binding-fail-open-and-restart-amnesia.md) | Revoked `ServiceBinding` enforcement fails open (`.unwrap_or(0)`) on SQLite error and is lost across restarts | Security / Live | Open |
| [TQ-118](TQ-118-fred-adapter-rejects-real-payloads.md) | `FredMacroAdapter` rejects real St. Louis Fed FRED JSON payloads and `"."` bank-holiday rows | Live / Adapters | Open |
| [TQ-119](TQ-119-validation-retry-unescaped-prompt-injection.md) | `<validation_retry>` appends unescaped model-controlled feedback outside `<untrusted_evidence>` fences and skips budgeting | Security / Runtime | Open |
| [TQ-120](TQ-120-worker-workdir-tmp-permissions-and-symlinks.md) | Predictable `/tmp/terminalq-workers` workdir root ignores `set_permissions` errors and skips symlink/ownership checks | Security / Runtime | Open |
| [TQ-121](TQ-121-retry-budget-drift-and-zero-token-errors.md) | Retry budget drift: stale `effective_budget`, ignored prompt tokens in `max_tokens`, and `tokens_used: 0` on failed requests | Runtime / Cost | Open |
| [TQ-122](TQ-122-health-contract-drift-and-undocumented-routes.md) | Severe OpenAPI contract drift on `GET /api/v1/health`, undocumented `/api/v1/{diagnostics,mode}`, and undeclared `nosniff` header | Contracts / API | Open |
| [TQ-123](TQ-123-ci-promotion-gate-and-missing-checks.md) | `.github/workflows/ci.yml` `promotion-gate` tests fabricated manifests and omits `fmt`, `clippy`, and E2E gates | CI / Release | Open |
| [TQ-124](TQ-124-runtime-controls-duplicate-unbounded-sse.md) | Duplicated, unbounded SSE transport and infinite `50ms`/`250ms` reconnect loop in `useRuntimeControls.ts` | Web / SSE | Open |
| [TQ-125](TQ-125-mockup-runtime-banner-mobile-askzone-fold-parity.md) | Night Wire mockup parity: `#terminalq-runtime-status` shift, 30%-height mobile ask zone, `1440×900` fold overflow & copy/ordering drift | Web / Visual / UX | Open |
| [TQ-126](TQ-126-parity-spec-blind-spot-masked-self-baselines.md) | `night-wire-parity.spec.ts` checks self-captured masked baselines instead of mockup parity and misses unobstructed-fold assertions | E2E / Visual QA | Open |

### Medium (9)

| ID | Title | Area | Status |
| --- | --- | --- | --- |
| [TQ-127](TQ-127-memory-recall-cross-owner-oracle-and-audit-bloat.md) | `MemoryStore::recall_memories` queries cross-owner FTS5 matches, writes victim denied audits, and leaks `denied_audit_count` | Security / Store | Open |
| [TQ-128](TQ-128-event-dispatcher-silent-errors-no-backoff.md) | `EventDispatcher` silently swallows DB errors and tight-loops every 250ms with no backoff or dead-letter handling | Store / SSE | Open |
| [TQ-129](TQ-129-scheduler-timeout-without-cancellation.md) | `TurnScheduler` drops timed-out futures without cancelling; `os_keyring` missing timeout deadlock; `container_backend` probe & TTL | Runtime / Isolation | Open |
| [TQ-130](TQ-130-live-opt-in-and-loopback-validator-drift.md) | `TERMINALQ_LIVE_OPT_IN` and loopback endpoint validation disagree across CLI, `/api/v1/health`, and `LivePortfolioService` | Live / CLI / API | Open |
| [TQ-131](TQ-131-conflict-ledger-count-and-grounding-gaps.md) | `ConflictLedgerReport` under-reports `conflict_count` after rollup; `grounding.rs` skips suffix numbers and lacks subject binding | Finance / Live | Open |
| [TQ-132](TQ-132-portfolio-ingest-fractional-shares-and-currency.md) | `portfolio_ingest.rs` drops fractional shares and omits `shares` from `content_sha256`; `valuation.rs` hardcodes `$`/100 | Finance / Live | Open |
| [TQ-133](TQ-133-cli-admin-lock-window-and-chmod-parent.md) | `tq admin migrate` writes ledger outside lock; `tq admin` `chmod 0700`s user parent dirs; missing `DefaultBodyLimit` / strict JSON | CLI / API / Security | Open |
| [TQ-134](TQ-134-frontend-auth-loss-error-mapping-and-derived-truth.md) | Missing `401`/`403` state clearing in memory/privacy hooks, misleading `"unavailable"` in `useLastRoom`, and `ToolReceiptCard` `(local)` inference | Web / State | Open |
| [TQ-135](TQ-135-mockup-interactive-parity-mentions-rebrief-touch.md) | Night Wire interactive & mobile parity: `@mention` autocomplete/preview, side-by-side mandate re-brief delta, and mobile touch targets | Web / UX / A11y | Open |

### Low (3)

| ID | Title | Area | Status |
| --- | --- | --- | --- |
| [TQ-136](TQ-136-qualification-blind-spots-and-token-estimator.md) | Qualification blind spots (detached SSE heartbeat, cooperative-only net guard, unsigned manifests) & `estimate_tokens` undercount | Qualification / Runtime | Open |
| [TQ-137](TQ-137-docs-drift-contract-decisions-and-allowed-origin.md) | Documentation drift across `docs/contract-decisions.md`, `README.md`, `AGENTS.md`, `docs/live-verification.md`, and missing `--allowed-origin` docs | Docs / Contracts | Open |
| [TQ-138](TQ-138-minor-hygiene-epoch-default-cli-env-and-read-seq.md) | Minor hygiene: `revocation_epoch` `0`/`1` drift, non-UTF-8 CLI env fallback, `tq diagnose` substring check, `contribution.order` vs `event_seq`, `cargo fmt` | Store / CLI / Web | Open |

---

## Cross-Cutting Architectural Themes

1. **The "Landed Library, Unwired Binary" Pattern:** Every PRD passed unit/module tests in isolation, yet critical runtime seams remain disconnected inside `tq start` (`TQ-101`, `TQ-103`, `TQ-104`, `TQ-105`, `TQ-106`, `TQ-107`, `TQ-108`, `TQ-113`, `TQ-114`). Fixing integration wiring unlocks the real product immediately without rewriting core crates.
2. **Duplicate Registries Drift Silently:** Event type allowlists (`events.rs`, `run_recovery.rs`, `tx.rs`, `deletion_journal.rs`), loopback validators (`health.rs`, `live_portfolio.rs`), SSE hubs (`sse.rs`, `services_disclosure_routes.rs`), and SSE transports (`api/sse.ts`, `useRuntimeControls.ts`) were each implemented twice and drifted apart.
3. **Verification Tooling Blind Spots:** Local `rustc 1.98.1` hides MSRV `1.85` `let`-chain breakage (`TQ-102`); CI builds `apps/web` without asserting embedded `assets/web/` freshness (`TQ-103`); `night-wire-parity.spec.ts` compares self-captured masked screenshots instead of mockup parity (`TQ-126`); `promotion-gate` runs unit tests on fabricated manifests (`TQ-123`).

## Recommended Remediation Waves

1. **Wave 1 — CI, Security & Event Spine:** `TQ-102`, `TQ-101`, `TQ-109`, `TQ-110`, `TQ-111`, `TQ-112`, `TQ-115`, `TQ-117`, `TQ-119`, `TQ-120`
2. **Wave 2 — Live & Runtime Wiring:** `TQ-104`, `TQ-105`, `TQ-106`, `TQ-113`, `TQ-114`, `TQ-116`, `TQ-118`, `TQ-121`, `TQ-129`, `TQ-130`
3. **Wave 3 — Web Reachability, Bundle Freshness & Mockup Parity:** `TQ-103`, `TQ-107`, `TQ-108`, `TQ-124`, `TQ-125`, `TQ-126`, `TQ-134`, `TQ-135`
4. **Wave 4 — Contracts, CI Gates, Precision & Docs:** `TQ-122`, `TQ-123`, `TQ-127`, `TQ-128`, `TQ-131`, `TQ-132`, `TQ-133`, `TQ-136`, `TQ-137`, `TQ-138`
