CREATE TABLE IF NOT EXISTS biome_embeddings (
    id UUID PRIMARY KEY,
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    item_kind TEXT NOT NULL CHECK (item_kind IN ('note', 'event')),
    item_id UUID NOT NULL,
    provider_slug TEXT NOT NULL,
    event_type TEXT,
    title TEXT NOT NULL,
    snippet TEXT NOT NULL,
    tags TEXT[] NOT NULL DEFAULT '{}',
    embedding DOUBLE PRECISION[] NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (item_kind, item_id)
);

CREATE INDEX IF NOT EXISTS idx_biome_embeddings_team_provider ON biome_embeddings(team_id, provider_slug);
CREATE INDEX IF NOT EXISTS idx_biome_embeddings_team_kind ON biome_embeddings(team_id, item_kind);
CREATE INDEX IF NOT EXISTS idx_biome_embeddings_tags ON biome_embeddings USING GIN(tags);
