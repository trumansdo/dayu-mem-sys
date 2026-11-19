//! 进程内 GGUF 嵌入后端（`llama-cpp-2`）
//!
//! 提供两种能力：
//!
//! - [`GgufEmbeddingBackend`]：实现 [`EmbeddingBackend`]，Cls pooling 取整句向量
//! - [`GgufMultiVectorBackend`]：实现 [`MultiVectorBackend`]，None pooling 取逐 token 向量
//!
//! 两者共用同一个 [`GgufInner`]（模型只加载一次），可以同时持有。
//!
//! # 为什么需要 `spawn_blocking`
//!
//! `llama.cpp` 的 `decode` 是**同步阻塞**的 CPU 密集调用（一次 20–200 ms）。
//! 直接在 async 上下文里调用会占死 tokio worker，让同一 runtime 上的
//! HTTP 请求全部排队。所以所有 `decode` 都包在
//! [`tokio::task::spawn_blocking`] 里。
//!
//! # 为什么 `LlamaContext` 每次新建
//!
//! `LlamaContext` 持有 KV cache 和内部状态，**不是 `Send`**，不能跨线程复用。
//! 每次编码新建一个 context 的开销（约 1–3 ms）远小于一次 decode。
//! 复用 context 需要线程局部池，第一版不做（`docs/16` §5.2.4 的同类判断）。
//!
//! # ColBERT 投影
//!
//! bge-m3 的 GGUF **不包含** `colbert_linear` 投影层（它在 `BAAI/bge-m3`
//! 仓库的 `colbert_linear.pt` 里）。本后端支持两种模式：
//!
//! | 配置 | `token_dim` | 说明 |
//! |:--|--:|:--|
//! | `colbert_dir` 有值 | 1024 | bge-m3 的 ColBERT 输出（`docs/16` §10 待定项） |
//! | `colbert_dir` 为 `None` | `n_embd` | 直接用 hidden state（Qwen3 等无投影层的模型） |
//!
//! 两种模式都强制 L2 归一化，满足 `maxsim_norm` 的 `[0, 1]` 假设
//! （`docs/16` §5.2.3 要点 7）。

use crate::colbert::ColbertLinear;
use async_trait::async_trait;
use dayu_domain::error::EmbeddingError;
use dayu_domain::multivec::MultiVector;
use dayu_domain::traits::{EmbeddingBackend, MultiVectorBackend};
use llama_cpp_2::context::params::{LlamaContextParams, LlamaPoolingType};
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::token::LlamaToken;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// 全局 `LlamaBackend`
///
/// `llama.cpp` 的 backend 初始化是**进程级一次性的**：第二次调
/// `LlamaBackend::init()` 返回 `BackendAlreadyInitialized`。
/// 而我们要同时加载两个模型（dense + 多向量），或者调用方重复
/// `GgufEmbeddingBackend::new()`，所以必须缓存。
///
/// 用 `OnceLock<Result<...>>` 而不是 `OnceLock<...>`：初始化失败也要
/// 缓存失败原因，否则每次调用都重试一遍，错误信息会被刷屏。
fn global_backend() -> Result<&'static LlamaBackend, EmbeddingError> {
    static CELL: OnceLock<Result<&'static LlamaBackend, String>> = OnceLock::new();
    let cell = CELL.get_or_init(|| {
        LlamaBackend::init()
            .map(|b| Box::leak(Box::new(b)) as &'static LlamaBackend)
            .map_err(|e| e.to_string())
    });
    cell.as_ref()
        .map(|b| *b)
        .map_err(|e| EmbeddingError::InferenceFailed(format!("LlamaBackend::init：{e}")))
}

/// bge-m3 / Qwen 系列的 special token 上界（`<s>`=0, `<pad>`=1, `</s>`=2, `<unk>`=3）
///
/// 多向量只保留「真实文本 token」，特殊 token 参与 MaxSim 会引入
/// 与语义无关的匹配项。用固定上界而不是查 vocab，是因为各家 GGUF 的
/// special token id 都落在这个区间内，而逐个查表要拿到 `LlamaTokenAttr`
/// 的位掩码，代价大于收益。
const SPECIAL_TOKEN_MAX_ID: i32 = 3;

