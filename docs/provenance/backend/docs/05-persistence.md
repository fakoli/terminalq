# 05 — Persistence

SQLite is the single store for the local backend. It extends the store
described in `docs/redesign.md` §3.2 (portfolio, cache, audit) with the API's
thread/event tables. One database file, WAL mode, migrations.

## 1. Location and settings

- Default: `~/.local/share/terminalq/terminalq.db` (XDG; override
  `TERMINALQ_DB_PATH`, use `:memory:` in fast unit tests).
- WAL journal, `synchronous=NORMAL`, `busy_timeout=5000`, `foreign_keys=ON`.
- File mode `0600`; directory `0700`.
- One writer at a time (SQLite writer lock); reads via connection pool. The
  local single-user load (a handful of requests/second) is far below limits.
- Schema migrations with Alembic (`backend/migrations/` or `src/terminalq_api/store/migrations/`),
  applied at startup if configured (dev) or via `terminalq-api migrate`.

## 2. Tables (sketch)

```sql
-- core (shared with redesign; shown here for context)
CREATE TABLE positions (
  symbol TEXT PRIMARY KEY, name TEXT, shares REAL, cost_basis REAL,
  market_value REAL, currency TEXT NOT NULL DEFAULT 'USD',
  source TEXT, as_of TEXT
);
CREATE TABLE targets (
  asset_class TEXT PRIMARY KEY, target_pct REAL NOT NULL
); -- eg equity 84, fixed_income 15, cash 1

-- desk
CREATE TABLE desk_session (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  session_id TEXT NOT NULL,          -- '04-C7A'
  opened_at TEXT NOT NULL,           -- ISO UTC
  mode TEXT NOT NULL,                -- synthetic | live
  active_thread_id TEXT,
  updated_at TEXT NOT NULL
);
CREATE TABLE mandates (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  risk_band TEXT NOT NULL, horizon TEXT NOT NULL, coverage TEXT NOT NULL,
  cap_pct REAL NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE mandate_history (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  risk_band TEXT, horizon TEXT, coverage TEXT, cap_pct REAL,
  changed_at TEXT NOT NULL
);

-- threads
CREATE TABLE threads (
  thread_id TEXT PRIMARY KEY,        -- th_xxxxxxxx
  question TEXT NOT NULL,
  status TEXT NOT NULL,              -- convening|ready|re_briefing|failed
  revision INTEGER NOT NULL DEFAULT 0,
  agent_count INTEGER NOT NULL,
  convened_ms INTEGER,
  focus_agent TEXT,
  starter_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  error_json TEXT,                   -- Problem or NULL
  disclaimer TEXT NOT NULL,
  lede_json TEXT,                    -- Lede or NULL (read-model convenience)
  ledger_json TEXT,                  -- Ledger or NULL
  model_meta_json TEXT               -- prompts/models for audit (not in API)
);
CREATE TABLE dispatches (
  id TEXT PRIMARY KEY,               -- d_xxxxxxxx
  thread_id TEXT NOT NULL REFERENCES threads(thread_id) ON DELETE CASCADE,
  agent_id TEXT NOT NULL,
  role TEXT NOT NULL,
  filed_at TEXT NOT NULL,
  latency_ms INTEGER NOT NULL,
  headline TEXT NOT NULL,
  body TEXT NOT NULL,
  query_text TEXT,
  dissent INTEGER NOT NULL DEFAULT 0,
  position INTEGER NOT NULL,         -- filing order
  UNIQUE (thread_id, position)
);
CREATE TABLE dispatch_sources (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  dispatch_id TEXT NOT NULL REFERENCES dispatches(id) ON DELETE CASCADE,
  label TEXT NOT NULL, detail TEXT NOT NULL, position INTEGER NOT NULL
);
CREATE TABLE ledger_entries (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  thread_id TEXT NOT NULL REFERENCES threads(thread_id) ON DELETE CASCADE,
  position INTEGER NOT NULL, tag TEXT NOT NULL, text TEXT NOT NULL,
  status TEXT NOT NULL                -- ok|flag|warn
);

-- events (SSE replay)
CREATE TABLE events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  event TEXT NOT NULL,                -- e.g. dispatch.filed
  thread_id TEXT,                     -- nullable (session/mandate events)
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE INDEX events_thread_seq ON events(thread_id, seq);

-- idempotency
CREATE TABLE idempotency_keys (
  key TEXT PRIMARY KEY,
  request_hash TEXT NOT NULL,
  response_json TEXT NOT NULL,
  created_at TEXT NOT NULL
);

-- audit (existing concept)
CREATE TABLE audit_log (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts TEXT NOT NULL, actor TEXT, action TEXT, detail_json TEXT
);
```

