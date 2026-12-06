use crate::embeddings::EmbeddingProvider;
use async_trait::async_trait;
use biome_core::{BiomeError, BiomeResult};
use candle_core::quantized::{gguf_file, QMatMul};
use candle_core::{Device, IndexOp, Module, Tensor};
use candle_nn::LayerNorm;
#[cfg(feature = "embedded-bge")]
use std::io::Cursor;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokenizers::{Tokenizer, TruncationDirection, TruncationParams, TruncationStrategy};
use tokio::sync::Semaphore;

pub const BGE_SMALL_DIMS: usize = 384;
const BGE_NUM_LAYERS: usize = 12;
const BGE_NUM_HEADS: usize = 12;
const BGE_HEAD_DIM: usize = 32;
const BGE_MAX_SEQ_LEN: usize = 512;
const BGE_MAX_INPUT_BYTES: usize = 16_384;
const BGE_MAX_CONCURRENCY: usize = 4;
const BGE_LAYER_NORM_EPS: f64 = 1e-12;
const BGE_GGUF_FILENAME: &str = "bge-small-en-v1.5-q8_0.gguf";
const BGE_TOKENIZER_FILENAME: &str = "tokenizer.json";

#[cfg(feature = "embedded-bge")]
static EMBEDDED_BGE_GGUF: &[u8] = include_bytes!("../assets/bge-small/bge-small-en-v1.5-q8_0.gguf");
#[cfg(feature = "embedded-bge")]
static EMBEDDED_BGE_TOKENIZER: &[u8] = include_bytes!("../assets/bge-small/tokenizer.json");

fn load_tensor<R: Read + Seek>(
    content: &gguf_file::Content,
    reader: &mut R,
    name: &str,
    device: &Device,
) -> BiomeResult<Tensor> {
    content
        .tensor(reader, name, device)
        .map_err(|e| BiomeError::Internal(format!("missing GGUF tensor `{}`: {}", name, e)))?
        .dequantize(device)
        .map_err(|e| BiomeError::Internal(format!("failed dequantizing `{}`: {}", name, e)))
}

struct QLinear {
    weight: QMatMul,
    bias: Tensor,
}

impl QLinear {
    fn load<R: Read + Seek>(
        content: &gguf_file::Content,
        reader: &mut R,
        prefix: &str,
        device: &Device,
    ) -> BiomeResult<Self> {
        let w_name = format!("{}.weight", prefix);
        let qt = content
            .tensor(reader, &w_name, device)
            .map_err(|e| BiomeError::Internal(format!("missing GGUF tensor `{}`: {}", w_name, e)))?;
        let weight = QMatMul::from_qtensor(qt)
            .map_err(|e| BiomeError::Internal(format!("failed building QMatMul `{}`: {}", w_name, e)))?;
        let bias = load_tensor(content, reader, &format!("{}.bias", prefix), device)?;
        Ok(Self { weight, bias })
    }

    fn forward(&self, x: &Tensor) -> candle_core::Result<Tensor> {
        self.weight.forward(x)?.broadcast_add(&self.bias)
    }
}

fn load_layer_norm<R: Read + Seek>(
    content: &gguf_file::Content,
    reader: &mut R,
    prefix: &str,
    device: &Device,
) -> BiomeResult<LayerNorm> {
    let weight = load_tensor(content, reader, &format!("{}.weight", prefix), device)?;
    let bias = load_tensor(content, reader, &format!("{}.bias", prefix), device)?;
    Ok(LayerNorm::new(weight, bias, BGE_LAYER_NORM_EPS))
}

struct BgeLayer {
    attn_q: QLinear,
    attn_k: QLinear,
    attn_v: QLinear,
    attn_output: QLinear,
    attn_output_norm: LayerNorm,
    ffn_up: QLinear,
    ffn_down: QLinear,
    layer_output_norm: LayerNorm,
}

impl BgeLayer {
    fn load<R: Read + Seek>(
        content: &gguf_file::Content,
        reader: &mut R,
        idx: usize,
        device: &Device,
    ) -> BiomeResult<Self> {
        let p = format!("blk.{}", idx);
        Ok(Self {
            attn_q: QLinear::load(content, reader, &format!("{}.attn_q", p), device)?,
            attn_k: QLinear::load(content, reader, &format!("{}.attn_k", p), device)?,
            attn_v: QLinear::load(content, reader, &format!("{}.attn_v", p), device)?,
            attn_output: QLinear::load(content, reader, &format!("{}.attn_output", p), device)?,
            attn_output_norm: load_layer_norm(content, reader, &format!("{}.attn_output_norm", p), device)?,
            ffn_up: QLinear::load(content, reader, &format!("{}.ffn_up", p), device)?,
            ffn_down: QLinear::load(content, reader, &format!("{}.ffn_down", p), device)?,
            layer_output_norm: load_layer_norm(content, reader, &format!("{}.layer_output_norm", p), device)?,
        })
    }

