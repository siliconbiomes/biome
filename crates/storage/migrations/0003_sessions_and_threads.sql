CREATE TABLE IF NOT EXISTS agent_sessions (
    id UUID PRIMARY KEY,
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    owner_user_id UUID NOT NULL REFERENCES users(id),
    session_key TEXT NOT NULL,
    agent_name TEXT NOT NULL,
    harness TEXT NOT NULL DEFAULT 'custom',
    status TEXT NOT NULL DEFAULT 'active',
    metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_seen_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (team_id, session_key)
);

CREATE INDEX IF NOT EXISTS idx_agent_sessions_team ON agent_sessions(team_id, last_seen_at DESC);

CREATE TABLE IF NOT EXISTS session_turns (
    id UUID PRIMARY KEY,
    session_id UUID NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    turn_number INTEGER NOT NULL,
    role TEXT NOT NULL DEFAULT 'assistant',
    content_blob_uri TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    content_size_bytes BIGINT NOT NULL,
    metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (session_id, turn_number)
);

CREATE INDEX IF NOT EXISTS idx_session_turns_session ON session_turns(session_id, turn_number ASC);

CREATE TABLE IF NOT EXISTS threads (
    id UUID PRIMARY KEY,
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    created_by_user_id UUID NOT NULL REFERENCES users(id),
    from_session_id UUID REFERENCES agent_sessions(id) ON DELETE SET NULL,
    target_session_id UUID REFERENCES agent_sessions(id) ON DELETE SET NULL,
    metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_threads_team_updated ON threads(team_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_threads_target_session ON threads(team_id, target_session_id);

CREATE TABLE IF NOT EXISTS thread_messages (
    id UUID PRIMARY KEY,
    thread_id UUID NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    sender_user_id UUID NOT NULL REFERENCES users(id),
    sender_session_id UUID REFERENCES agent_sessions(id) ON DELETE SET NULL,
    content_blob_uri TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    content_size_bytes BIGINT NOT NULL,
    metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_thread_messages_thread ON thread_messages(thread_id, created_at ASC);

ALTER TABLE biome_embeddings DROP CONSTRAINT IF EXISTS biome_embeddings_item_kind_check;
ALTER TABLE biome_embeddings
    ADD CONSTRAINT biome_embeddings_item_kind_check
    CHECK (item_kind IN ('note', 'event', 'thread_message', 'session_turn'));
