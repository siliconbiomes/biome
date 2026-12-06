CREATE TABLE IF NOT EXISTS team_model_configs (
    team_id UUID PRIMARY KEY REFERENCES teams(id) ON DELETE CASCADE,
    coordinator_provider TEXT NOT NULL DEFAULT 'gemini',
    coordinator_model TEXT NOT NULL DEFAULT 'gemini-3.8-flash',
    scribe_provider TEXT NOT NULL DEFAULT 'gemini',
    scribe_model TEXT NOT NULL DEFAULT 'gemini-3.5-flash-lite',
    embedding_provider TEXT NOT NULL DEFAULT 'gemini',
    embedding_model TEXT NOT NULL DEFAULT 'gemini-embedding-2',
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
