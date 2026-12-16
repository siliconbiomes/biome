pub mod auth;
pub mod config;
pub mod coordinator;
pub mod hooks;
pub mod models;
pub mod routes;
pub mod scribe;
pub mod secrets;
pub mod skills;

use crate::config::ServerConfig;
use crate::coordinator::{build_coordinator_decider, CoordinatorDecider, CoordinatorExtension};
use crate::hooks::drain_pubsub_once;
use crate::scribe::{HttpLlmSummarizer, LocalExtractiveSummarizer, ScribeSummarizer};
use crate::secrets::resolve_team_secret;
use chrono::{DateTime, Utc};
use biome_core::{
    sha256_hex, AgentSession, BiomeEmbeddingRecord, BiomeError, BiomeEvent, BiomeResult,
    CompactionPlan, CompactionReport, CompactionRequest, Note, NoteAttachment, ProviderRecord,
    PubSubEventEnvelope, SessionSummary, SessionTurn, Thread, ThreadMessage,
    DEFAULT_ATTACHMENT_BUNDLE_DAYS, DEFAULT_EVENT_RETENTION_DAYS, DEFAULT_LOG_RETENTION_DAYS,
    DEFAULT_MAX_LOG_ENTRIES, DEFAULT_NOTE_GRACE_DAYS, DEFAULT_TURN_RETENTION_DAYS,
};
use biome_dsl::{eval_expr, render_template, ProviderSpec};
use biome_storage::{
    BlobStore, EmbeddingProvider, GeminiEmbeddingProvider, HttpEmbeddingProvider, InMemoryPubSub,
    LexicalScorer, LocalBgeEmbedder, LocalFsBlobStore, LocalHashEmbedder, MemoryBlobStore,
    MemoryMetadataStore, MetadataStore, PostgresMetadataStore, PubSubStream, UnicodeLexicalScorer,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tracing::{error, info, warn};
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub config: ServerConfig,
    pub metadata: Arc<dyn MetadataStore>,
    pub blobs: Arc<dyn BlobStore>,
    pub pubsub: Arc<dyn PubSubStream>,
    pub embedder: Arc<dyn EmbeddingProvider>,
    pub lexical_scorer: Arc<dyn LexicalScorer>,
    pub scribe: Arc<dyn ScribeSummarizer>,
    pub coordinator: Arc<dyn CoordinatorDecider>,
    pub coordinator_ext: Option<Arc<dyn CoordinatorExtension>>,
    pub http_client: reqwest::Client,
    pub reindexing_teams: Arc<std::sync::Mutex<std::collections::HashSet<Uuid>>>,
    pub reindex_semaphore: Arc<tokio::sync::Semaphore>,
    pub used_oauth_states: Arc<std::sync::Mutex<HashMap<Uuid, DateTime<Utc>>>>,
}

impl AppState {
    pub async fn from_config(config: ServerConfig) -> anyhow::Result<Arc<Self>> {
        let metadata: Arc<dyn MetadataStore> = match (&config.database_url, &config.local_data_dir) {
            (Some(url), _) => {
                info!("connecting to PostgreSQL metadata store");
                Arc::new(PostgresMetadataStore::connect_and_migrate(url).await?)
            }
            (None, Some(dir)) => {
                let meta_path = std::path::Path::new(dir).join("metadata.json");
                info!("using persistent local metadata store at `{}`", meta_path.display());
                Arc::new(MemoryMetadataStore::open_file(meta_path)?)
            }
            (None, None) => {
                warn!("DATABASE_URL not set; using in-memory metadata store (dev mode)");
                Arc::new(MemoryMetadataStore::new())
            }
        };

        let blobs: Arc<dyn BlobStore> = match (&config.local_blob_dir, &config.local_data_dir) {
            (Some(dir), _) => {
                info!("using local filesystem blob store at `{}` for bucket `{}`", dir, config.gcs_bucket);
                Arc::new(LocalFsBlobStore::new(config.gcs_bucket.clone(), dir))
            }
            (None, Some(dir)) => {
                let blob_dir = std::path::Path::new(dir).join("blobs");
                info!("using local filesystem blob store at `{}` for bucket `{}`", blob_dir.display(), config.gcs_bucket);
                Arc::new(LocalFsBlobStore::new(config.gcs_bucket.clone(), blob_dir))
            }
            (None, None) => {
                info!("using in-memory blob store for bucket `{}`", config.gcs_bucket);
                Arc::new(MemoryBlobStore::new(config.gcs_bucket.clone()))
            }
        };

        let pubsub: Arc<dyn PubSubStream> = {
            let mem = Arc::new(InMemoryPubSub::new());
            mem.ensure_subscription(&config.pubsub_topic, &config.pubsub_subscription).await;
            mem
        };

        let allow_local = config.allow_dev_auth || config.local_data_dir.is_some();
        let http_client = build_safe_http_client(allow_local);
        let embedder = build_embedding_provider(&config, http_client.clone());
        let lexical_scorer: Arc<dyn LexicalScorer> = Arc::new(UnicodeLexicalScorer);
        let scribe: Arc<dyn ScribeSummarizer> = match (&config.llm_api_url, &config.llm_api_key) {
            (Some(url), Some(key)) => {
                info!("using HTTP LLM Scribe summarizer at `{}`", url);
                Arc::new(HttpLlmSummarizer::with_client(url.clone(), key.clone(), config.llm_model.clone(), http_client.clone()))
            }
            _ => {
                info!("using local deterministic Scribe summarizer");
                Arc::new(LocalExtractiveSummarizer)
            }
        };
        let coordinator = build_coordinator_decider(&config);
        Ok(Arc::new(Self {
            config, metadata, blobs, pubsub, embedder, lexical_scorer, scribe, coordinator,
            coordinator_ext: None, http_client,
            reindexing_teams: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            reindex_semaphore: Arc::new(tokio::sync::Semaphore::new(2)),
            used_oauth_states: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }))
    }

