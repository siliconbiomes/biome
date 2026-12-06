ALTER TABLE teams
    ADD COLUMN IF NOT EXISTS auto_join_domain TEXT;

CREATE INDEX IF NOT EXISTS idx_teams_auto_join_domain
    ON teams (LOWER(auto_join_domain))
    WHERE auto_join_domain IS NOT NULL;

CREATE TABLE IF NOT EXISTS team_invites (
    id UUID PRIMARY KEY,
    team_id UUID NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    code TEXT NOT NULL UNIQUE,
    role TEXT NOT NULL DEFAULT 'member',
    max_uses INTEGER,
    uses_count INTEGER NOT NULL DEFAULT 0,
    created_by UUID NOT NULL REFERENCES users(id),
    expires_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_team_invites_team
    ON team_invites (team_id, created_at DESC);
