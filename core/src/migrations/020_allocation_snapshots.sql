-- Asset-class breakdowns of securities, as dated snapshots.
--
-- Providers don't report what a fund holds, so breakdowns are written by the
-- user or an agent (tl holdings classify / the holdings_classify tool), with
-- the source they came from. One row per security per breakdown date. The
-- breakdown is nested, so a snapshot is replaced and hub-merged as one unit
-- and always sums to 1. A new breakdown adds a row and old ones are kept, so
-- history can use a fund's mix as it was (target-date funds drift every year).
--
--   asset_class: stock, bond, real_estate, cash, other
--   region:      domestic (the user's home market), international, or NULL
--                (not specified). Only stock, bond and real_estate have one.
--
-- There are no views over this table on purpose: which breakdown applies to a
-- holdings snapshot is interpretation, documented as tested queries in the
-- query cookbook.
CREATE TABLE IF NOT EXISTS sys_allocation_snapshots (
    security_key VARCHAR NOT NULL,
    as_of DATE NOT NULL,
    name VARCHAR,
    breakdown STRUCT(asset_class VARCHAR, region VARCHAR, weight DECIMAL(7,6))[] NOT NULL,
    source VARCHAR,
    created_at TIMESTAMP NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (security_key, as_of)
);
