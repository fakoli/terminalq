# TerminalQ Standalone

A fresh, independently runnable rebuild of TerminalQ: a local-first application
where **multiple bots join rooms and work together in chat**, bringing tools,
memory, and services tied to their users.

This repository is the new project. No implementation from the former TerminalQ
Claude Code plugin repository is retained or imported. The approved Night Wire
mockup, its design documents, research, product/design guidance, legacy contract
design docs, and design tickets are preserved read-only as **design provenance**
under `docs/provenance/` with a checksum manifest; verify them with
`./scripts/verify-design-provenance`. The PRDs below and the fresh root
`contracts/` take precedence where provenance and the new project differ: the
PRDs record what is deliberately carried forward, what is rebuilt, and what is
dropped.

Coding agents: read `AGENTS.md` for repository navigation, environment shims,
verification commands, contract rules, Anvil State workflow, review/landing
gate, provenance boundaries, and the current stop-point snapshot.

## Product direction

- **Rooms, not a single desk.** Persistent and temporary rooms with human and
  bot members, explicit invites, history/context grants, and independent read
  state.
- **Multi-bot conversation.** Direct mentions, selected recipients, explicit
  broadcast, bounded parallel replies, and attributable bot-to-bot handoffs —
  no uncontrolled chatter.
- **Bots with tools, memory, and services.** Versioned bot definitions and
  harness adapters, operator-approved tool manifests, exact-action approvals,
  user/room/bot memory scopes, and user-owned service bindings (portfolio,
  market data, watchlists, notifications) with consent-separated disclosure.
- **Night Wire identity carried forward.** Amber-on-carbon, editorial/mono
  typography, evidence inspection, visible dissent, versioned syntheses.
- **Deterministic qualification.** Synthetic mode exercises the real database,
  migrations, authorization, scheduler, event log, and SSE with blocked
  external networking and no credentials.
- **Local-first and explicit.** Loopback binding, authenticated principals,
  credentials in an OS store/broker, paid execution disabled unless authorized,
  no trading or money movement.

## PRDs (Anvil State)

Five Anvil State PRDs are authored and parsed. Their Markdown sources live in
`prds/`; managed revisions live in the Anvil State home workspace.
`terminalq-01-foundation` and `terminalq-05-qualification` are owner-approved
and planned; `terminalq-02-rooms`, `terminalq-03-runtime` and
`terminalq-04-memory-services` remain draft PRDs whose prerequisites are still
open tasks (they need explicit `--force` approval or prerequisite completion).

| PRD ID | Title | Scope | Rev | Status | Planned tasks |
|---|---|---|---|---|---|
| `terminalq-01-foundation` | App Foundation & Night Wire Rebuild | New Rust/Browser app, fresh contract, durable store, ownership primitives, rebuilt shell, synthetic boot | 10 | approved + planned | 25 |
| `terminalq-02-rooms` | Rooms & Multi-Bot Conversation | Room membership/invites, messages/runs/turns, routing, artifacts, room-scoped events, chat UI | 5 | draft | 0 |
| `terminalq-03-runtime` | Bot Harness, Tools & Grounded Execution | Bot versions/adapters, context assembly, tool registry/approvals/isolation, run lifecycle, provenance | 6 | draft | 0 |
| `terminalq-04-memory-services` | User-Scoped Memory, Services & Privacy | Principals/authorization, ServiceBindings, disclosure consent, memory lifecycle, revocation, backup/restore | 6 | draft | 0 |
| `terminalq-05-qualification` | Deterministic Qualification, Contracts & Release | Contract-first workflow, synthetic real-path mode, scenario matrix, CI gates, live qualification separation | 11 | approved + planned | 18 |

**All open decisions are resolved** — no `## Open Questions` remain. Every PRD
records its full decision log under `## Decisions`.

## Planned task queue (approved PRDs)

**43 open tasks** — 25 for `terminalq-01-foundation` (9 zero-conflict waves)
and 18 for `terminalq-05-qualification` (5 waves). All tasks carry a priority
score and coverage-marked verification commands; `anvil-rs list --waves` reports
**0 size warnings**.

Scoring rubric: **critical** = release-gating invariant, security, data-loss or
contract gate; **high** = core user-visible path or integration; **medium** =
policy/guard support. Tasks were split whenever declared files crossed the
warning threshold or touched three or more scopes:

