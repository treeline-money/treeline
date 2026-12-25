-- An account with a balance from the bank and one that was typed in, both from
-- before the transactions in checking.csv
INSERT INTO sys_accounts (account_id, name, account_type, currency, created_at, updated_at)
VALUES ('11111111-1111-1111-1111-111111111111', 'Checking', 'depository', 'USD', now()::TIMESTAMP, now()::TIMESTAMP);
INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source, created_at, updated_at)
VALUES
  ('22222222-2222-2222-2222-222222222221', '11111111-1111-1111-1111-111111111111', 5000, '2026-01-15 12:00:00', 'manual', now()::TIMESTAMP, now()::TIMESTAMP),
  ('22222222-2222-2222-2222-222222222222', '11111111-1111-1111-1111-111111111111', 4000, '2026-04-03 12:00:00', 'sync', now()::TIMESTAMP, now()::TIMESTAMP);
