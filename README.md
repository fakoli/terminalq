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
| `terminalq-01-foundation` | App Foundation & Night Wire Rebuild | New repo/app, fresh contract, durable store, ownership primitives, rebuilt shell, synthetic boot | 4 | 8 |
| `terminalq-02-rooms` | Rooms & Multi-Bot Conversation | Room membership/invites, messages/runs/turns, routing, artifacts, room-scoped events, chat UI | 3 | 9 |
| `terminalq-03-runtime` | Bot Harness, Tools & Grounded Execution | Bot versions/adapters, context assembly, tool registry/approvals/isolation, run lifecycle, provenance | 4 | 8 |
| `terminalq-04-memory-services` | User-Scoped Memory, Services & Privacy | Principals/authorization, ServiceBindings, disclosure consent, memory lifecycle, revocation, backup/restore | 4 | 8 |
| `terminalq-05-qualification` | Deterministic Qualification, Contracts & Release | Contract-first workflow, synthetic real-path mode, scenario matrix, CI gates, live qualification separation | 4 | 8 |

**41 open decisions** are listed under `## Open Questions` in the five PRDs.
The highest-leverage ones to settle first:

1. Is launch **finance-first** (Night Wire workflows) or a **general rooms
   workspace** with finance as one bot/service collection?
2. One local owner at launch, or invitation-only **shared human rooms**?
3. Default room routing: **mention-only** or **coordinator-led**?
4. First live harness/model and initial tool set (recommend read-only tools,
   broker-enforced harness)?
5. Memory backend and retention/deletion defaults; initial service connections
   (recommend read-only portfolio, market data, watchlist).
6. Supported platform/browser matrix, performance targets, and accessibility
   gate (recommend WCAG 2.2 AA + manual screen-reader review).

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

Waiting on owner decisions is intentional: the PRDs record owner choices as
open questions, and approval is a hard human gate.

## Review provenance

Three read-only reviews and five PRD drafts were produced with **GPT-6.3 Astra**
(`gpt-6.3-astra`, reached through Hermes's `openai-codex` provider) subagents on
2026-12-22; the original ticket review, room UX review, and architecture review
are preserved in `docs/astra-review/`. An earlier pass used the older GPT-6
Astra (`gpt-6-astra`); its revisions remain in Anvil State history but are
superseded by the current GPT-6.3 Astra revisions.
