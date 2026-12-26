-- A made-up bank connection, with an account that isn't in the app's settings yet
INSERT INTO sys_integrations (integration_name, integration_settings, created_at, updated_at)
VALUES ('simplefin', '{"accessUrl": "https://made-up.invalid/simplefin", "accountSettings": {"bank-2": {"balancesOnly": true, "holdings": true}}}', now()::TIMESTAMP, now()::TIMESTAMP);
INSERT INTO sys_accounts (account_id, name, institution_name, currency, sf_id, created_at, updated_at)
VALUES
  ('11111111-1111-1111-1111-111111111111', 'Checking', 'First Bank', 'USD', 'bank-1', now()::TIMESTAMP, now()::TIMESTAMP),
  ('22222222-2222-2222-2222-222222222222', 'Savings', 'First Bank', 'USD', 'bank-2', now()::TIMESTAMP, now()::TIMESTAMP);
