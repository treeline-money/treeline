-- Up to when each account has everything from its bank, so that the next sync knows where
-- to continue. Its latest transaction doesn't say: a savings account can go without one
-- for months. An account isn't in here until a sync got everything.
--
-- Not a column of sys_accounts, because a computer with an older version couldn't merge
-- that with its own.
CREATE TABLE IF NOT EXISTS sys_account_syncs (
    account_id VARCHAR PRIMARY KEY,
    last_synced_at TIMESTAMP NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT current_timestamp
);