    fn forward(&self, x: &Tensor, seq_len: usize) -> candle_core::Result<Tensor> {
        let project_heads = |proj: &QLinear| -> candle_core::Result<Tensor> {
            proj.forward(x)?
                .reshape((1, seq_len, BGE_NUM_HEADS, BGE_HEAD_DIM))?
                .transpose(1, 2)?
                .contiguous()
        };
        let (q, k, v) = (
            project_heads(&self.attn_q)?,
            project_heads(&self.attn_k)?,
            project_heads(&self.attn_v)?,
        );
        let scale = (BGE_HEAD_DIM as f64).sqrt();
        let scores = (q.matmul(&k.transpose(2, 3)?)? / scale)?;
        let probs = candle_nn::ops::softmax_last_dim(&scores)?;
        let ctx = probs
            .matmul(&v)?
            .transpose(1, 2)?
            .contiguous()?
            .reshape((1, seq_len, BGE_SMALL_DIMS))?;
        let attn_out = self.attn_output.forward(&ctx)?;
        let x = self.attn_output_norm.forward(&(x + &attn_out)?)?;
        let h = self.ffn_up.forward(&x)?.gelu_erf()?;
        let ffn_out = self.ffn_down.forward(&h)?;
        self.layer_output_norm.forward(&(&x + &ffn_out)?)
    }
}

struct BgeSmallModel {
    device: Device,
    tokenizer: Tokenizer,
    token_embd: Tensor,
    position_embd: Tensor,
    token_type_zero: Tensor,
    token_embd_norm: LayerNorm,
    layers: Vec<BgeLayer>,
}

impl BgeSmallModel {
    fn from_readers<R: Read + Seek>(mut gguf_reader: R, tok_bytes: &[u8]) -> BiomeResult<Self> {
        let device = Device::Cpu;
        let mut tokenizer = Tokenizer::from_bytes(tok_bytes)
            .map_err(|e| BiomeError::Internal(format!("failed loading BGE tokenizer: {}", e)))?;
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: BGE_MAX_SEQ_LEN,
                strategy: TruncationStrategy::LongestFirst,
                stride: 0,
                direction: TruncationDirection::Right,
            }))
            .map_err(|e| BiomeError::Internal(format!("failed configuring BGE truncation: {}", e)))?;

        let content = gguf_file::Content::read(&mut gguf_reader)
            .map_err(|e| BiomeError::Internal(format!("failed parsing BGE GGUF: {}", e)))?;
        let token_embd = load_tensor(&content, &mut gguf_reader, "token_embd.weight", &device)?;
        let position_embd = load_tensor(&content, &mut gguf_reader, "position_embd.weight", &device)?;
        let token_type_zero = load_tensor(&content, &mut gguf_reader, "token_types.weight", &device)?
            .i(0)
            .map_err(|e| BiomeError::Internal(format!("failed indexing token_types: {}", e)))?;
        let token_embd_norm = load_layer_norm(&content, &mut gguf_reader, "token_embd_norm", &device)?;

        let mut layers = Vec::with_capacity(BGE_NUM_LAYERS);
        for i in 0..BGE_NUM_LAYERS {
            layers.push(BgeLayer::load(&content, &mut gguf_reader, i, &device)?);
        }
        Ok(Self {
            device,
            tokenizer,
            token_embd,
            position_embd,
            token_type_zero,
            token_embd_norm,
            layers,
        })
    }

    fn embed_sync(&self, text: &str) -> BiomeResult<Vec<f64>> {
        let encoding = self
            .tokenizer
            .encode(text, true)
            .map_err(|e| BiomeError::Internal(format!("BGE tokenization failed: {}", e)))?;
        let mut ids: Vec<u32> = encoding.get_ids().to_vec();
        if ids.is_empty() {
            ids.push(101);
            ids.push(102);
        }
        ids.truncate(BGE_MAX_SEQ_LEN);
        let seq_len = ids.len();
        let vec_f32 = (|| -> candle_core::Result<Vec<f32>> {
            let token_ids = Tensor::from_slice(&ids, (seq_len,), &self.device)?;
            let pos_ids = Tensor::arange(0u32, seq_len as u32, &self.device)?;
            let tok = self.token_embd.index_select(&token_ids, 0)?;
            let pos = self.position_embd.index_select(&pos_ids, 0)?;
            let emb = tok.broadcast_add(&pos)?.broadcast_add(&self.token_type_zero)?;
            let mut hidden = self.token_embd_norm.forward(&emb)?.unsqueeze(0)?;
            for layer in &self.layers {
                hidden = layer.forward(&hidden, seq_len)?;
            }
            hidden.i((0, 0))?.to_vec1::<f32>()
        })()
        .map_err(|e| BiomeError::Internal(format!("BGE forward pass failed: {}", e)))?;

        let mut out: Vec<f64> = vec_f32.into_iter().map(|v| if v.is_finite() { v as f64 } else { 0.0 }).collect();
        let norm = out.iter().map(|v| v * v).sum::<f64>().sqrt();
        if norm > 0.0 && norm.is_finite() {
            for v in &mut out {
                *v /= norm;
            }
        }
        Ok(out)
    }
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    biome_core::truncate_utf8_prefix(s, max_bytes)
}

