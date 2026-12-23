# TerminalQ Standalone

A fresh, independently runnable rebuild of TerminalQ: a local-first application
where **multiple bots join rooms and work together in chat**, bringing tools,
memory, and services tied to their users.

This repository is the new project. No implementation from the former TerminalQ
Claude Code plugin repository is retained or imported. The approved Night Wire
mockup, its REST/SSE contract, and its backend design documents are **design
provenance** only; the PRDs below record what is deliberately carried forward,
what is rebuilt, and what is dropped.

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

Five Anvil State PRDs are authored and parsed as **draft** revisions. Their
Markdown sources live in `prds/`; the managed revisions live in the Anvil State
home workspace. **No PRD is approved** — owner review and explicit approval are
required before planning.

| PRD ID | Title | Scope | Rev | Open questions |
|---|---|---|---|---|
| `terminalq-01-foundation` | App Foundation & Night Wire Rebuild | New Rust/Browser app, fresh contract, durable store, ownership primitives, rebuilt shell, synthetic boot | 6 | 0 |
| `terminalq-02-rooms` | Rooms & Multi-Bot Conversation | Room membership/invites, messages/runs/turns, routing, artifacts, room-scoped events, chat UI | 5 | 0 |
| `terminalq-03-runtime` | Bot Harness, Tools & Grounded Execution | Bot versions/adapters, context assembly, tool registry/approvals/isolation, run lifecycle, provenance | 6 | 0 |
| `terminalq-04-memory-services` | User-Scoped Memory, Services & Privacy | Principals/authorization, ServiceBindings, disclosure consent, memory lifecycle, revocation, backup/restore | 6 | 0 |
| `terminalq-05-qualification` | Deterministic Qualification, Contracts & Release | Contract-first workflow, synthetic real-path mode, scenario matrix, CI gates, live qualification separation | 6 | 0 |

**All open decisions are resolved** — no `## Open Questions` remain. Every PRD
records its full decision log under `## Decisions` and is ready for owner
approval and planning.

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

```bash
anvil-rs status --json                         # workspace state
anvil-rs prd list --json                      # PRD states, revisions, holders
anvil-rs prd show --prd terminalq-01-foundation --json
anvil-rs web                                  # Workbench (edit/read PRDs, answer decisions)

# After owner approval only:
anvil-rs prd approve --prd <id>
anvil-rs plan --prd <id>
```

The PRD decision logs cover platform rules, limits, retention, CI, visual
tolerance, accessibility sign-off, service scopes and live-smoke policy. Owner
approval is a hard human gate before planning.

## Review provenance

Three read-only reviews and five PRD drafts were produced with **GPT-6.3 Astra**
(`gpt-6.3-astra`, reached through Hermes's `openai-codex` provider) subagents on
2026-12-22; the original ticket review, room UX review, and architecture review
are preserved in `docs/astra-review/`. An earlier pass used the older GPT-6
Astra (`gpt-6-astra`); its revisions remain in Anvil State history but are
superseded by the current GPT-6.3 Astra revisions.
