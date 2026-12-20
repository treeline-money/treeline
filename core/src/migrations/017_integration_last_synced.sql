-- When each integration last completed a sync without an error (UTC).
-- Lets agents tell "no new transactions" apart from "the sync failed".
ALTER TABLE sys_integrations ADD COLUMN IF NOT EXISTS last_synced_at TIMESTAMP DEFAULT NULL;
