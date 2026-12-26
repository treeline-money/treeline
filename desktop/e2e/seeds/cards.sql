-- A card that's owed on, one that's overpaid, and an overdrawn bank account
INSERT INTO sys_accounts (account_id, name, account_type, classification, currency, is_manual, created_at, updated_at)
VALUES
  ('11111111-1111-1111-1111-111111111111', 'Visa', 'credit', 'liability', 'USD', true, now()::TIMESTAMP, now()::TIMESTAMP),
  ('22222222-2222-2222-2222-222222222222', 'Overpaid', 'credit', 'liability', 'USD', true, now()::TIMESTAMP, now()::TIMESTAMP),
  ('33333333-3333-3333-3333-333333333333', 'Overdrawn', 'depository', 'asset', 'USD', true, now()::TIMESTAMP, now()::TIMESTAMP);
INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source, created_at, updated_at)
SELECT uuid()::VARCHAR, account_id, balance, '2026-04-20 12:00:00', 'sync', now()::TIMESTAMP, now()::TIMESTAMP
FROM (VALUES
  ('11111111-1111-1111-1111-111111111111', -425),
  ('22222222-2222-2222-2222-222222222222', 20),
  ('33333333-3333-3333-3333-333333333333', -50)) t(account_id, balance);