    pub fn with_embedder(self: Arc<Self>, embedder: Arc<dyn EmbeddingProvider>) -> Arc<Self> {
        Arc::new(Self { embedder, ..(*self).clone() })
    }
    pub fn with_lexical_scorer(self: Arc<Self>, lexical_scorer: Arc<dyn LexicalScorer>) -> Arc<Self> {
        Arc::new(Self { lexical_scorer, ..(*self).clone() })
    }

    pub fn with_blob_store(self: Arc<Self>, blobs: Arc<dyn BlobStore>) -> Arc<Self> {
        Arc::new(Self { blobs, ..(*self).clone() })
    }
    pub fn with_pubsub(self: Arc<Self>, pubsub: Arc<dyn PubSubStream>) -> Arc<Self> {
        Arc::new(Self { pubsub, ..(*self).clone() })
    }
    pub fn with_coordinator_extension(self: Arc<Self>, coordinator_ext: Arc<dyn CoordinatorExtension>) -> Arc<Self> {
        Arc::new(Self { coordinator_ext: Some(coordinator_ext), ..(*self).clone() })
    }
}

struct SafeEgressResolver {
    allow_local: bool,
}

impl reqwest::dns::Resolve for SafeEgressResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let allow_local = self.allow_local;
        let host = name.as_str().to_string();
        Box::pin(async move {
            let lower_host = host.trim_end_matches('.').to_ascii_lowercase();
            if lower_host == "metadata.google.internal" || lower_host.ends_with(".internal") {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "outbound request to internal metadata host is blocked",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            if !allow_local && (lower_host == "localhost" || lower_host.ends_with(".localhost")) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "outbound request to localhost is blocked",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    "outbound host did not resolve to any address",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &addrs {
                if is_blocked_ip(addr.ip(), allow_local) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "outbound host resolves to a restricted IP range",
                    )) as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

pub fn build_safe_http_client(allow_local: bool) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(SafeEgressResolver { allow_local }))
        .build()
        .expect("failed building safe HTTP client")
}

pub fn is_protected_secret_name(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "ANTHROPIC_API_KEY"
            | "CLAUDE_API_KEY"
            | "OPENAI_API_KEY"
            | "GEMINI_API_KEY"
            | "GOOGLE_API_KEY"
            | "OPENROUTER_API_KEY"
            | "AWS_BEARER_TOKEN_BEDROCK"
            | "BEDROCK_API_KEY"
            | "AWS_SECRET_ACCESS_KEY"
            | "AWS_SESSION_TOKEN"
            | "VERTEX_API_KEY"
            | "GOOGLE_CLOUD_API_KEY"
            | "VERTEX_ACCESS_TOKEN"
            | "LOCAL_MODEL_API_KEY"
            | "LOCAL_MODEL_BASE_URL"
            | "LLM_API_KEY"
            | "EMBEDDING_API_KEY"
            | "COORDINATOR_API_KEY"
            | "JWT_SECRET"
            | "SECRETS_MASTER_KEY"
            | "DATABASE_URL"
            | "PUBSUB_PUSH_TOKEN"
            | "GOOGLE_CLIENT_SECRET"
    )
}

pub fn is_secret_allowed_in_hook(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    if is_protected_secret_name(&upper) {
        return false;
    }
    !(matches!(
        upper.as_str(),
        "WEBHOOK_SECRET" | "SIGNING_SECRET" | "CLIENT_SECRET" | "PRIVATE_KEY"
    ) || upper.ends_with("_WEBHOOK_SECRET")
        || upper.ends_with("_SIGNING_SECRET")
        || upper.ends_with("_CLIENT_SECRET")
        || upper.ends_with("_PRIVATE_KEY"))
}

pub async fn read_http_body_capped(mut resp: reqwest::Response, max_bytes: usize, label: &str) -> BiomeResult<Vec<u8>> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        BiomeError::BadRequest(format!("{} response read failed: {}", label, e.without_url()))
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BiomeError::BadRequest(format!("{} response exceeded {} byte limit", label, max_bytes)));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub fn is_blocked_ip(ip: std::net::IpAddr, allow_loopback: bool) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_cgnat = octets[0] == 100 && (octets[1] & 0xc0) == 64;
            let is_this_net = octets[0] == 0;
            let is_benchmark = octets[0] == 198 && (octets[1] & 0xfe) == 18;
            let is_reserved = octets[0] >= 240;
            let is_doc = (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
                || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
                || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113);
            if v4.is_link_local() || v4.is_unspecified() || is_this_net || is_benchmark || is_reserved || is_doc || v4.is_broadcast() || v4.is_multicast() {
                return true;
            }
            if v4.is_loopback() {
                return !allow_loopback;
            }
            v4.is_private() || is_cgnat
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ip(std::net::IpAddr::V4(v4), allow_loopback);
            }
            if !v6.is_unspecified() && !v6.is_loopback() {
                if let Some(v4) = v6.to_ipv4() {
                    return is_blocked_ip(std::net::IpAddr::V4(v4), allow_loopback);
                }
            }
            let segs = v6.segments();
            let seg0 = segs[0];
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            let is_site_local = (seg0 & 0xffc0) == 0xfec0;
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_nat64 = segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0;
            let is_nat64_local = segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001;
            let is_v4_trans = segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0xffff && segs[5] == 0;
            let is_6to4 = segs[0] == 0x2002;
            let is_teredo = segs[0] == 0x2001 && segs[1] == 0;
            let is_discard = segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0;
            if is_link_local
                || is_site_local
                || is_nat64
                || is_nat64_local
                || is_v4_trans
                || is_6to4
                || is_teredo
                || is_discard
                || is_ula
                || v6.is_unspecified()
                || v6.is_multicast()
            {
                return true;
            }
            if v6.is_loopback() {
                return !allow_loopback;
            }
            false
        }
    }
}

