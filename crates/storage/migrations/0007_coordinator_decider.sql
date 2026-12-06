CREATE TABLE IF NOT EXISTS coordinator_configs (
    team_id UUID PRIMARY KEY REFERENCES teams(id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    llm_mode TEXT NOT NULL DEFAULT 'fallback',
    system_prompt TEXT,
    max_targets INTEGER NOT NULL DEFAULT 5,
    min_confidence DOUBLE PRECISION NOT NULL DEFAULT 0.25,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE coordinator_dispatches
    ALTER COLUMN rule_id DROP NOT NULL;

ALTER TABLE coordinator_dispatches
    ADD COLUMN IF NOT EXISTS decider_kind TEXT NOT NULL DEFAULT 'rule';

ALTER TABLE coordinator_dispatches
    ADD COLUMN IF NOT EXISTS reasoning TEXT;
