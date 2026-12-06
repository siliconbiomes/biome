pub mod bge;
pub mod blob;
pub mod embeddings;
pub mod lexical;
pub mod metadata;
pub mod pubsub;

pub use bge::{LocalBgeEmbedder, BGE_SMALL_DIMS};
pub use blob::{
    build_team_blob_key, parse_gs_uri, team_bucket_prefix, verify_team_blob_uri, BlobStore,
    LocalFsBlobStore, MemoryBlobStore,
};
pub use embeddings::{
    compute_local_embedding, cosine_similarity, format_pgvector_literal, EmbeddingProvider,
    GeminiEmbeddingProvider, HttpEmbeddingProvider, LocalHashEmbedder,
};
pub use lexical::{
    blend_hybrid_score, rerank_hybrid_hits, tokenize_unicode_terms, LexicalScorer,
    UnicodeLexicalScorer,
};
pub use metadata::{MemoryMetadataStore, MetadataStore, PostgresMetadataStore};
pub use pubsub::{InMemoryPubSub, PubSubReceivedMessage, PubSubStream};
