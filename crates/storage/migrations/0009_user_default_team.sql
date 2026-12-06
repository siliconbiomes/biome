ALTER TABLE users
    ADD COLUMN IF NOT EXISTS default_team_id UUID REFERENCES teams(id) ON DELETE SET NULL;

UPDATE users u
SET default_team_id = (
    SELECT m.team_id
    FROM team_memberships m
    WHERE m.user_id = u.id
    ORDER BY m.joined_at ASC
    LIMIT 1
)
WHERE u.default_team_id IS NULL;
