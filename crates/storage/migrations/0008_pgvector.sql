CREATE EXTENSION IF NOT EXISTS vector;

ALTER TABLE biome_embeddings
    ADD COLUMN IF NOT EXISTS embedding_vec vector;

UPDATE biome_embeddings
SET embedding_vec = (embedding::real[])::vector
WHERE embedding_vec IS NULL
  AND array_length(embedding, 1) IS NOT NULL
  AND array_length(embedding, 1) > 0;

CREATE INDEX IF NOT EXISTS idx_biome_embeddings_hnsw_768
    ON biome_embeddings
    USING hnsw ((embedding_vec::vector(768)) vector_cosine_ops)
    WHERE vector_dims(embedding_vec) = 768;

CREATE INDEX IF NOT EXISTS idx_biome_embeddings_hnsw_1536
    ON biome_embeddings
    USING hnsw ((embedding_vec::vector(1536)) vector_cosine_ops)
    WHERE vector_dims(embedding_vec) = 1536;