- `T101` → `T119`–`T122` (workspace/domain, store+runtime, API+CLI, browser+CI)
- `T105` → `T123`–`T125` (contract+validator, golden REST examples, SSE transcript+matrix)
- `T113` → `T126`–`T127` (server persistence/API, browser reopen)
- `T116` → `T128`–`T129` (visual shell, recovery states)
- `T501` → `T518`–`T519` (contract/traceability scripts, CI drift gates)

Priority split: `terminalq-01-foundation` 8 critical / 17 high;
`terminalq-05-qualification` 9 critical / 7 high / 2 medium.

## Locked decisions (folded into PRDs)

Owner decisions recorded under `## Decisions` in the PRDs:

- **Stack:** Rust Cargo workspace (Axum + Tokio, SQLite WAL, SQLx migrations)
  backend + React 19 / TypeScript / Vite browser application; OpenAPI 3.1 + SSE
  contract unchanged.
- **Delivery:** local-first browser application served on `127.0.0.1` first
  (`tq setup`, `tq start`, `tq diagnose`); hosted deployment out of scope.
  Native packaging deferred; later native client is GPUI, not Tauri.
- **Auth:** `tq start` opens the browser session with a one-time bootstrap
  secret exchanged for an HttpOnly, SameSite=Strict cookie.
- **Identity:** single local owner at launch; object ownership and
  multi-principal isolation modeled and tested from day one; shared human rooms
  not enabled at launch.
- **Routing:** selected recipients and resolved @mentions by default;
  coordinator-led replies opt-in by the owner.
- **Brand & UX:** one shared amber-on-carbon editorial shell for all rooms;
  finance panels profile-specific; bot contributions as dispatch cards, human
  messages as compact rows.
- **Runtime:** deterministic synthetic bots first; first live adapter is the
  self-hosted local Anvil router model over OpenAI-compatible HTTP; initial
  tools are read-only (documents, permissioned portfolio inspection,
  deterministic calculations).
- **Memory:** SQLite FTS5 full-text first; local embeddings only if evaluated
  recall quality warrants them.
- **Platform qualification:** desktop Chromium-based browsers (Chrome/Edge) and
  Firefox on macOS and Linux; mobile responsive behavior best-effort.

## Commands

### TerminalQ local application

```bash
# Prepare isolated synthetic and live state under ~/.terminalq-standalone (or TERMINALQ_HOME)
tq setup [--home PATH] [--mode synthetic|live]

# Serve the local browser application on 127.0.0.1:7313 (use --port 0 for ephemeral)
tq start [--home PATH] [--mode synthetic|live] [--port N]

# Report startup stage, versions, mode and remediation without reading private data
tq diagnose [--home PATH] [--mode synthetic|live] [--port N]

tq --help
```

Defaults: synthetic mode, loopback port `7313`, home `$TERMINALQ_HOME` or
`~/.terminalq-standalone`. `TERMINALQ_MODE` sets a default mode; an explicit
`--mode` overrides it. Set `TERMINALQ_BROWSER` to the browser launcher executable
when overriding the platform default (`xdg-open` on Linux or `open` on macOS);
the launcher receives only a private one-time handoff file path. Synthetic and
live stores, caches and configuration live in separate `synthetic/` and `live/`
directories. Live mode reports an unconfigured readiness state until the opt-in
local Anvil smoke adapter (`TERMINALQ_LIVE_OPT_IN` plus
`TERMINALQ_LIVE_ENDPOINT`) is supplied. Health, diagnostics and browser chrome
share the same mode and status vocabulary.

### Anvil State administration

```bash
anvil-rs status --json                         # workspace state
anvil-rs prd list --json                      # PRD states, revisions, holders
anvil-rs prd show --prd terminalq-01-foundation --json
anvil-rs list --waves --prd terminalq-01-foundation --json
anvil-rs list --waves --prd terminalq-05-qualification --json
anvil-rs web                                  # Workbench (edit/read PRDs, answer decisions)
```

The PRD decision logs cover platform rules, limits, retention, CI, visual
tolerance, accessibility sign-off, service scopes and live-smoke policy. Owner
approval is a hard human gate before planning; `terminalq-02`–`04` remain
draft until their prerequisites complete or the owner explicitly forces
approval.

## Review provenance

Three read-only reviews and five PRD drafts were produced with **GPT-6.3 Astra**
(`gpt-6.3-astra`, reached through Hermes's `openai-codex` provider) subagents on
2026-12-22; the original ticket review, room UX review, and architecture review
are preserved in `docs/astra-review/`. An earlier pass used the older GPT-6
Astra (`gpt-6-astra`); its revisions remain in Anvil State history but are
superseded by the current GPT-6.3 Astra revisions.