pub async fn validate_egress_url(config: &ServerConfig, raw_url: &str) -> BiomeResult<()> {
    let parsed = reqwest::Url::parse(raw_url)
        .map_err(|_| BiomeError::BadRequest("invalid outbound URL".into()))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BiomeError::Forbidden("outbound URL cannot contain embedded credentials".into()));
    }
    let allow_loopback = config.allow_dev_auth || config.local_data_dir.is_some();
    match parsed.scheme() {
        "https" => {}
        "http" if allow_loopback => {}
        _ => return Err(BiomeError::Forbidden("outbound URL must use https://".into())),
    }
    let host = parsed.host_str().ok_or_else(|| BiomeError::BadRequest("outbound URL missing host".into()))?;
    let lower_host = host.trim_end_matches('.').to_ascii_lowercase();
    if lower_host == "metadata.google.internal" || lower_host.ends_with(".internal") {
        return Err(BiomeError::Forbidden("outbound request to internal metadata host is blocked".into()));
    }
    if !allow_loopback && (lower_host == "localhost" || lower_host.ends_with(".localhost")) {
        return Err(BiomeError::Forbidden("outbound request to localhost is blocked".into()));
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    if let Ok(ip) = host.trim_matches(|c| c == '[' || c == ']').parse::<std::net::IpAddr>() {
        if is_blocked_ip(ip, allow_loopback) {
            return Err(BiomeError::Forbidden("outbound request to restricted IP range is blocked".into()));
        }
        return Ok(());
    }
    match tokio::net::lookup_host((host, port)).await {
        Ok(addrs) => {
            let mut resolved = 0usize;
            for addr in addrs {
                resolved += 1;
                if is_blocked_ip(addr.ip(), allow_loopback) {
                    return Err(BiomeError::Forbidden("outbound host resolves to a restricted IP range".into()));
                }
            }
            if resolved == 0 && !allow_loopback {
                return Err(BiomeError::Forbidden("outbound host did not resolve to any address".into()));
            }
        }
        Err(_) if !allow_loopback => {
            return Err(BiomeError::Forbidden("outbound host DNS resolution failed".into()));
        }
        Err(_) => {}
    }
    Ok(())
}

pub(crate) fn truncate_chars(s: &str, max: usize) -> String { s.chars().take(max).collect() }
pub(crate) fn trimmed_opt(s: Option<&str>) -> Option<&str> { s.map(str::trim).filter(|v| !v.is_empty()) }
pub(crate) fn obj_or_empty(v: serde_json::Value) -> serde_json::Value {
    if v.is_null() { serde_json::json!({}) } else { v }
}

pub(crate) async fn put_text_blob(
    state: &Arc<AppState>, team_id: Uuid, rel_path: &str, content: &str,
) -> BiomeResult<(String, String, i64)> {
    let bytes = content.as_bytes();
    let uri = state.blobs.put_team_object(team_id, rel_path, bytes, "text/markdown; charset=utf-8").await?;
    Ok((uri, sha256_hex(bytes), bytes.len() as i64))
}

pub(crate) async fn get_text_blob(state: &Arc<AppState>, team_id: Uuid, blob_uri: &str) -> BiomeResult<String> {
    Ok(String::from_utf8_lossy(&state.blobs.get_team_object(team_id, blob_uri).await?).to_string())
}

pub(crate) async fn get_json_blob(
    state: &Arc<AppState>, team_id: Uuid, blob_uri: &str,
) -> BiomeResult<serde_json::Value> {
    let raw = state.blobs.get_team_object(team_id, blob_uri).await?;
    Ok(serde_json::from_slice(&raw)
        .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&raw).to_string())))
}

pub(crate) async fn put_json_bytes_blob(
    state: &Arc<AppState>, team_id: Uuid, rel_path: &str, bytes: &[u8],
) -> BiomeResult<(String, String, i64)> {
    let uri = state.blobs.put_team_object(team_id, rel_path, bytes, "application/json").await?;
    Ok((uri, sha256_hex(bytes), bytes.len() as i64))
}

pub(crate) async fn publish_event_envelope(
    state: &Arc<AppState>, topic: &str, event: BiomeEvent, payload: serde_json::Value,
) -> BiomeResult<String> {
    let attrs = HashMap::from([
        ("team_id".to_string(), event.team_id.to_string()),
        ("event_type".to_string(), event.event_type.clone()),
        ("source_kind".to_string(), event.source_kind.clone()),
        ("provider_slug".to_string(), event.provider_slug.clone()),
    ]);
    let bytes = serde_json::to_vec(&PubSubEventEnvelope { event, payload })
        .map_err(|e| BiomeError::Internal(e.to_string()))?;
    state.pubsub.publish(topic, &bytes, attrs).await
}

pub fn build_embedding_provider(config: &ServerConfig, http_client: reqwest::Client) -> Arc<dyn EmbeddingProvider> {
    let provider = config.embedding_provider.as_deref().map(|s| s.trim().to_lowercase()).unwrap_or_default();

    if provider == "gemini" {
        if let Some(key) = config.embedding_api_key.clone().or_else(|| config.llm_api_key.clone()) {
            let base = config
                .embedding_api_url
                .clone()
                .unwrap_or_else(|| "https://generativelanguage.googleapis.com/v1beta".to_string());
            let model = if config.embedding_model == "text-embedding-3-small" {
                biome_core::default_model_for_role("gemini", "embedding")
                    .unwrap_or("gemini-embedding-2")
                    .to_string()
            } else {
                config.embedding_model.clone()
            };
            info!("using Gemini embedding provider (`{}`, {} dims)", model, config.embedding_dims);
            return Arc::new(GeminiEmbeddingProvider::with_client(base, key, model, config.embedding_dims, http_client));
        }
    }

    if matches!(provider.as_str(), "openai_compat" | "local_http" | "") {
        if let Some(url) = config.embedding_api_url.clone() {
            if provider == "local_http" || provider == "openai_compat" || config.embedding_api_key.is_some() {
                info!(
                    "using OpenAI-compatible embedding provider (`{}` at `{}`, {} dims)",
                    config.embedding_model, url, config.embedding_dims
                );
                return Arc::new(HttpEmbeddingProvider::with_client(
                    url, config.embedding_api_key.clone(), config.embedding_model.clone(), config.embedding_dims, http_client,
                ));
            }
        }
    }

    if matches!(provider.as_str(), "bge-small" | "bge" | "candle") {
        if let Some(bge) = LocalBgeEmbedder::try_new() {
            info!("using built-in local Candle bge-small-en-v1.5 embedding provider (384 dims)");
            return Arc::new(bge);
        }
        warn!("local bge-small-en-v1.5 assets not found; falling back to local hash embedder");
    }

    info!("using local deterministic embedding provider ({} dims)", config.embedding_dims);
    Arc::new(LocalHashEmbedder::new(config.embedding_dims))
}