/// GGUF 后端配置
#[derive(Debug, Clone)]
pub struct GgufConfig {
    /// `.gguf` 模型文件路径
    pub model_path: PathBuf,
    /// ColBERT 投影权重目录（含 `colbert_weight.f16` / `colbert_bias.f16`）
    ///
    /// `None` → 不做投影，直接用 hidden state（维度 = `n_embd`）
    pub colbert_dir: Option<PathBuf>,
    /// 解码线程数；`0` → 由 llama.cpp 决定（= 物理核数）
    pub n_threads: i32,
    /// 上下文窗口；`0` → 按输入长度动态设置
    pub n_ctx: u32,
    /// 多向量的 token 上限（超出截断）
    ///
    /// 为什么截断：`docs/16` §5.1 的存储预算按 32 token 算。
    /// 截断取**前 N 个**（不是随机采样）——前 N 个包含标题、首句、
    /// 主谓宾，是信息密度最高的部分。
    pub max_tokens: usize,
}

impl Default for GgufConfig {
    fn default() -> Self {
        Self {
            model_path: PathBuf::new(),
            colbert_dir: None,
            n_threads: 0,
            n_ctx: 0,
            max_tokens: 32,
        }
    }
}

/// 共享的模型状态
///
/// `LlamaBackend` 是全局单例（`init` 只能调一次），用 `&'static` 持有；
/// `LlamaModel` 只读，多线程共享安全（llama.cpp server 同样做法）。
struct GgufInner {
    backend: &'static LlamaBackend,
    model: LlamaModel,
    colbert: Option<ColbertLinear>,
    config: GgufConfig,
}

// SAFETY: `LlamaModel` 加载后权重只读，`llama.cpp` 保证多线程并发
// `llama_decode` 时模型状态不被修改（每个 context 有独立 KV cache）。
// `LlamaBackend` 是零大小的全局句柄，无内部可变状态。
unsafe impl Send for GgufInner {}
unsafe impl Sync for GgufInner {}

impl GgufInner {
    fn load(config: GgufConfig) -> Result<Self, EmbeddingError> {
        if !config.model_path.is_file() {
            return Err(EmbeddingError::ModelNotLoaded);
        }

        let backend = global_backend()?;

        let model = LlamaModel::load_from_file(backend, &config.model_path, &LlamaModelParams::default())
            .map_err(|e| EmbeddingError::InferenceFailed(format!("加载 GGUF 失败：{e}")))?;

        let colbert = match &config.colbert_dir {
            Some(dir) => Some(
                ColbertLinear::load(dir)
                    .map_err(|e| EmbeddingError::InferenceFailed(format!("加载 ColBERT 权重失败：{e}")))?,
            ),
            None => None,
        };

        Ok(Self {
            backend,
            model,
            colbert,
            config,
        })
    }

    /// 分词
    fn tokenize(&self, text: &str) -> Vec<i32> {
        self.model
            .vocab()
            .tokenize(text.as_bytes(), true, false)
            .iter()
            .map(|t| t.0)
            .collect()
    }

    /// 按 `max_tokens` 截断
    fn truncate(&self, mut ids: Vec<i32>) -> Vec<i32> {
        if ids.len() > self.config.max_tokens {
            ids.truncate(self.config.max_tokens);
        }
        ids
    }

    /// 构造 context 参数
    fn ctx_params(&self, total_tokens: usize, n_seq: usize, pooling: LlamaPoolingType) -> LlamaContextParams {
        let n_ctx = if self.config.n_ctx > 0 {
            self.config.n_ctx
        } else {
            // 留 64 token 余量给特殊 token 和 BOS
            (total_tokens + 64) as u32
        };
        let params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(n_ctx))
            .with_n_seq_max(n_seq as u32)
            .with_n_batch(total_tokens.max(1) as u32)
            .with_embeddings(true)
            .with_pooling_type(pooling);
        match self.config.n_threads {
            0 => params,
            n => params.with_n_threads(n),
        }
    }

    /// 把 token 序列塞进 batch（每个 seq 独立）
    fn fill_batch(&self, batch: &mut LlamaBatch, tokenized: &[Vec<i32>]) -> Result<(), EmbeddingError> {
        let mut pos = 0i32;
        for (seq, ids) in tokenized.iter().enumerate() {
            for &id in ids {
                batch
                    .add(LlamaToken(id), pos, &[seq as i32], true)
                    .map_err(|e| EmbeddingError::InferenceFailed(format!("batch.add：{e}")))?;
                pos += 1;
            }
        }
        Ok(())
    }
}

// ============================================================
// 单向量后端
// ============================================================

