use async_trait::async_trait;
use biome_core::{BiomeError, BiomeResult};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::fmt::Write;

#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    fn backend_name(&self) -> &'static str;
    async fn embed(&self, text: &str) -> BiomeResult<Vec<f64>>;
    fn dimensions(&self) -> usize;
}

pub fn format_pgvector_literal(vec: &[f64]) -> String {
    let mut out = String::with_capacity(vec.len() * 10 + 2);
    out.push('[');
    for (idx, v) in vec.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{:.6}", if v.is_finite() { *v } else { 0.0 });
    }
    out.push(']');
    out
}

pub struct LocalHashEmbedder {
    dims: usize,
}

const MAX_LOCAL_EMBED_INPUT_BYTES: usize = 32 * 1024;
const MAX_EMBED_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_EMBED_ERROR_BYTES: usize = 4 * 1024;
const MAX_EMBED_DIMS: usize = 16_000;

impl LocalHashEmbedder {
    pub fn new(dims: usize) -> Self {
        Self { dims: dims.clamp(32, 4096) }
    }
}

impl Default for LocalHashEmbedder {
    fn default() -> Self {
        Self::new(128)
    }
}

#[async_trait]
impl EmbeddingProvider for LocalHashEmbedder {
    fn backend_name(&self) -> &'static str { "local_hash" }
    async fn embed(&self, text: &str) -> BiomeResult<Vec<f64>> { Ok(compute_local_embedding(text, self.dims)) }
    fn dimensions(&self) -> usize { self.dims }
}

pub fn compute_local_embedding(text: &str, dims: usize) -> Vec<f64> {
    let dims = dims.min(4096);
    if dims == 0 {
        return Vec::new();
    }
    let bounded = if text.len() <= MAX_LOCAL_EMBED_INPUT_BYTES {
        text
    } else {
        let mut end = MAX_LOCAL_EMBED_INPUT_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    };
    let mut vec = vec![0.0_f64; dims];
    let normalized: String = bounded.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    let tokens: Vec<&str> = normalized.split_whitespace().filter(|t| t.len() >= 2).collect();

    for token in &tokens {
        add_feature(&mut vec, token, 2.0);
        let chars: Vec<char> = token.chars().collect();
        for win in chars.windows(3) {
            let mut gram = String::with_capacity(12);
            for c in win { gram.push(*c); }
            add_feature(&mut vec, &gram, 0.7);
        }
    }
    for pair in tokens.windows(2) {
        add_feature_pair(&mut vec, pair[0], pair[1], 1.5);
    }

    let norm = vec.iter().map(|x| x * x).sum::<f64>().sqrt();
    if norm > 0.0 {
        for x in &mut vec {
            *x /= norm;
        }
    }
    vec
}

fn add_feature(vec: &mut [f64], feature: &str, weight: f64) {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in feature.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let sign = if ((hash >> 63) & 1) == 0 { 1.0 } else { -1.0 };
    vec[(hash as usize) % vec.len()] += sign * weight;
}

fn add_feature_pair(vec: &mut [f64], a: &str, b: &str, weight: f64) {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in a.as_bytes().iter().chain(b"_".iter()).chain(b.as_bytes().iter()) {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let sign = if ((hash >> 63) & 1) == 0 { 1.0 } else { -1.0 };
    vec[(hash as usize) % vec.len()] += sign * weight;
}

pub fn cosine_similarity(a: &[f64], b: &[f64]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (x, y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return 0.0;
        }
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if !denom.is_finite() || denom == 0.0 {
        0.0
    } else {
        let s = dot / denom;
        if s.is_finite() { s } else { 0.0 }
    }
}

fn validate_embed_base_url(raw: &str, label: &str) -> BiomeResult<reqwest::Url> {
    let parsed = reqwest::Url::parse(raw)
        .map_err(|_| BiomeError::BadRequest(format!("invalid {} URL", label)))?;
    if !matches!(parsed.scheme(), "https" | "http")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(BiomeError::BadRequest(format!(
            "{} URL must be a clean http:// or https:// base URL without credentials, query, or fragment",
            label
        )));
    }
    Ok(parsed)
}

fn cap_embed_input(text: &str) -> &str {
    biome_core::truncate_utf8_prefix(text, 32 * 1024)
}