#[allow(clippy::too_many_arguments)]
async fn upsert_doc_embedding_mode(
    state: &Arc<AppState>, team_id: Uuid, item_kind: &str, item_id: Uuid, provider_slug: String,
    event_type: &str, title: String, snippet: String, tags: Vec<String>, doc: &str,
    valid_until: Option<DateTime<Utc>>, created_at: DateTime<Utc>, strict: bool,
) -> BiomeResult<()> {
    let (embedding, _) = if strict {
        models::embed_for_team_strict(state, team_id, doc).await?
    } else {
        models::embed_for_team(state, team_id, doc).await?
    };
    state
        .metadata
        .upsert_embedding(BiomeEmbeddingRecord {
            id: Uuid::new_v4(),
            team_id,
            item_kind: item_kind.to_string(),
            item_id,
            provider_slug,
            event_type: Some(event_type.to_string()),
            title,
            snippet,
            tags,
            embedding,
            valid_until,
            created_at,
        })
        .await
}

#[allow(clippy::too_many_arguments)]
async fn upsert_doc_embedding(
    state: &Arc<AppState>, team_id: Uuid, item_kind: &str, item_id: Uuid, provider_slug: String,
    event_type: &str, title: String, snippet: String, tags: Vec<String>, doc: &str,
    valid_until: Option<DateTime<Utc>>, created_at: DateTime<Utc>,
) -> BiomeResult<()> {
    upsert_doc_embedding_mode(
        state, team_id, item_kind, item_id, provider_slug, event_type,
        title, snippet, tags, doc, valid_until, created_at, false,
    )
    .await
}

async fn index_note_embedding_mode(
    state: &Arc<AppState>, note: &Note, content: &str, extra_text: Option<&str>, strict: bool,
) -> BiomeResult<()> {
    let mut doc = format!(
        "{}\n{}\n{}\n{}",
        note.title, note.summary.as_deref().unwrap_or(""), note.tags.join(" "), content
    );
    if let Some(extra) = extra_text {
        doc.push('\n');
        doc.push_str(extra);
    }
    upsert_doc_embedding_mode(
        state, note.team_id, "note", note.id, "notes".into(), "note", note.title.clone(),
        truncate_chars(content, 240), note.tags.clone(), &doc, note.valid_until, note.created_at, strict,
    )
    .await
}

pub async fn index_note_embedding(
    state: &Arc<AppState>, note: &Note, content: &str, extra_text: Option<&str>,
) -> BiomeResult<()> {
    index_note_embedding_mode(state, note, content, extra_text, false).await
}

async fn index_attachment_embedding_mode(
    state: &Arc<AppState>, note: &Note, att: &NoteAttachment, bytes: &[u8], strict: bool,
) -> BiomeResult<()> {
    let excerpt = std::str::from_utf8(bytes).ok().map(|s| truncate_chars(s, 4096)).unwrap_or_default();
    let doc = if excerpt.is_empty() { att.filename.clone() } else { format!("{}\n{}", att.filename, excerpt) };
    let snippet = if excerpt.is_empty() {
        format!("Attachment on note `{}`", note.title)
    } else {
        truncate_chars(&excerpt, 240)
    };
    upsert_doc_embedding_mode(
        state, note.team_id, "attachment", att.id, "attachments".into(), "attachment",
        att.filename.clone(), snippet, note.tags.clone(), &doc, note.valid_until, att.created_at, strict,
    )
    .await
}

pub async fn index_attachment_embedding(
    state: &Arc<AppState>, note: &Note, att: &NoteAttachment, bytes: &[u8],
) -> BiomeResult<()> {
    index_attachment_embedding_mode(state, note, att, bytes, false).await
}

async fn index_event_embedding_mode(state: &Arc<AppState>, event: &BiomeEvent, strict: bool) -> BiomeResult<()> {
    let doc = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        event.title, event.summary, event.provider_slug, event.event_type,
        event.tags.join(" "), event.metadata
    );
    let snippet_src = if event.summary.is_empty() { &event.title } else { &event.summary };
    let provider_retention_days = state.metadata
        .get_provider_by_slug(event.team_id, &event.provider_slug)
        .await
        .ok()
        .flatten()
        .and_then(|p| ProviderSpec::from_yaml(&p.yaml_spec).ok())
        .and_then(|spec| spec.spec.retention_days);
    let valid_until = match provider_retention_days {
        Some(0) => None,
        Some(days) => {
            let secs = (days.min(36_500) as i64).saturating_mul(86_400);
            chrono::Duration::try_seconds(secs).and_then(|d| event.ingested_at.checked_add_signed(d))
        }
        None => (state.config.event_embedding_ttl_seconds > 0)
            .then(|| {
                let secs = state.config.event_embedding_ttl_seconds.clamp(0, biome_core::MAX_RETENTION_SECONDS);
                chrono::Duration::try_seconds(secs).and_then(|d| event.ingested_at.checked_add_signed(d))
            })
            .flatten(),
    };
    upsert_doc_embedding_mode(
        state, event.team_id, "event", event.id, event.provider_slug.clone(), &event.event_type,
        event.title.clone(), truncate_chars(snippet_src, 240), event.tags.clone(), &doc,
        valid_until, event.ingested_at, strict,
    )
    .await
}

