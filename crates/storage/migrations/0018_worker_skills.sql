ALTER TABLE coordinator_configs
ADD COLUMN IF NOT EXISTS worker_skills JSONB NOT NULL DEFAULT '[]'::jsonb;
