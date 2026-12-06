ALTER TABLE biome_embeddings DROP CONSTRAINT IF EXISTS biome_embeddings_item_kind_check;
ALTER TABLE biome_embeddings
    ADD CONSTRAINT biome_embeddings_item_kind_check
    CHECK (item_kind IN ('note', 'attachment', 'event', 'thread_message', 'session_turn', 'session_summary', 'thread_summary'));