pub async fn index_event_embedding(state: &Arc<AppState>, event: &BiomeEvent) -> BiomeResult<()> {
    index_event_embedding_mode(state, event, false).await
}

pub fn deterministic_thread_rollup_id(
    team_id: Uuid, provider_slug: &str, channel: &str, thread_ts: &str,
) -> Uuid {
    let digest = sha256_hex(
        format!("biome:thread_rollup:{}:{}:{}:{}", team_id, provider_slug, channel, thread_ts).as_bytes(),
    );
    let bytes_vec = hex::decode(&digest).unwrap_or_else(|_| vec![0u8; 16]);
    let mut b = [0u8; 16];
    b.copy_from_slice(&bytes_vec[..16]);
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    Uuid::from_bytes(b)
}

#[allow(clippy::too_many_arguments)]
pub async fn index_thread_summary_embedding(
    state: &Arc<AppState>, team_id: Uuid, provider_slug: &str, channel: &str, thread_ts: &str,
    title: &str, summary: &str, full_doc: &str, tags: Vec<String>, updated_at: DateTime<Utc>,
) -> BiomeResult<Uuid> {
    let item_id = deterministic_thread_rollup_id(team_id, provider_slug, channel, thread_ts);
    upsert_doc_embedding(
        state, team_id, "thread_summary", item_id, provider_slug.to_string(),
        "scribe.thread.summarized", title.to_string(), truncate_chars(summary, 240),
        tags, full_doc, None, updated_at,
    )
    .await?;
    Ok(item_id)
}

pub async fn index_thread_message_embedding(
    state: &Arc<AppState>, thread: &Thread, msg: &ThreadMessage, content: &str,
) -> BiomeResult<()> {
    let doc = format!("{}\n{}", thread.title, content);
    upsert_doc_embedding(
        state, msg.team_id, "thread_message", msg.id, "threads".into(), "thread.message.created",
        thread.title.clone(), truncate_chars(content, 240), vec!["thread".into()], &doc,
        None, msg.created_at,
    )
    .await
}

pub async fn index_session_turn_embedding(
    state: &Arc<AppState>, session: &AgentSession, turn: &SessionTurn, text_doc: &str,
) -> BiomeResult<()> {
    let doc = format!("{}\n{}\n{}\n{}", session.agent_name, session.harness, session.session_key, text_doc);
    upsert_doc_embedding(
        state, turn.team_id, "session_turn", turn.id, format!("agent:{}", session.harness),
        "session.turn.recorded", format!("{} turn #{}", session.agent_name, turn.turn_number),
        truncate_chars(text_doc, 240), vec!["session".into(), session.harness.clone()], &doc,
        None, turn.created_at,
    )
    .await
}

pub async fn index_session_summary_embedding(
    state: &Arc<AppState>, summary: &SessionSummary, markdown_report: &str,
) -> BiomeResult<()> {
    let doc = format!(
        "{}\n{}\n{}\n{}\n{}",
        summary.agent_name, summary.harness, summary.analysis.topics.join(" "),
        summary.summary, markdown_report
    );
    let mut tags = vec!["scribe".to_string(), summary.harness.clone()];
    tags.extend(summary.analysis.topics.iter().take(5).cloned());
    upsert_doc_embedding(
        state, summary.team_id, "session_summary", summary.session_id, "scribe".into(),
        "scribe.session.summarized",
        format!("Scribe Summary: {} ({} turns)", summary.agent_name, summary.last_turn_number),
        truncate_chars(&summary.summary, 240), tags, &doc, None, summary.updated_at,
    )
    .await
}