/// GGUF 单向量后端（Cls pooling）
pub struct GgufEmbeddingBackend {
    inner: Arc<GgufInner>,
}

impl GgufEmbeddingBackend {
    /// 加载模型
    pub fn new(config: GgufConfig) -> Result<Self, EmbeddingError> {
        Ok(Self {
            inner: Arc::new(GgufInner::load(config)?),
        })
    }

    /// 与多向量后端共享同一份模型（避免加载两次）
    ///
    /// 返回的多向量后端与 `self` 共用同一份 `GgufInner`，
    /// 模型权重只加载一次。
    pub fn multi_vector(&self) -> GgufMultiVectorBackend {
        GgufMultiVectorBackend::from_inner(Arc::clone(&self.inner))
    }
}

#[async_trait]
impl EmbeddingBackend for GgufEmbeddingBackend {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        let mut out = self.embed_batch(&[text.to_string()]).await?;
        out.pop().ok_or(EmbeddingError::ModelNotLoaded)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let inner = Arc::clone(&self.inner);
        let owned: Vec<String> = texts.to_vec();
        tokio::task::spawn_blocking(move || encode_single(&inner, &owned))
            .await
            .map_err(|e| EmbeddingError::InferenceFailed(format!("spawn_blocking：{e}")))?
    }

    fn dimension(&self) -> usize {
        self.inner.model.n_embd() as usize
    }
}

/// 同步批量编码（Cls pooling）
fn encode_single(inner: &GgufInner, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
    let tokenized: Vec<Vec<i32>> = texts.iter().map(|t| inner.tokenize(t)).collect();
    let total: usize = tokenized.iter().map(Vec::len).sum();
    if total == 0 {
        return Err(EmbeddingError::TokenizationFailed("批量输入为空".into()));
    }

    let params = inner.ctx_params(total, texts.len(), LlamaPoolingType::Cls);
    let mut ctx = inner
        .model
        .new_context(inner.backend, params)
        .map_err(|e| EmbeddingError::InferenceFailed(format!("new_context：{e}")))?;

    let mut batch = LlamaBatch::new(total, texts.len() as i32);
    inner.fill_batch(&mut batch, &tokenized)?;
    // embedding-only 模式必须用 encode()：decode() 会静默降级
    // （llama.cpp 打印 "cannot decode batches with this context"）
    // 并返回错误的向量
    ctx.encode(&mut batch)
        .map_err(|e| EmbeddingError::InferenceFailed(format!("encode：{e}")))?;

    let mut out = Vec::with_capacity(texts.len());
    for seq in 0..texts.len() {
        let v = ctx
            .embeddings_seq_ith(seq as i32)
            .map_err(|e| EmbeddingError::InferenceFailed(format!("embeddings_seq_ith：{e}")))?;
        let mut v = v.to_vec();
        l2_normalize(&mut v);
        out.push(v);
    }
    Ok(out)
}

// ============================================================
// 多向量后端
// ============================================================

/// GGUF 多向量后端（None pooling，逐 token）
pub struct GgufMultiVectorBackend {
    inner: Arc<GgufInner>,
    token_dim: usize,
}

impl GgufMultiVectorBackend {
    /// 从已有单向量后端共享模型（内部用）
    fn from_inner(inner: Arc<GgufInner>) -> Self {
        let token_dim = inner
            .colbert
            .as_ref()
            .map_or_else(|| inner.model.n_embd() as usize, |c| c.dim_out());
        Self { inner, token_dim }
    }

    /// 独立加载
    pub fn new(config: GgufConfig) -> Result<Self, EmbeddingError> {
        Ok(Self::from_inner(Arc::new(GgufInner::load(config)?)))
    }
}

#[async_trait]
impl MultiVectorBackend for GgufMultiVectorBackend {
    async fn encode_tokens(&self, text: &str) -> Result<MultiVector, EmbeddingError> {
        let mut out = self.encode_tokens_batch(&[text.to_string()]).await?;
        out.pop().ok_or(EmbeddingError::ModelNotLoaded)
    }

    async fn encode_tokens_batch(&self, texts: &[String]) -> Result<Vec<MultiVector>, EmbeddingError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let inner = Arc::clone(&self.inner);
        let owned: Vec<String> = texts.to_vec();
        tokio::task::spawn_blocking(move || encode_multi(&inner, &owned))
            .await
            .map_err(|e| EmbeddingError::InferenceFailed(format!("spawn_blocking：{e}")))?
    }

    fn token_dim(&self) -> usize {
        self.token_dim
    }
}