#[derive(Clone)]
enum BgeSource {
    #[cfg(feature = "embedded-bge")]
    Embedded,
    Directory(PathBuf),
}

#[derive(Clone)]
pub struct LocalBgeEmbedder {
    source: BgeSource,
    model: Arc<Mutex<Option<Arc<BgeSmallModel>>>>,
    semaphore: Arc<Semaphore>,
}

fn dir_has_bge_assets(dir: &Path) -> bool {
    dir.join(BGE_GGUF_FILENAME).is_file() && dir.join(BGE_TOKENIZER_FILENAME).is_file()
}

#[cfg(not(feature = "embedded-bge"))]
fn find_bge_asset_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("BIOME_BGE_MODEL_DIR") {
        let p = PathBuf::from(raw.trim());
        if dir_has_bge_assets(&p) {
            return Some(p);
        }
    }
    #[cfg(debug_assertions)]
    {
        let workspace_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets").join("bge-small");
        if dir_has_bge_assets(&workspace_dir) {
            return Some(workspace_dir);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let cache_dir = PathBuf::from(home).join(".local").join("share").join("biome").join("models").join("bge-small-en-v1.5");
        if dir_has_bge_assets(&cache_dir) {
            return Some(cache_dir);
        }
    }
    None
}

impl LocalBgeEmbedder {
    fn from_source(source: BgeSource) -> Self {
        Self {
            source,
            model: Arc::new(Mutex::new(None)),
            semaphore: Arc::new(Semaphore::new(BGE_MAX_CONCURRENCY)),
        }
    }

    pub fn try_new() -> Option<Self> {
        #[cfg(feature = "embedded-bge")]
        {
            return Some(Self::from_source(BgeSource::Embedded));
        }
        #[cfg(not(feature = "embedded-bge"))]
        {
            Some(Self::from_source(BgeSource::Directory(find_bge_asset_dir()?)))
        }
    }

    fn load_model(&self) -> BiomeResult<Arc<BgeSmallModel>> {
        let mut guard = self.model.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = guard.as_ref() {
            return Ok(m.clone());
        }
        let loaded = match &self.source {
            #[cfg(feature = "embedded-bge")]
            BgeSource::Embedded => {
                BgeSmallModel::from_readers(Cursor::new(EMBEDDED_BGE_GGUF), EMBEDDED_BGE_TOKENIZER)?
            }
            BgeSource::Directory(dir) => {
                let gguf = std::fs::File::open(dir.join(BGE_GGUF_FILENAME))
                    .map_err(|e| BiomeError::Internal(format!("failed opening BGE GGUF: {}", e)))?;
                let tok_bytes = std::fs::read(dir.join(BGE_TOKENIZER_FILENAME))
                    .map_err(|e| BiomeError::Internal(format!("failed reading BGE tokenizer: {}", e)))?;
                BgeSmallModel::from_readers(std::io::BufReader::new(gguf), &tok_bytes)?
            }
        };
        let arc = Arc::new(loaded);
        *guard = Some(arc.clone());
        Ok(arc)
    }
}

#[async_trait]
impl EmbeddingProvider for LocalBgeEmbedder {
    fn backend_name(&self) -> &'static str {
        "local_bge_small"
    }

    async fn embed(&self, text: &str) -> BiomeResult<Vec<f64>> {
        let permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| BiomeError::Internal(format!("BGE concurrency semaphore closed: {}", e)))?;
        let this = self.clone();
        let owned_text = truncate_utf8_prefix(text, BGE_MAX_INPUT_BYTES).to_string();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            this.load_model()?.embed_sync(&owned_text)
        })
            .await
            .map_err(|e| BiomeError::Internal(format!("BGE embed task failed: {}", e)))?
    }

    fn dimensions(&self) -> usize {
        BGE_SMALL_DIMS
    }
}
