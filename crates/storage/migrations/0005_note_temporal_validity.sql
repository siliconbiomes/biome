ALTER TABLE notes
    ADD COLUMN IF NOT EXISTS supersedes_note_id UUID REFERENCES notes(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS superseded_by_note_id UUID REFERENCES notes(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS valid_until TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_notes_team_valid ON notes(team_id, valid_until);

ALTER TABLE biome_embeddings
    ADD COLUMN IF NOT EXISTS valid_until TIMESTAMPTZ;
