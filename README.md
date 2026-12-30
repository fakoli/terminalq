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

Contributors and coding agents: read `AGENTS.md` for repository layout,
verification commands, contract rules, and design provenance boundaries.

## License

TerminalQ’s original code and the six bot portraits are available under the
[Apache License 2.0](LICENSE), including for commercial use. Third-party
software and fonts retain their own licenses. See the [license inventory and
distribution notes](docs/licensing.md) for attribution, archived design
material and the separate rights needed for live data.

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
- **Quiet professional workspace.** A shared conversation layout for every
  room. Night Wire keeps specialist research, visible dissent, inspectable
  evidence and versioned briefings. [DESIGN.md](DESIGN.md) governs appearance.
- **Deterministic qualification.** Synthetic mode exercises the real database,
  migrations, authorization, scheduler, event log, and SSE with blocked
  external networking and no credentials.
- **Local-first and explicit.** Loopback binding, authenticated principals,
  credentials in an OS store/broker, paid execution disabled unless authorized,
  no trading or money movement.

## Architecture & PRDs

PRDs 01–10 are complete (**132/132** active tasks done, **0** open, **5**
withdrawn after scope splits). [PRD 11](prds/terminalq-11-native-accounts.md)
adds [optional workspace accounts](#workspace-accounts) and shared room access.

| PRD ID | Title | Scope | Rev | Status | Total | Done | Open | Waves |
| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: |
| `terminalq-01-foundation` | App Foundation & Night Wire Rebuild | New Rust/Browser app, fresh contract, durable store, ownership primitives, rebuilt shell, synthetic boot | 10 | complete | 29 | 25 | 0 | 0 |
| `terminalq-02-rooms` | Rooms & Multi-Bot Conversation | Room membership/invites, messages/runs/turns, routing, artifacts, room-scoped events, chat UI | 7 | complete | 14 | 14 | 0 | 0 |
| `terminalq-03-runtime` | Bot Harness, Tools & Grounded Execution | Bot versions/adapters, context assembly, tool registry/approvals/isolation, run lifecycle, provenance | 7 | complete | 14 | 14 | 0 | 0 |
| `terminalq-04-memory-services` | User-Scoped Memory, Services & Privacy | Principals/authorization, ServiceBindings, disclosure consent, memory lifecycle, revocation, backup/restore | 7 | complete | 13 | 13 | 0 | 0 |
| `terminalq-05-qualification` | Deterministic Qualification, Contracts & Release | Contract-first workflow, synthetic real-path mode, scenario matrix, CI gates, live qualification separation | 11 | complete | 19 | 18 | 0 | 0 |
| `terminalq-06-night-wire` | Night Wire Finance Room & Impeccable Visual Parity | Pure `terminalq-finance` valuation/cap/drift engine, 5-agent preset, versioned mandate re-briefing, pixel-faithful Night Wire UI | 3 | complete | 12 | 12 | 0 | 0 |
| `terminalq-07-live-intelligence` | Live Local Intelligence, Portfolio Ingestion & Market Adapters | Isolated live CSV/JSON portfolio ingestion, read-only Market/FRED/SEC adapters, conflict ledger, local Anvil 5-agent live orchestration | 1 | complete | 10 | 10 | 0 | 0 |
| `terminalq-08-spine-security-contracts` | Event Spine, Security & Contract Hardening | Privacy SSE isolation, deletion-safe replay, SQLite concurrency, MSRV 1.85, worker custody, health/diagnostics/mode, CI gates | 2 | complete | 9 | 9 | 0 | 0 |
| `terminalq-09-runtime-live-wiring` | Live Runtime Wiring & Chat-Room Orchestration | `tq start` runtime/lifecycle wiring, live SSE, FX-normalized portfolio unity, revocation/FRED fixes, collapsed threads, `APPROVE ONCE` resume | 3 | complete | 9 | 9 | 0 | 0 |
| `terminalq-10-chat-room-ui-v2` | Night Wire v2 Chat-Room UI & Visual Parity Gate | Visible privacy drawer, `rooms.css` consolidation, collapsed specialist threads, `@mention` preview, unmasked fold/PNG/axe E2E, `assets/web/` rebuild | 3 | complete | 8 | 8 | 0 | 0 |

**All open decisions are resolved** — no `## Open Questions` remain. Every PRD
records its full decision log under `## Decisions`.

## Planned task queue (approved PRDs)

**137 total tasks** across all 10 approved PRDs (**132 done**, **0 open**, and
**5 withdrawn** after splitting into smaller scoped tasks). All tasks carried a
priority score and coverage-marked verification commands.

Scoring rubric: **critical** = release-gating invariant, security, data-loss or
contract gate; **high** = core user-visible path or integration; **medium** =
policy/guard support. Earlier oversized tasks were split into focused units:

- `T101` → `T119`–`T122` (workspace/domain, store+runtime, API+CLI, browser+CI)
- `T105` → `T123`–`T125` (contract+validator, golden REST examples, SSE transcript+matrix)
- `T113` → `T126`–`T127` (server persistence/API, browser reopen)
- `T116` → `T128`–`T129` (visual shell, recovery states)
- `T501` → `T518`–`T519` (contract/traceability scripts, CI drift gates)
- `T804` → `T804`, `T808`; `T807` → `T807`, `T809` (MSRV 1.85 and CI/docs scope splits)
- `T903` → `T908`, `T903`; `T906` → `T909`, `T906` (FX normalization and room-policy/rebrief scope splits)
- `T1001` → `T1008`, `T1001` (Rust HTML shell ready-banner vs React shell mount)

Priority split across all 137 tasks (**72 critical / 62 high / 3 medium**):

- `terminalq-01-foundation`: 9 critical / 20 high (25 done, 0 open, 4 withdrawn)
- `terminalq-02-rooms`: 9 critical / 5 high (14 done, 0 open)
- `terminalq-03-runtime`: 11 critical / 3 high (14 done, 0 open)
- `terminalq-04-memory-services`: 10 critical / 3 high (13 done, 0 open)
- `terminalq-05-qualification`: 10 critical / 7 high / 2 medium (18 done, 0 open, 1 withdrawn)
- `terminalq-06-night-wire`: 7 critical / 5 high (12 done, 0 open)
- `terminalq-07-live-intelligence`: 5 critical / 5 high (10 done, 0 open)
- `terminalq-08-spine-security-contracts`: 4 critical / 4 high / 1 medium (9 done, 0 open)
- `terminalq-09-runtime-live-wiring`: 4 critical / 5 high (9 done, 0 open)
- `terminalq-10-chat-room-ui-v2`: 3 critical / 5 high (8 done, 0 open)

## Locked decisions (folded into PRDs)

Owner decisions recorded under `## Decisions` in the PRDs:

- **Stack:** Rust Cargo workspace (Axum + Tokio, SQLite WAL, SQLx migrations)
  backend + React 19 / TypeScript / Vite browser application; OpenAPI 3.1 + SSE
  contract unchanged.
- **Delivery:** local-first browser application served on `127.0.0.1` first
  (`tq setup`, `tq start`, `tq diagnose`); hosted deployment out of scope.
  Native packaging deferred; later native client is GPUI, not Tauri.
- **Sign-in.** Local workspaces keep their original launcher. Enrolled
  workspaces use [native accounts](#workspace-accounts). Both issue an
  HttpOnly, SameSite=Strict cookie.
- **Identity.** One local owner manages accounts. People join individual
  general rooms by invitation and can post or read according to their room role.
- **Routing:** selected recipients and resolved @mentions by default;
  coordinator-led replies opt-in by the owner.
- **Room layout.** The owner refreshed the visual system after PRDs 06 and 10.
  Follow the [current component rules](DESIGN.md#components) and
  [browser checks](docs/night-wire-parity.md). Keep finance panels specific to
  Night Wire and each contribution attributable to its author.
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
tq setup [--home PATH] [--mode synthetic|live] [--accounts]

# Serve the local browser application on 127.0.0.1:7313 (use --port 0 for ephemeral)
tq start [--home PATH] [--mode synthetic|live] [--port N] [--allowed-origin URL]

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

For an authenticated local router, point `TERMINALQ_LIVE_ROUTER_KEY_FILE`
at a private file outside the checkout with the router key on one line.
Use an absolute path to a regular file with owner-only permissions (0600 on Unix).
Limit the grant to the configured local chat model and chat completions. This
setting requires live opt-in and the exact configured loopback endpoint.
It is ignored in synthetic mode. Restart the live process after rotating
the key. No paid provider or external fallback is enabled.

When the router grants a specific model alias, set `model_id` under `[live]`
in the workspace’s `live/config.toml` before the first live start. For example,
use `model_id = "llm.primary"` for a grant restricted to that alias. A healthy
router can reject chat requests for the default `local-configured` model.

### Workspace accounts

For a separate preview with real sign-in and synthetic research data, run
these commands from the repository root. Choose an unused home directory.

```sh
cargo build --locked --bin tq
./target/debug/tq setup --accounts --mode synthetic --home ~/.tq-preview
./target/debug/tq start --mode synthetic --home ~/.tq-preview --port 0
```

Create the owner once in a local terminal. Choose a username of 3–32 letters,
digits, underscores or hyphens starting with an ASCII letter. Use a password
of 15–128 characters. Open the loopback URL printed by `start`. On subsequent
runs use just the last command. Workspaces without accounts keep the launcher.

1. Select your initials, then **People** and **Add member**. Share the
   temporary password privately. The member chooses a new one at first sign-in.
2. Create a general room and use **Room access** to invite a person as a
   **Member** (read and post) or **Read only**. They review the room and
   history scope before accepting. Night Wire stays private to the owner.
3. Revoke a pending invitation, change a role or remove access in **Room
   access**. Under **People**, disabling an account or resetting its password
   ends its sessions. Enabling it restores access to existing memberships.
   Changing your own password signs you out on every device.

Accounts are local to the chosen home and mode. No public signup, external
identity provider or live data service is required. Keep the owner password
safe. There is no owner reset flow. With the app stopped, protect and back up
the private mode directory as a unit. The application store backup alone
omits `accounts.sqlite3` and `accounts.enabled`. Startup stops if one is missing.

### Rooms and charts

New rooms appear in other open owner windows without changing the current
room or draft. Other people see only rooms they have joined. Select a room
title to see every message available to you. Expand the owner
to find the room’s bots. A name filter only changes what you see. To answer
someone, hover over a post or focus it with the keyboard and choose **Reply**.
On touch screens the action stays visible. Use **Format message** to apply
headings or lists, then **Preview** to check the result. Bot handles in inline
code or fenced examples are literal.

In a live workspace the owner can open **Chart** in the room header, enter a
stock or ETF ticker and choose **View chart**. Choose a period from one month
to one year, then use **Candles** or **Line**. Point at a session or move
the slider with the arrow keys. The displayed day, open, high, low, close and
volume follow the selection. The line uses daily closes. Incomplete price
rows leave gaps and the chart reports omissions.

This personal research preview sends a ticker and period to Yahoo Finance.
It does not publish a chart to the room, send holdings or create evidence.
The data may be delayed. Check [provider rights](https://help.yahoo.com/kb/SLN2352.html)
before commercial use or redistribution. The Apache license covers original
code, and separate terms apply to market data.

For a room discussion, open a bot’s **Tools & skills** and select **Price
history**, then **Save changes**. The bot also needs internet access and
permission to reach `query1.finance.yahoo.com`. **Market quotes** is a
separate choice. Ask the bot for a ticker and time period, for example
`@atlas Compare the last three months of MSFT daily closes.` The bot makes
its own request. Everyone with access to the reply can read the result.
The history tool compares available closing prices, excludes dividends and
reports gaps. The latest session can still be in progress.

## Design review provenance

Pre-PRD ticket, room UX, and architecture reviews are preserved as read-only
design provenance under `docs/astra-review/`. The PRD decision logs cover
platform rules, limits, retention, CI, visual tolerance, accessibility
sign-off, service scopes, and live-smoke policy.
