-- Accounts in different currencies, one of them with points from a bank.

INSERT INTO sys_accounts (account_id, name, account_type, classification, currency, is_manual, sf_id, created_at, updated_at) VALUES
  ('usd', 'Checking', 'checking', 'asset', 'USD', true, NULL, now(), now()),
  ('card', 'Card', 'credit', 'liability', 'USD', true, NULL, now(), now()),
  ('brl', 'Nubank', 'checking', 'asset', 'BRL', true, NULL, now(), now()),
  ('eur', 'N26', 'savings', 'asset', 'EUR', true, NULL, now(), now()),
  ('cad', 'Tangerine', 'checking', 'asset', 'CAD', true, NULL, now(), now()),
  ('jpy', 'Tokyo', 'checking', 'asset', 'JPY', true, NULL, now(), now()),
  ('miles', 'Miles', NULL, 'asset', 'https://www.example.com/flight-miles', false, 'ACT-1', now(), now());

INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, created_at, updated_at, source)
SELECT uuid()::VARCHAR, account_id, balance, snapshot_time, now(), now(), 'manual'
FROM (VALUES
  ('usd', 900.00, TIMESTAMP '2026-03-01 23:59:59'), ('usd', 1000.00, TIMESTAMP '2026-04-01 23:59:59'),
  ('card', -300.00, TIMESTAMP '2026-04-01 23:59:59'),
  ('brl', 9000.00, TIMESTAMP '2026-03-01 23:59:59'), ('brl', 10000.50, TIMESTAMP '2026-04-01 23:59:59'),
  ('eur', 5000.00, TIMESTAMP '2026-04-01 23:59:59'),
  ('cad', 2500.00, TIMESTAMP '2026-04-01 23:59:59'),
  ('jpy', 750000.00, TIMESTAMP '2026-04-01 23:59:59'),
  ('miles', 42000.00, TIMESTAMP '2026-04-01 23:59:59')
) AS v(account_id, balance, snapshot_time);

INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, created_at, updated_at)
VALUES (uuid(), 'brl', 1000.50, 'Salary', '2026-04-01', '2026-04-01', now(), now()),
       (uuid(), 'brl', -45.90, 'Padaria', '2026-03-20', '2026-03-20', now(), now()),
       (uuid(), 'usd', -12.30, 'Diner', '2026-03-19', '2026-03-19', now(), now()),
       (uuid(), 'usd', -7.70, 'Bakery', '2026-03-18', '2026-03-18', now(), now()),
       (uuid(), 'cad', -20.00, 'Hardware', '2026-03-17', '2026-03-17', now(), now());
