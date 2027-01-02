-- Schema version 7: Owner-private portfolio desk & room chart snapshots (PRD-13).
-- Creates registered tables cleanly on fresh install and upgrades from version 6.

CREATE TABLE IF NOT EXISTS owner_portfolio_state (
    mode TEXT NOT NULL,
    owner_principal_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    base_currency TEXT NOT NULL,
    single_name_cap_tenths_pct INTEGER NOT NULL,
    target_equity_tenths_pct INTEGER NOT NULL,
    target_fixed_income_tenths_pct INTEGER NOT NULL,
    target_cash_tenths_pct INTEGER NOT NULL,
    positions_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (mode, owner_principal_id)
);

CREATE TABLE IF NOT EXISTS owner_portfolio_idempotency (
    mode TEXT NOT NULL,
    owner_principal_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_sha256 TEXT NOT NULL,
    response_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (mode, owner_principal_id, idempotency_key)
);

CREATE TABLE IF NOT EXISTS room_chart_snapshots (
    snapshot_id TEXT NOT NULL PRIMARY KEY,
    room_id TEXT NOT NULL,
    contribution_id TEXT NOT NULL,
    author_principal_id TEXT NOT NULL,
    view TEXT NOT NULL,
    card_json TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    disclosure_id TEXT,
    created_at TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS room_chart_snapshots_disclosure_unique_idx
    ON room_chart_snapshots(disclosure_id)
    WHERE disclosure_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS room_chart_snapshot_idempotency (
    room_id TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_sha256 TEXT NOT NULL,
    response_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (room_id, principal_id, idempotency_key)
);
