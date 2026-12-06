CREATE INDEX IF NOT EXISTS idx_events_dedup
    ON events (team_id, provider_slug, event_type, payload_sha256);

CREATE INDEX IF NOT EXISTS idx_events_provider_ingested
    ON events (team_id, provider_slug, ingested_at DESC);

CREATE INDEX IF NOT EXISTS idx_events_thread_lookup
    ON events (
        team_id,
        provider_slug,
        (metadata ->> 'channel'),
        (COALESCE(metadata ->> 'thread_ts', metadata ->> 'ts'))
    );

CREATE INDEX IF NOT EXISTS idx_biome_embeddings_valid_until
    ON biome_embeddings (valid_until)
    WHERE valid_until IS NOT NULL;

ALTER TABLE biome_embeddings DROP CONSTRAINT IF EXISTS biome_embeddings_item_kind_check;
ALTER TABLE biome_embeddings
    ADD CONSTRAINT biome_embeddings_item_kind_check
    CHECK (item_kind IN ('note', 'event', 'thread_message', 'session_turn', 'session_summary', 'thread_summary'));