async fn read_capped_bytes(mut resp: reqwest::Response, max_bytes: usize, label: &str) -> BiomeResult<Vec<u8>> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        let clean = e.without_url();
        tracing::warn!(provider = label, error = %clean, "embedding response stream failed");
        BiomeError::Internal(format!("{} response read failed: {}", label, clean))
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BiomeError::Internal(format!("{} response exceeded {} byte limit", label, max_bytes)));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn send_embed_json<T: DeserializeOwned>(req: reqwest::RequestBuilder, label: &str) -> BiomeResult<T> {
    let resp = req.send().await.map_err(|e| {
        let clean = e.without_url();
        tracing::warn!(provider = label, error = %clean, "embedding upstream request failed");
        BiomeError::Internal(format!("{} request failed: {}", label, clean))
    })?;
    if !resp.status().is_success() {
        let status = resp.status();
        let bytes = read_capped_bytes(resp, MAX_EMBED_ERROR_BYTES, label).await.unwrap_or_default();
        let body: String = String::from_utf8_lossy(&bytes).chars().take(512).collect();
        tracing::warn!(provider = label, status = %status, body = %body, "embedding upstream returned non-success status");
        return Err(BiomeError::Internal(format!("{} returned HTTP {}", label, status)));
    }
    let bytes = read_capped_bytes(resp, MAX_EMBED_RESPONSE_BYTES, label).await?;
    serde_json::from_slice(&bytes).map_err(|e| {
        tracing::warn!(provider = label, error = %e, "invalid embedding upstream JSON");
        BiomeError::Internal(format!("invalid {} JSON", label))
    })
}

pub struct HttpEmbeddingProvider {
    url: String,
    api_key: Option<String>,
    model: String,
    dims: usize,
    client: reqwest::Client,
}

impl HttpEmbeddingProvider {
    pub fn with_client(
        url: String, api_key: Option<String>, model: String, dims: usize, client: reqwest::Client,
    ) -> Self {
        Self { url, api_key, model, dims, client }
    }
}

#[derive(Deserialize)]
struct OpenAiEmbedResponse {
    data: Vec<OpenAiEmbedItem>,
}

#[derive(Deserialize)]
struct OpenAiEmbedItem {
    embedding: Vec<f64>,
}

#[async_trait]
impl EmbeddingProvider for HttpEmbeddingProvider {
    fn backend_name(&self) -> &'static str { "openai_compat" }

    async fn embed(&self, text: &str) -> BiomeResult<Vec<f64>> {
        let mut parsed = validate_embed_base_url(&self.url, "embedding provider")?;
        let p = parsed.path().trim_end_matches('/').to_string();
        if !p.ends_with("/embeddings") {
            parsed.set_path(&format!("{}/embeddings", p));
        }
        let endpoint = parsed.to_string();
        let capped_text = cap_embed_input(text);
        let mut req = self.client.post(&endpoint).json(&serde_json::json!({ "model": self.model, "input": capped_text }));
        if let Some(key) = self.api_key.as_deref().filter(|s| !s.is_empty()) {
            req = req.bearer_auth(key);
        }
        let parsed: OpenAiEmbedResponse = send_embed_json(req, "embedding API").await?;
        let vec = parsed.data.into_iter().next().map(|d| d.embedding)
            .ok_or_else(|| BiomeError::Internal("embedding API returned empty data".into()))?;
        if vec.is_empty() || vec.len() > MAX_EMBED_DIMS || !vec.iter().all(|v| v.is_finite()) {
            return Err(BiomeError::Internal("embedding API returned empty, oversized, or non-finite vector".into()));
        }
        Ok(vec)
    }

    fn dimensions(&self) -> usize { self.dims }
}

pub struct GeminiEmbeddingProvider {
    api_base: String,
    api_key: String,
    model: String,
    dims: usize,
    client: reqwest::Client,
}

impl GeminiEmbeddingProvider {
    pub fn with_client(
        api_base: String, api_key: String, model: String, dims: usize, client: reqwest::Client,
    ) -> Self {
        Self { api_base, api_key, model, dims, client }
    }
}

#[derive(Deserialize)]
struct GeminiEmbedResponse {
    embedding: GeminiEmbedValues,
}

#[derive(Deserialize)]
struct GeminiEmbedValues {
    values: Vec<f64>,
}

#[async_trait]
impl EmbeddingProvider for GeminiEmbeddingProvider {
    fn backend_name(&self) -> &'static str { "gemini" }

    async fn embed(&self, text: &str) -> BiomeResult<Vec<f64>> {
        biome_core::validate_model_identifier(&self.model).map_err(BiomeError::BadRequest)?;
        let parsed_base = validate_embed_base_url(&self.api_base, "Gemini embedding API base")?;
        let encoded_model = biome_core::percent_encode_unreserved(&self.model);
        let endpoint = format!("{}/models/{}:embedContent", parsed_base.as_str().trim_end_matches('/'), encoded_model);
        let capped_text = cap_embed_input(text);
        let mut body = serde_json::json!({ "content": { "parts": [{ "text": capped_text }] } });
        if self.dims > 0 {
            body["outputDimensionality"] = serde_json::json!(self.dims);
        }
        let req = self.client.post(&endpoint).header("x-goog-api-key", &self.api_key).json(&body);
        let parsed: GeminiEmbedResponse = send_embed_json(req, "Gemini embedding API").await?;
        if parsed.embedding.values.is_empty()
            || parsed.embedding.values.len() > MAX_EMBED_DIMS
            || !parsed.embedding.values.iter().all(|v| v.is_finite())
        {
            return Err(BiomeError::Internal("Gemini embedding API returned empty, oversized, or non-finite vector".into()));
        }
        Ok(parsed.embedding.values)
    }

    fn dimensions(&self) -> usize { self.dims }
}