pub async fn poll_single_provider(state: &Arc<AppState>, prov: &ProviderRecord) -> BiomeResult<usize> {
    if !prov.enabled {
        return Ok(0);
    }
    let spec = ProviderSpec::from_yaml(&prov.yaml_spec).map_err(|e| BiomeError::Dsl(e.to_string()))?;
    let Some(poll_cfg) = &spec.spec.source.poll else { return Ok(0) };

    let mut params_map = serde_json::Map::new();
    if let Some(conn) = &spec.spec.connect {
        for (pname, pspec) in &conn.params {
            if let Some(def) = trimmed_opt(pspec.default.as_deref()) {
                params_map.insert(pname.clone(), serde_json::Value::String(def.to_string()));
            } else if pspec.required {
                return Ok(0);
            }
        }
    }

    let mut secrets_map = serde_json::Map::new();
    let mut allowed_secret_refs: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(sref) = spec.spec.connect.as_ref().and_then(|c| c.token.as_ref()).and_then(|t| t.secret_ref.clone()) {
        allowed_secret_refs.insert(sref);
    }
    if let Some(sref) = spec.spec.auth.as_ref().map(|a| a.save_token_as.clone()) {
        allowed_secret_refs.insert(sref);
    }
    for sref in allowed_secret_refs {
        if !is_secret_allowed_in_hook(&sref) {
            continue;
        }
        if let Ok(val) = resolve_team_secret(state, prov.team_id, &sref).await {
            secrets_map.insert(sref, serde_json::Value::String(val));
        }
    }

    let mut targets: Vec<(&str, &HashMap<String, String>, Option<&str>, Option<&str>)> = Vec::new();
    if !poll_cfg.url.trim().is_empty() {
        targets.push((poll_cfg.url.as_str(), &poll_cfg.headers, poll_cfg.items_expr.as_deref(), None));
    }
    for ep in poll_cfg.endpoints.iter().take(8) {
        targets.push((ep.url.as_str(), &ep.headers, ep.items_expr.as_deref(), ep.source_header.as_deref()));
    }
    if targets.is_empty() {
        return Ok(0);
    }

    let mut ingested = 0usize;
    let mut succeeded = 0usize;
    let mut requests_sent = 0usize;
    let mut last_err: Option<BiomeError> = None;

    'targets: for (raw_url, ep_headers, items_expr, source_header) in targets {
        let contexts = expand_poll_target_contexts(raw_url, &params_map, &secrets_map);
        for tpl_ctx in contexts {
            if requests_sent >= 24 {
                break 'targets;
            }
            requests_sent += 1;
            let url = match render_template(raw_url, &tpl_ctx) {
                Ok(u) => u,
                Err(e) => {
                    last_err = Some(BiomeError::Dsl(e.to_string()));
                    continue;
                }
            };
            if let Err(e) = validate_egress_url(&state.config, &url).await {
                last_err = Some(e);
                continue;
            }
            let mut merged_headers = poll_cfg.headers.clone();
            for (k, v) in ep_headers {
                merged_headers.insert(k.clone(), v.clone());
            }
            let mut req = state.http_client.get(&url).header("User-Agent", "biome-poller");
            let mut hdr_err = None;
            for (k, v) in &merged_headers {
                let rendered = match render_template(v, &tpl_ctx) {
                    Ok(r) => r,
                    Err(e) => {
                        hdr_err = Some(BiomeError::Dsl(e.to_string()));
                        break;
                    }
                };
                let trimmed = rendered.trim();
                if (k.eq_ignore_ascii_case("authorization")
                    && (trimmed.is_empty() || trimmed.eq_ignore_ascii_case("bearer")))
                    || (k.eq_ignore_ascii_case("private-token") && trimmed.is_empty())
                {
                    continue;
                }
                req = req.header(k, rendered);
            }
            if let Some(e) = hdr_err {
                last_err = Some(e);
                continue;
            }

            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(BiomeError::BadRequest(format!("poll request failed: {}", e.without_url())));
                    continue;
                }
            };
            if !resp.status().is_success() {
                last_err = Some(BiomeError::BadRequest(format!("poll HTTP {}", resp.status())));
                continue;
            }
            let body_bytes = match read_http_body_capped(resp, 4 * 1024 * 1024, "poll").await {
                Ok(b) => b,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            let json_body: serde_json::Value = match serde_json::from_slice(&body_bytes) {
                Ok(v) => v,
                Err(e) => {
                    last_err = Some(BiomeError::BadRequest(format!("invalid poll JSON: {}", e)));
                    continue;
                }
            };
            succeeded += 1;

            let items = match items_expr {
                Some(expr) => match eval_expr(expr, &serde_json::json!({ "payload": json_body })) {
                    Ok(serde_json::Value::Array(arr)) => arr,
                    Ok(v) => vec![v],
                    Err(_) => vec![],
                },
                None => match json_body {
                    serde_json::Value::Array(arr) => arr,
                    other => vec![other],
                },
            };

            let mut eval_headers = HashMap::new();
            if let Some(sh) = source_header {
                eval_headers.insert("x-biome-poll-endpoint".to_string(), sh.to_string());
            }
            for item in items.into_iter().take(200) {
                let Ok(normalized_list) = spec.evaluate_all(&eval_headers, &item) else { continue };
                for norm in normalized_list {
                    let bytes = serde_json::to_vec(&item).unwrap_or_default();
                    let payload_sha256 = sha256_hex(&bytes);
                    if matches!(
                        ingest_normalized_provider_event(state, prov.team_id, &prov.slug, norm, &bytes, payload_sha256, item.clone()).await,
                        Ok(ProviderIngestOutcome::Ingested { .. })
                    ) {
                        ingested += 1;
                    }
                }
            }
        }
    }

    if succeeded == 0 {
        if let Some(e) = last_err {
            return Err(e);
        }
    }
    Ok(ingested)
}

fn expand_poll_target_contexts(
    raw_url: &str,
    base_params: &serde_json::Map<String, serde_json::Value>,
    secrets_map: &serde_json::Map<String, serde_json::Value>,
) -> Vec<serde_json::Value> {
    let multi_key = base_params.iter().find_map(|(k, v)| {
        let s = v.as_str()?;
        if s.contains(',') && raw_url.contains(&format!("params.{}", k)) {
            Some((k.clone(), s.to_string()))
        } else {
            None
        }
    });
    let Some((key, raw_val)) = multi_key else {
        return vec![serde_json::json!({ "secrets": secrets_map, "params": base_params })];
    };
    let mut values: Vec<String> = Vec::new();
    for part in raw_val.split(',') {
        let item = part.trim();
        if item.is_empty()
            || item.contains("..")
            || item.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '@' | '\\'))
        {
            continue;
        }
        if !values.iter().any(|existing| existing == item) {
            values.push(item.to_string());
            if values.len() >= 10 {
                break;
            }
        }
    }
    if values.is_empty() {
        return vec![serde_json::json!({ "secrets": secrets_map, "params": base_params })];
    }
    values
        .into_iter()
        .map(|val| {
            let mut p = base_params.clone();
            p.insert(key.clone(), serde_json::Value::String(val));
            serde_json::json!({ "secrets": secrets_map, "params": p })
        })
        .collect()
}

pub(crate) enum ProviderIngestOutcome {
    Ingested { event: BiomeEvent, topic: String, pubsub_msg_id: String },
    Duplicate { event: BiomeEvent, topic: String },
}

