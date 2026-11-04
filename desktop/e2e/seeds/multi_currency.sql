-- Multi-currency seed: adds a BRL and a EUR account (with balance history) on top of net_worth.sql.
-- Used to verify per-account currency display and that totals never add different currencies together.

INSERT INTO sys_accounts (account_id, name, account_type, classification, institution_name, currency, is_manual, created_at, updated_at) VALUES
  (uuid()::VARCHAR, 'Nubank Conta', 'depository', 'asset', 'Nubank', 'BRL', true, now(), now()),
  (uuid()::VARCHAR, 'N26 Girokonto', 'depository', 'asset', 'N26', 'EUR', true, now(), now());

INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, created_at, updated_at, source)
SELECT uuid()::VARCHAR, a.account_id, v.balance, v.snapshot_time, now(), now(), 'seed'
FROM sys_accounts a
JOIN (VALUES
  ('Nubank Conta', 8200.00, TIMESTAMP '2026-02-01 12:00:00'),
  ('Nubank Conta', 9100.50, TIMESTAMP '2026-03-01 12:00:00'),
  ('Nubank Conta', 10000.00, TIMESTAMP '2026-04-01 12:00:00'),
  ('N26 Girokonto', 4500.00, TIMESTAMP '2026-02-01 12:00:00'),
  ('N26 Girokonto', 4750.25, TIMESTAMP '2026-03-01 12:00:00'),
  ('N26 Girokonto', 5000.00, TIMESTAMP '2026-04-01 12:00:00')
) AS v(name, balance, snapshot_time) ON a.name = v.name;

UPDATE sys_accounts a SET balance = (SELECT balance FROM sys_balance_snapshots s WHERE s.account_id = a.account_id ORDER BY snapshot_time DESC LIMIT 1)
WHERE a.currency <> 'USD';
