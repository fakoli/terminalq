# TerminalQ Tickets

Work queue for known defects and improvements. Each ticket is a self-contained
brief: problem, evidence, files, and acceptance criteria.

**Severity:** `Critical` (tool unusable) · `High` (wrong results or broken workflow) · `Medium` (correctness/robustness risk) · `Low` (hygiene)
**Status:** `Open` · `Fixed` (fix + regression test in working tree)

| ID | Title | Severity | Status |
|----|-------|----------|--------|
| [TQ-001](TQ-001-screener-csv-schema.md) | Screener drops every S&P 500 name/sector (CSV header drift) | Critical | Fixed |
| [TQ-002](TQ-002-chart-allocation-crash.md) | `terminalq_chart_allocation` crashes on every portfolio | Critical | Fixed |
| [TQ-003](TQ-003-yfinance-dividends-tz.md) | yfinance dividends always fail (tz-aware index) + frequency miscomputed | Critical | Fixed |
| [TQ-004](TQ-004-holdings-required-columns.md) | Holdings parser always warns "missing market value" | Low | Fixed |
| [TQ-005](TQ-005-command-tool-names.md) | Three slash commands reference nonexistent MCP tools | High | Fixed |
| [TQ-006](TQ-006-screener-completeness.md) | Screener `is_complete` is inverted; numeric filters silently partial | High | Open |
| [TQ-007](TQ-007-economic-calendar-403.md) | Economic calendar returns HTTP 403 on Finnhub free tier | High | Open |
| [TQ-008](TQ-008-dividend-fallback-yield.md) | Polygon dividend fallback has no yield; annual dividend ignores frequency | Medium | Open |
| [TQ-009](TQ-009-risk-date-alignment.md) | Risk metrics align price series by position, not date | High | Open |
| [TQ-010](TQ-010-markdown-table-parsers.md) | Markdown table parsers mis-parse multi-table files and RSU separators | Medium | Open |
| [TQ-011](TQ-011-provider-error-handling.md) | Providers can raise on uncaught httpx / JSON errors | High | Open |
| [TQ-012](TQ-012-reference-path-wording.md) | Error messages and docs point at repo `reference/` instead of `~/.terminalq/` | Medium | Open |
| [TQ-013](TQ-013-magic-constants.md) | Hard-coded constants bypass `config.py` | Low | Open |
| [TQ-014](TQ-014-budget-accounting.md) | Budget accounting counts failed and rejected API calls | Medium | Open |
| [TQ-015](TQ-015-utc-timestamps.md) | Timestamps use local time instead of UTC | Low | Open |
| [TQ-016](TQ-016-atomic-cache-writes.md) | Cache writes are not atomic | Low | Open |
| [TQ-017](TQ-017-docs-drift.md) | Docs and manifests drift from reality (tool/command/test counts, paths) | Medium | Open |
| [TQ-018](TQ-018-setup-script-stale.md) | `setup.sh` prints stale command name and a blocking "test the server" step | Low | Open |
| [TQ-019](TQ-019-allocation-static-values.md) | Allocation uses static values and rounding drift; cache ignores file changes | Medium | Open |
| [TQ-020](TQ-020-ci-lint-smoke.md) | CI never runs ruff; no in-repo smoke test | Low | Open |
| [TQ-021](TQ-021-agent-instructions.md) | Improve agent instructions: AGENTS.md + CLAUDE.md pointer | Medium | Fixed |
| [TQ-022](TQ-022-session-hook-env.md) | SessionStart hook ignores `~/.env`, reports false "degraded" | Medium | Open |
| [TQ-023](TQ-023-redesign-v2.md) | **Epic:** Redesign TerminalQ v2 — architecture, tools, data layer, workflows (`docs/redesign.md`) | High | Open (design draft) |
| [TQ-024](TQ-024-web-ui-build.md) | Build Night Wire web UI against the REST contract (M1–M3) | High | Open (spec + scaffold ready) |
| [TQ-025](TQ-025-rest-backend.md) | Implement REST backend (`backend/docs/` design → synthetic Phase 0 → live) | High | Open (design complete) |

## Working a ticket

1. Reproduce with the evidence in the ticket (or write the failing test first).
2. Keep the fix scoped to the ticket; add a regression test under `tests/`.
3. `uv run pytest` must stay green (contract tests included).
4. Move the row to `Fixed` and add a `## Resolution` note to the ticket.