pub(crate) async fn ingest_normalized_provider_event(
    state: &Arc<AppState>,
    team_id: Uuid,
    provider_slug: &str,
    normalized: biome_dsl::NormalizedProviderEvent,
    raw_bytes: &[u8],
    payload_sha256: String,
    payload: serde_json::Value,
) -> BiomeResult<ProviderIngestOutcome> {
    let effective_topic = if normalized.topic.trim().is_empty() || normalized.topic.trim() == "biome-events" {
        state.config.pubsub_topic.clone()
    } else {
        normalized.topic.clone()
    };
    if let Some(existing) = state
        .metadata
        .find_duplicate_event(team_id, provider_slug, &normalized.event_type, normalized.external_id.as_deref(), &payload_sha256)
        .await?
    {
        return Ok(ProviderIngestOutcome::Duplicate { event: existing, topic: effective_topic });
    }
    let event_id = Uuid::new_v4();
    let (blob_uri, _, _) = put_json_bytes_blob(state, team_id, &format!("events/{}.json", event_id), raw_bytes).await?;
    let now = Utc::now();
    let event = BiomeEvent {
        id: event_id,
        team_id,
        source_kind: "provider".to_string(),
        provider_slug: provider_slug.to_string(),
        event_type: normalized.event_type,
        external_id: normalized.external_id,
        actor: normalized.actor,
        title: normalized.title,
        summary: normalized.summary,
        tags: normalized.tags,
        payload_blob_uri: blob_uri,
        payload_sha256,
        payload_size_bytes: raw_bytes.len() as i64,
        metadata: normalized.metadata,
        occurred_at: now,
        ingested_at: now,
    };
    state.metadata.create_event(event.clone()).await?;
    if !state.config.async_webhook_embedding {
        let _ = index_event_embedding(state, &event).await;
    }
    let pubsub_msg_id = if state.config.local_data_dir.is_some() {
        let envelope = PubSubEventEnvelope { event: event.clone(), payload };
        if let Err(e) = crate::hooks::process_event_pipeline(state, &envelope).await {
            error!(event_id = %event.id, error = %e, "inline local event pipeline failed");
        }
        format!("local-{}", event.id)
    } else {
        publish_event_envelope(state, &effective_topic, event.clone(), payload).await?
    };
    Ok(ProviderIngestOutcome::Ingested { event, topic: effective_topic, pubsub_msg_id })
}

pub async fn serve_local_mode(port: u16, data_dir: std::path::PathBuf) -> anyhow::Result<()> {
    let bind_addr = format!("127.0.0.1:{}", port);
    let mut cfg = ServerConfig::for_local_mode(bind_addr.clone(), data_dir.clone())?;
    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    let actual_addr = listener.local_addr()?.to_string();
    cfg.bind_addr = actual_addr.clone();
    let state = AppState::from_config(cfg)
        .await?
        .with_coordinator_extension(Arc::new(coordinator::LocalHarnessSpawner::new(data_dir.clone())));
    spawn_background_workers(state.clone());
    info!("local biome server listening on http://{} (data_dir={})", actual_addr, data_dir.display());
    axum::serve(listener, routes::build_router(state)).await?;
    Ok(())
}

fn prune_local_run_logs(data_dir: &std::path::Path, team_id: Uuid, now: DateTime<Utc>, max_age_seconds: i64, max_entries: usize, dry_run: bool) -> u64 {
    let runs_dir = data_dir.join("runs").join(team_id.to_string());
    let Ok(entries) = std::fs::read_dir(&runs_dir) else { return 0 };
    let mut files: Vec<(std::path::PathBuf, DateTime<Utc>)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let path = e.path();
            if path.extension().and_then(|s| s.to_str()) != Some("log") { return None; }
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() { return None; }
            let mtime: DateTime<Utc> = meta.modified().ok()?.into();
            Some((path, mtime))
        })
        .collect();
    files.sort_by(|a, b| b.1.cmp(&a.1));
    let cutoff = biome_core::retention_cutoff(now, max_age_seconds);
    let mut removed = 0u64;
    for (idx, (path, mtime)) in files.into_iter().enumerate() {
        if mtime <= cutoff || idx >= max_entries {
            if dry_run || std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

struct TeamReindexGuard {
    active: Arc<std::sync::Mutex<std::collections::HashSet<Uuid>>>,
    team_id: Uuid,
}

impl Drop for TeamReindexGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.active.lock() {
            set.remove(&self.team_id);
        }
    }
}

pub fn spawn_team_reindex_background(state: Arc<AppState>, team_id: Uuid) {
    tokio::spawn(async move {
        if let Err(err) = reindex_team_embeddings(&state, team_id).await {
            if !matches!(err, BiomeError::Conflict(_)) {
                warn!(team_id = %team_id, error = %err, "background team reindex failed");
            }
        }
    });
}

pub async fn reindex_team_embeddings(state: &Arc<AppState>, team_id: Uuid) -> BiomeResult<serde_json::Value> {
    {
        let mut active = state.reindexing_teams.lock().unwrap_or_else(|e| e.into_inner());
        if !active.insert(team_id) {
            return Err(BiomeError::Conflict("a reindex is already running for this team".into()));
        }
    }
    let _team_guard = TeamReindexGuard { active: state.reindexing_teams.clone(), team_id };
    let _permit = state
        .reindex_semaphore
        .acquire()
        .await
        .map_err(|_| BiomeError::Internal("reindex semaphore closed".into()))?;

    let (probe_vec, backend) = models::embed_for_team_strict(state, team_id, "biome reindex probe").await?;
    let dimensions = probe_vec.len();
    let notes = state.metadata.list_notes(team_id, None, true, 5000).await?;
    let mut notes_reindexed = 0u64;
    let mut attachments_reindexed = 0u64;
    let mut failed = 0u64;
    for note in &notes {
        let content = get_text_blob(state, team_id, &note.content_blob_uri).await.unwrap_or_default();
        let atts = state.metadata.list_attachments(team_id, note.id).await.unwrap_or_default();
        let extra = (!atts.is_empty())
            .then(|| atts.iter().map(|a| a.filename.as_str()).collect::<Vec<_>>().join(" "));
        if index_note_embedding_mode(state, note, &content, extra.as_deref(), true).await.is_ok() {
            notes_reindexed += 1;
        } else {
            failed += 1;
        }
        for att in &atts {
            if let Ok(bytes) = state.blobs.get_team_object(team_id, &att.blob_uri).await {
                if index_attachment_embedding_mode(state, note, att, &bytes, true).await.is_ok() {
                    attachments_reindexed += 1;
                } else {
                    failed += 1;
                }
            }
        }
    }
    let events = state.metadata.list_events(team_id, None, 5000).await?;
    let mut events_reindexed = 0u64;
    for event in &events {
        if event.source_kind == "note" || event.event_type == "note.created" {
            continue;
        }
        if index_event_embedding_mode(state, event, true).await.is_ok() {
            events_reindexed += 1;
        } else {
            failed += 1;
        }
    }
    Ok(serde_json::json!({
        "team_id": team_id,
        "embedding_backend": backend,
        "dimensions": dimensions,
        "notes_reindexed": notes_reindexed,
        "attachments_reindexed": attachments_reindexed,
        "events_reindexed": events_reindexed,
        "failed": failed,
    }))
}

