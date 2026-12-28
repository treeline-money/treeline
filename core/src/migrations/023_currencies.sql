-- What a budget category counts, and what's left of it, is in one currency. Empty as long
-- as there's only one. The plugin adds these too, but those tables came with Treeline (see
-- 009), and the queries in the docs have to work before the app is opened.
ALTER TABLE IF EXISTS plugin_budget.categories ADD COLUMN IF NOT EXISTS currency VARCHAR;
ALTER TABLE IF EXISTS plugin_budget.rollovers ADD COLUMN IF NOT EXISTS currency VARCHAR;

-- An account can hold positions in different currencies, and those can't be added
-- together: `weight` is the share of what the account holds in the same currency.
-- And a position without a currency has the one of its account.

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
    p.value / nullif(sum(p.value) OVER (
        PARTITION BY s.account_id, s.as_of, coalesce(p.currency, s.currency, a.currency)
    ), 0) AS weight,
    coalesce(p.currency, s.currency, a.currency) AS currency,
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
    p.value / nullif(sum(p.value) OVER (
        PARTITION BY s.account_id, coalesce(p.currency, s.currency, a.currency)
    ), 0) AS weight,
    coalesce(p.currency, s.currency, a.currency) AS currency,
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
