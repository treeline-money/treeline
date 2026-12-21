-- Investment holdings, opt-in per account (accountSettings.<id>.holdings).
--
-- One row per account per sync day (as_of, UTC). The positions of that day
-- are nested in the row, so a snapshot is one unit everywhere: sync replaces
-- it whole, retention keeps or drops it whole, and hub merges compare it by
-- (account_id, as_of). A row with no positions means the account was synced
-- and holds nothing; no row means it wasn't synced that day.
--
-- Nested positions cost the same space as one row per position, and avoid a
-- per-position key index that would triple the file for large portfolios.
--
-- Retention (applied after each holdings sync): snapshots from the last 90
-- days are kept; older ones only if they are the account's latest snapshot in
-- their calendar month (UTC).
--
-- Query the holdings / holdings_history views rather than this table.
CREATE TABLE IF NOT EXISTS sys_holding_snapshots (
    account_id VARCHAR NOT NULL,
    as_of DATE NOT NULL,
    total_value DECIMAL(18,2),
    position_count INTEGER NOT NULL,
    currency VARCHAR,
    source VARCHAR NOT NULL,
    positions STRUCT(
        security_key VARCHAR,
        name VARCHAR,
        ticker VARCHAR,
        cusip VARCHAR,
        isin VARCHAR,
        figi VARCHAR,
        quantity DECIMAL(24,8),
        price DECIMAL(24,8),
        value DECIMAL(18,2),
        cost_basis DECIMAL(18,2),
        currency VARCHAR
    )[] NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (account_id, as_of)
);

-- Every stored position, one row each. Holdings break down an account's
-- balance: never add them to net worth on top of balances.
CREATE OR REPLACE VIEW holdings_history AS
SELECT
    s.account_id,
    coalesce(a.nickname, a.name) AS account_name,
    s.as_of,
    p.security_key,
    p.name,
    p.ticker,
    p.cusip,
    p.isin,
    p.figi,
    p.quantity,
    p.price,
    p.value,
    p.cost_basis,
    p.value - p.cost_basis AS gain,
    p.value / nullif(sum(p.value) OVER (PARTITION BY s.account_id, s.as_of), 0) AS weight,
    coalesce(p.currency, s.currency) AS currency,
    s.source
FROM (
    SELECT account_id, as_of, currency, source, unnest(positions) AS p
    FROM sys_holding_snapshots
) s
LEFT JOIN sys_accounts a ON a.account_id = s.account_id;

-- The latest snapshot per account. Self-contained (no view-on-view): the
-- encrypt/decrypt export-import recreates views in an order that can't be
-- relied on. Both views unnest in the select list, not as a lateral join,
-- which DuckDB can't re-import next to a LEFT JOIN.
CREATE OR REPLACE VIEW holdings AS
SELECT
    s.account_id,
    coalesce(a.nickname, a.name) AS account_name,
    s.as_of,
    p.security_key,
    p.name,
    p.ticker,
    p.cusip,
    p.isin,
    p.figi,
    p.quantity,
    p.price,
    p.value,
    p.cost_basis,
    p.value - p.cost_basis AS gain,
    p.value / nullif(sum(p.value) OVER (PARTITION BY s.account_id), 0) AS weight,
    coalesce(p.currency, s.currency) AS currency,
    s.source
FROM (
    SELECT account_id, as_of, currency, source, unnest(positions) AS p
    FROM (
        SELECT *, max(as_of) OVER (PARTITION BY account_id) AS latest_as_of
        FROM sys_holding_snapshots
    )
    WHERE as_of = latest_as_of
) s
LEFT JOIN sys_accounts a ON a.account_id = s.account_id;