pub async fn run_team_compaction(
    state: &Arc<AppState>,
    team_id: Uuid,
    req: &CompactionRequest,
) -> BiomeResult<CompactionReport> {
    let now = match req.as_of.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => DateTime::parse_from_rfc3339(raw)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|_| BiomeError::BadRequest("invalid RFC3339 `as_of` timestamp".into()))?,
        None => Utc::now(),
    };
    let providers = state.metadata.list_providers(team_id).await?;
    let mut provider_retention_days = HashMap::new();
    for prov in providers {
        if let Ok(spec) = ProviderSpec::from_yaml(&prov.yaml_spec) {
            if let Some(days) = spec.spec.retention_days {
                provider_retention_days.insert(prov.slug, days);
            }
        }
    }
    let default_event = (DEFAULT_EVENT_RETENTION_DAYS as i64) * 86_400;
    let default_log = (DEFAULT_LOG_RETENTION_DAYS as i64) * 86_400;
    let default_turn = (DEFAULT_TURN_RETENTION_DAYS as i64) * 86_400;
    let default_note_grace = (DEFAULT_NOTE_GRACE_DAYS as i64) * 86_400;
    let default_bundle = (DEFAULT_ATTACHMENT_BUNDLE_DAYS as i64) * 86_400;

    let plan = CompactionPlan {
        now,
        dry_run: req.dry_run,
        event_retention_seconds: req.event_retention_seconds.or(req.older_than_seconds).unwrap_or(default_event).max(0),
        provider_retention_days,
        override_provider_retention: req.older_than_seconds.is_some() || req.event_retention_seconds.is_some(),
        log_retention_seconds: req.log_retention_seconds.or(req.older_than_seconds).unwrap_or(default_log).max(0),
        max_log_entries: req.max_log_entries.unwrap_or(DEFAULT_MAX_LOG_ENTRIES),
        turn_retention_seconds: req.turn_retention_seconds.or(req.older_than_seconds).unwrap_or(default_turn).max(0),
        note_grace_seconds: req.note_grace_seconds.or(req.older_than_seconds).unwrap_or(default_note_grace).max(0),
        attachment_bundle_retention_seconds: req.attachment_bundle_retention_seconds.or(req.older_than_seconds).unwrap_or(default_bundle).max(0),
    };

    let mut outcome = state.metadata.compact_team(team_id, &plan).await?;
    if !plan.dry_run {
        let mut blobs_removed = 0u64;
        for uri in &outcome.blob_uris_to_delete {
            if state.blobs.delete_team_object(team_id, uri).await.is_ok() {
                blobs_removed += 1;
            }
        }
        outcome.report.blobs_removed = blobs_removed;
    }
    if let Some(ref local_dir) = state.config.local_data_dir {
        outcome.report.local_runs_removed = prune_local_run_logs(
            std::path::Path::new(local_dir),
            team_id,
            plan.now,
            plan.log_retention_seconds,
            plan.max_log_entries,
            plan.dry_run,
        );
    }
    Ok(outcome.report)
}

pub fn spawn_background_workers(state: Arc<AppState>) {
    if state.config.enable_pubsub_pull_worker {
        let st = state.clone();
        tokio::spawn(async move {
            info!("starting Pub/Sub pull hook worker on subscription `{}`", st.config.pubsub_subscription);
            loop {
                match drain_pubsub_once(&st, 4).await {
                    Ok(0) => tokio::time::sleep(Duration::from_millis(250)).await,
                    Ok(_) => {}
                    Err(e) => {
                        error!("Pub/Sub pull worker error: {}", e);
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
        });
    }

    let st_poll = state.clone();
    tokio::spawn(async move {
        let mut last_polled: HashMap<Uuid, std::time::Instant> = HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let Ok(providers) = st_poll.metadata.list_all_poll_providers().await else { continue };
            for prov in providers {
                let Ok(spec) = ProviderSpec::from_yaml(&prov.yaml_spec) else { continue };
                let Some(poll_cfg) = &spec.spec.source.poll else { continue };
                let interval = Duration::from_secs(poll_cfg.interval_seconds.max(5));
                if last_polled.get(&prov.id).is_some_and(|t| t.elapsed() < interval) {
                    continue;
                }
                last_polled.insert(prov.id, std::time::Instant::now());
                let _ = poll_single_provider(&st_poll, &prov).await;
            }
        }
    });

    let st_ttl = state.clone();
    tokio::spawn(async move {
        let mut tick: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(600)).await;
            tick = tick.wrapping_add(1);
            match st_ttl.metadata.purge_expired_embeddings(None, Utc::now()).await {
                Ok(purged) if purged > 0 => info!("purged {} expired embedding vector(s)", purged),
                Ok(_) => {}
                Err(e) => warn!("expired embedding purge failed: {}", e),
            }
            if tick % 6 == 0 {
                if let Ok(team_ids) = st_ttl.metadata.list_all_team_ids().await {
                    let req = CompactionRequest::default();
                    for tid in team_ids {
                        match run_team_compaction(&st_ttl, tid, &req).await {
                            Ok(r) if r.events_removed + r.notes_removed + r.session_turns_removed + r.hook_executions_removed + r.coordinator_dispatches_removed + r.blobs_removed > 0 => {
                                info!("compacted team {}: {} events, {} notes, {} turns, {} blobs removed", tid, r.events_removed, r.notes_removed, r.session_turns_removed, r.blobs_removed);
                            }
                            Ok(_) => {}
                            Err(e) => warn!("background compaction failed for team {}: {}", tid, e),
                        }
                    }
                }
            }
        }
    });
}
