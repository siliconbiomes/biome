CREATE TABLE IF NOT EXISTS cli_auth_sessions (
    id UUID PRIMARY KEY,
    poll_token_hash TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    auth_token TEXT,
    user_json JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_cli_auth_sessions_expires ON cli_auth_sessions(expires_at);
