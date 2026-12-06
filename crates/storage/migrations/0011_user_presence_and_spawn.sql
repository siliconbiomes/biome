ALTER TABLE users
    ADD COLUMN IF NOT EXISTS preferred_harness TEXT,
    ADD COLUMN IF NOT EXISTS last_online_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS online_metadata JSONB NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE coordinator_configs
    ADD COLUMN IF NOT EXISTS spawn_approval_required BOOLEAN NOT NULL DEFAULT TRUE;
