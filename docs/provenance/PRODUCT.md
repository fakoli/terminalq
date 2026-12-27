# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Stack

delegated: single self-contained HTML/CSS/JS mockup (no build step), opened directly in a local desktop browser preview; chosen because the deliverable is a design mockup, not a deployed app.

## Users

*(Inferred from the explicit brief — the interview questions timed out with no answer.)*

A personal investor / TerminalQ user working with their own portfolio and watchlist, on a desktop, in an evening/dark-room session, for long stretches of attention. They want the desk to know their holdings, their mandate and their history so they do not have to re-explain context on every question.

Secondary (demonstration): the same screen doubles as the design artefact that shows how a multi-agent desk works.

## Product Purpose

A terminal-like mockup where the user works with a **desk of specialist AI agents** instead of a single chat prompt. Each agent carries a role, a mandate, live state and domain knowledge; together they convene around a user question, contribute sourced dispatches, disagree when warranted, and leave the final synthesis and provenance in one place. Success means the user can ask one question and receive a multi-expert answer they can audit, or address a specific agent to go deeper.

## Positioning

Not another single-assistant finance chat and not a command catalogue. The desk is **configured to the user** (mandate, portfolio, watchlist, tone of voice, coverage) and **composes its response around that configuration**: agents are named specialists with visible reasoning states, each dispatch cites its sources, dissents are explicit, and changing the mandate re-wires the desk's synthesis. The mechanism a neighbour could not truthfully copy is *the configured desk plus the provenance ledger*.

## Operating Context

- Desktop web, wide screen (preview pane ~960px, full desktop 1440px), dark ambient light.
- Keyboard-first: one ask input, quick function chips, agent mentions (`@risk`), `/` focus.
- The user is watching a portfolio and a short watchlist; the mockup is a design artefact with **clearly labelled synthetic data**.
- Sessions are persistent: the desk remembers the mandate and the current question thread.

## Capabilities and Constraints

- Mockup only: no backend, no real market data, no external network calls at runtime.
- Clearly labelled synthetic data: fictional prices and events under real tickers, marked "synthetic" in the chrome and footer.
- Interactions to demonstrate: convening on load, ask input retriggers the desk, addressing an agent, filtering by agent, expanding provenance, editing the mandate (risk band / horizon / tone) which visibly changes the Chief's synthesis line and session signature.
- No order execution, no trading, no account credentials.

## Brand Commitments

From the repo's Bloomberg Terminal research (`docs/research/`), treated as binding for this mockup:

- **Amber-on-dark** primary palette; colour is semantic (red = risk/dissent/stop, green = action/positive, yellow = section/category labels, blue = system/provenance).
- **Dense, tabular, monospaced data**; panels and a command grammar; every number carries a source and timestamp.
- Identity: a recognizable desk product, not a generic chat UI.

## Evidence on Hand

- Research corpus: `docs/research/` (origin, product anatomy, design language, AI patterns, competition, implications).
- Redesign doc: `docs/redesign.md` (envelope/provenance model, tool surface thinking).
- No real user data is used; all figures authored for the mockup are synthetic and labelled.

## Product Principles

1. **The desk answers as a desk.** One question convenes every relevant specialist; the synthesis is attributed, not anonymous.
2. **Provenance is part of the answer.** Every number has a source chip, an as-of time and a way to show the query.
3. **Configuration is the experience.** The user's mandate shapes which agents speak, what they flag and how the Chief concludes.
4. **Disagreement is visible.** A dissent is surfaced, not smoothed away.
5. **Quiet machinery, loud facts.** The chrome recedes; the numbers, sources and the one decision line carry the weight.

## Accessibility & Inclusion

- Keyboard-reachable controls and visible focus rings.
- Respects `prefers-reduced-motion`.
- Body text contrast ≥ 4.5:1 on the dark ground; semantic colour is never the only signal (red dissent also carries a label/icon).