/// 同步批量编码（None pooling）
fn encode_multi(inner: &GgufInner, texts: &[String]) -> Result<Vec<MultiVector>, EmbeddingError> {
    // 截断后再统计，避免 n_ctx 被超长输入撑爆
    let tokenized: Vec<Vec<i32>> = texts
        .iter()
        .map(|t| inner.truncate(inner.tokenize(t)))
        .collect();
    let total: usize = tokenized.iter().map(Vec::len).sum();
    if total == 0 {
        return Err(EmbeddingError::TokenizationFailed("批量输入为空".into()));
    }

    let params = inner.ctx_params(total, texts.len(), LlamaPoolingType::None);
    let mut ctx = inner
        .model
        .new_context(inner.backend, params)
        .map_err(|e| EmbeddingError::InferenceFailed(format!("new_context：{e}")))?;

    let mut batch = LlamaBatch::new(total, texts.len() as i32);
    inner.fill_batch(&mut batch, &tokenized)?;
    // embedding-only 模式必须用 encode()：decode() 会静默降级
    // （llama.cpp 打印 "cannot decode batches with this context"）
    // 并返回错误的向量
    ctx.encode(&mut batch)
        .map_err(|e| EmbeddingError::InferenceFailed(format!("encode：{e}")))?;

    // 每个 seq 的 token 在 batch 里的绝对位置
    let mut starts = Vec::with_capacity(texts.len());
    let mut pos = 0i32;
    for ids in &tokenized {
        starts.push(pos);
        pos += ids.len() as i32;
    }

    let mut out = Vec::with_capacity(texts.len());
    for (seq, ids) in tokenized.iter().enumerate() {
        let start = starts[seq];
        let mut tokens: Vec<Vec<f32>> = Vec::with_capacity(ids.len());
        for k in 0..ids.len() {
            let abs = start + k as i32;
            let h = ctx
                .embeddings_ith(abs)
                .map_err(|e| EmbeddingError::InferenceFailed(format!("embeddings_ith({abs})：{e}")))?;

            // 跳过特殊 token：它们与语义无关，参与 MaxSim 会引入噪声
            if ids[k] <= SPECIAL_TOKEN_MAX_ID {
                continue;
            }

            let mut v = match &inner.colbert {
                Some(c) => c.apply(h).map_err(|e| {
                    EmbeddingError::InferenceFailed(format!("colbert 投影：{e}"))
                })?,
                None => h.to_vec(),
            };
            // 必须归一化，否则 dot != cosine（docs/16 §5.2.3 要点 7）
            l2_normalize(&mut v);
            tokens.push(v);
        }

        // 全部是特殊 token（如空串）→ 返回空多向量，调用方回退单通道
        let mv = MultiVector::from_tokens(&tokens, 0).unwrap_or(MultiVector {
            data: Vec::new(),
            dim: inner
                .colbert
                .as_ref()
                .map_or_else(|| inner.model.n_embd() as usize, |c| c.dim_out()),
            content_fingerprint: 0,
        });
        out.push(mv);
    }
    Ok(out)
}

// ============================================================
// 工具
// ============================================================

/// L2 归一化（原地）；零向量原样返回
fn l2_normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-12 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l2_normalize_gives_unit_norm() {
        let mut v = vec![3.0f32, 4.0];
        l2_normalize(&mut v);
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
        assert!((v[0] - 0.6).abs() < 1e-6);
        assert!((v[1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn l2_normalize_leaves_zero_vector_untouched() {
        let mut v = vec![0.0f32; 4];
        l2_normalize(&mut v);
        assert_eq!(v, vec![0.0f32; 4]);
    }

    #[test]
    fn default_config_is_sane() {
        let c = GgufConfig::default();
        assert_eq!(c.max_tokens, 32);
        assert_eq!(c.n_threads, 0);
        assert!(c.colbert_dir.is_none());
    }

    #[test]
    fn missing_model_file_reports_not_loaded() {
        let cfg = GgufConfig {
            model_path: PathBuf::from("/nonexistent/model.gguf"),
            ..Default::default()
        };
        match GgufInner::load(cfg) {
            Err(EmbeddingError::ModelNotLoaded) => {}
            other => panic!("期望 ModelNotLoaded，实际 {:?}", other.map(|_| "Ok")),
        }
    }
}