Notes:

- `lede_json` / `ledger_json` are denormalised read-model JSON on the thread
  row (atomic replacement on re-brief); the normalised `dispatches`,
  `dispatch_sources`, `ledger_entries` support queries and validation. Both are
  written in the same transaction.
- `events.seq` is the SSE `id`; event insertion happens in the same transaction
  as the state change (commit order defines sequence order).
- `threads.active` isn't a column; `desk_session.active_thread_id` is the
  pointer. Creating a thread updates it.
- `dispatches.position` = filing order; API `dispatches[]` is ordered by
  `position`.
- `status` enums are validated in code; add CHECK constraints if desired.

## 3. Event log and replay

- Every published event is appended to `events` before the SSE bus fans it out.
- Replay query for `Last-Event-ID=L`, optional thread filter:
  `SELECT * FROM events WHERE seq > ? [AND (thread_id = ? OR thread_id IS NULL)] ORDER BY seq`.
- Retention: keep at least 24 h and 10,000 events. A startup/periodic prune
  deletes events older than the retention window (e.g. 7 days) while keeping at
  least the last 10,000.
- If the requested `Last-Event-ID` is older than the retained window, emit
  `event: stream.reset` (`{"reason":"replay_unavailable"}`) then continue live.
- SSE fan-out queues are in-memory only; there is no outbox. Disconnected
  clients resync via replay or `GET` poll.

## 4. Write patterns / consistency

- **Create thread:** insert `threads` (rev 0) + update `desk_session` +
  insert event `thread.created` + emit `session.updated` — one transaction.
- **File dispatch:** insert `dispatches` + `dispatch_sources` + bump
  `threads.revision` and `updated_at` + insert event — one transaction; publish
  after commit with the new revision.
- **File lede / ledger:** update `threads.lede_json` / `ledger_json` +
  `ledger_entries` + revision + event — one transaction.
- **Mandate patch:** update `mandates` + insert `mandate_history` + recompute
  cap (derive; cap stored too) + event `mandate.updated` — one transaction.
  Re-brief mutations follow the normal thread-mutation pattern.
- **Idempotency:** compute `request_hash = sha256(canonical_json(body))`;
  lookup key; if found and hash matches → return stored response; if hash
  differs → 409. Store response on first success (201).
- **Crash recovery:** threads left in `convening`/`re_briefing` at startup are
  set to `failed` with `Problem(code=thread_failed, title="Interrupted")` and an
  event emitted (or resumed if a task journal exists later; not v1).

## 5. Reads / view assembly

- `GET /threads/{id}` assembles `Thread` from `threads` + ordered `dispatches`
  (+ `dispatch_sources`) + `ledger_entries`; or reads the denormalised
  `lede_json`/`ledger_json`. Use normalised tables for validation consistency;
  document one canonical path in code (recommend: denormalised JSON for
  response assembly, normalised for queries/checks).
- `GET /portfolio`: positions + targets + current mandate → weights/cap status
  computed by `PortfolioService` (not stored).
- `GET /agents`: roster static + live status derived from current thread state
  (`ready`, `reading`, `dissent`, `watching`). Agent status need not be stored
  per thread; derive from thread status + dissent dispatch, or persist a small
  `agent_state` table if observed statuses matter for replay. **Decision:** keep
  agent states ephemeral in-process + in the events log; mismatch is resolved
  by `GET /agents` recompute.

## 6. Data ownership and privacy

- The DB holds the user's private book and all generated research; it never
  leaves the machine. Backups/copies inherit the same 0600 posture.
- No API keys or secrets are stored in the DB (keys stay in `~/.env`).
- Audit log redacts sensitive args (same rule as the MCP audit trail).
- Synthetic mode uses the authored demo book/scenarios; it must not mix with
  live book rows (separate demo dataset or a mode flag in the DB; recommend a
  separate DB file `terminalq-demo.db` or a `mode` column on session + fixtures
  served from code rather than tables in synthetic mode). **Decision:** in
  synthetic mode, fixtures are served from code and the DB is not required;
  live mode uses the DB. This keeps tests hermetic and prevents demo/live
  leakage.

## 7. Migrations and versioning

- Alembic `versions/` with one migration per change; schema version exposed in
  `/health` as `schema_version` (optional field; additive in future contract
  revision).
- Tests run migrations against a temporary DB; a golden migration test asserts
  the schema matches the models.
- Future: positions lots, follow-up turns table (`thread_turns`), exports.
