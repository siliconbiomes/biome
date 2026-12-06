CREATE TABLE IF NOT EXISTS scribe_configs (
    team_id UUID PRIMARY KEY REFERENCES teams(id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    auto_write_notes BOOLEAN NOT NULL DEFAULT TRUE,
    note_every_n_turns INTEGER NOT NULL DEFAULT 2,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS session_summaries (
    id UUID PRIMARY KEY,
    session_id UUID UNIQUE NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    session_key TEXT NOT NULL,
    agent_name TEXT NOT NULL,
    harness TEXT NOT NULL,
    last_turn_number INTEGER NOT NULL DEFAULT 0,
    summary TEXT NOT NULL,
    analysis JSONB NOT NULL DEFAULT '{}'::jsonb,
    summary_blob_uri TEXT NOT NULL,
    last_note_id UUID REFERENCES notes(id) ON DELETE SET NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_session_summaries_team ON session_summaries(team_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS coordinator_rules (
    id UUID PRIMARY KEY,
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    name TEXT NOT NULL,
    yaml_spec TEXT NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created_by UUID NOT NULL REFERENCES users(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (team_id, slug)
);

CREATE TABLE IF NOT EXISTS coordinator_dispatches (
    id UUID PRIMARY KEY,
    rule_id UUID NOT NULL REFERENCES coordinator_rules(id) ON DELETE CASCADE,
    rule_slug TEXT NOT NULL,
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    event_id UUID NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    status TEXT NOT NULL,
    targets JSONB NOT NULL DEFAULT '[]'::jsonb,
    error TEXT,
    dispatched_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_coordinator_dispatches_team ON coordinator_dispatches(team_id, dispatched_at DESC);

ALTER TABLE biome_embeddings DROP CONSTRAINT IF EXISTS biome_embeddings_item_kind_check;
ALTER TABLE biome_embeddings
    ADD CONSTRAINT biome_embeddings_item_kind_check
    CHECK (item_kind IN ('note', 'event', 'thread_message', 'session_turn', 'session_summary'));
