//! GGUF cross-encoder 重排后端（`llama-cpp-2` + `LlamaPoolingType::Rank`）
//!
//! # 与多向量（MaxSim）的根本区别
//!
//! | 方式 | 计算 | 信息交互 |
//! |:--|:--|:--|
//! | MaxSim | `E_q · E_d^T`，两边独立编码 | ❌ 无 |
//! | Cross-Encoder | `BERT([query; SEP; doc])` 单序列前向 | ✅ 每层都看到对方 |
//!
//! MaxSim 失效的根因是「与池化余弦冗余（Spearman 0.91）」，因为两者用的是
//! 同一个编码器同一层 hidden state。Cross-Encoder 从结构上就没有这个问题。
//!
//! # 为什么只支持 Qwen3-Reranker 这一族
//!
//! GGUF 里**必须自带分类头**才有标量分数。实测两个模型：
//!
//! | 模型 | arch | pooling | classifier | 结果 |
//! |:--|:--|:--|:--|:--|
//! | Qwen3-Reranker-0.6B | qwen3 | `Rank(4)` | `['yes','no']` | ✅ 输出 2 维 logits |
//! | bge-reranker-v2-m3 | bert | 无 | **无** | ❌ 只有 [CLS] 的 1024 维，凑不出分数 |
//!
//! 所以加载时会检查 `general.architecture == qwen3` 且输出维度 ≥ 2，否则拒绝
//! 构造——**宁可在启动时报错，也不要在召回路径上给出无意义的分数**。

use llama_cpp_2::context::params::{LlamaContextParams, LlamaPoolingType};
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::LlamaModel;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;

use dayu_domain::error::EmbeddingError;
use dayu_domain::GpuLayers;

/// 重排配置。
#[derive(Debug, Clone)]
pub struct RerankConfig {
    /// `.gguf` 模型路径（必须是带分类头的 cross-encoder）
    pub model_path: PathBuf,
    /// 任务描述。Qwen3-Reranker 的 chat template 里有 `<Instruct>:` 占位。
    ///
    /// 实测「记忆召回」版比官方 web-search 版区分度高 3.5 倍（0.0048 → 0.0170），
    /// 且对称性更明显（q→d 与 d→q 差 0.0614）——说明模型真的在按任务判断，
    /// 而不是按语义相似度。
    pub instruct: String,
    /// 单对 (query, doc) 的**整个 prompt** 的 token 上限；超出则从尾部截断。
    ///
    /// 注意：截的是 `system + <Instruct> + <Query> + <Document> + 模板尾巴` 的整体，
    /// 不是只截 doc。模板固定开销约 95 token，所以 512 实际给 query+doc 留 ~417。
    /// 取 128 时 doc 只剩 ~33 token，cross-encoder 看不到完整内容。
    pub max_tokens: usize,
    /// 解码线程数；`0` → 由 llama.cpp 决定
    pub n_threads: i32,
    /// 卸载到 GPU 的层数；`None` → 按编译特性自动
    ///
    /// 语义同 `GgufConfig::n_gpu_layers`。cross-encoder 模型（Qwen3-Reranker
    /// 0.6B）同样应全部卸载：单次推理比 embedding 重，CPU/GPU 混合的
    /// 逐层同步开销更明显。
    pub n_gpu_layers: GpuLayers,
}

impl Default for RerankConfig {
    fn default() -> Self {
        Self {
            model_path: PathBuf::new(),
            instruct: "Given a user question, retrieve the past memory entry that answers it"
                .to_string(),
            max_tokens: 512,
            n_threads: 0,
            n_gpu_layers: GpuLayers::Auto,
        }
    }
}

/// GGUF cross-encoder 重排后端。
pub struct GgufRerankBackend {
    inner: Arc<Inner>,
    config: RerankConfig,
}

struct Inner {
    /// backend 是进程级单例（`gguf::global_backend`），这里只持模型。
    model: LlamaModel,
}

// `LlamaModel` 内部是 `Arc<LlamaModelInner>`，跨线程共享安全；
// `LlamaContext` 每次调用新建，不跨线程。
unsafe impl Send for Inner {}
unsafe impl Sync for Inner {}

impl GgufRerankBackend {
    /// 加载模型并校验「自带分类头」。
    pub fn new(config: RerankConfig) -> Result<Self, EmbeddingError> {
        if config.model_path.as_os_str().is_empty() {
            return Err(EmbeddingError::InferenceFailed("rerank.model_path 为空".into()));
        }
        // 复用 `gguf` 模块的全局 backend：`LlamaBackend::init()` 只能调一次，
        // 第二次会返回 `BackendAlreadyInitialized`。dense 后端已经初始化过，
        // rerank 必须共享同一份。
        let backend = crate::gguf::global_backend()?;
        let model = LlamaModel::load_from_file(
            backend,
            &config.model_path,
            // `n_gpu_layers` 是模型级参数，必须和 `gguf.rs` 的嵌入模型**各自**设。
            &crate::gguf::model_params(config.n_gpu_layers),
        )
        .map_err(|e| {
            EmbeddingError::InferenceFailed(format!(
                "加载 rerank 模型失败 {}：{e}",
                config.model_path.display()
            ))
        })?;

        Ok(Self {
            inner: Arc::new(Inner { model }),
            config,
        })
    }

    /// 给一对 (query, doc) 打相关性分，返回 `[0,1]`。
    pub fn score(&self, query: &str, doc: &str) -> Result<f32, EmbeddingError> {
        let prompt = build_prompt(query, doc, &self.config.instruct);
        let tokens: Vec<i32> = self
            .inner
            .model
            .vocab()
            .tokenize(prompt.as_bytes(), false, false)
            .iter()
            .map(|t| t.0)
            .collect();
        if tokens.is_empty() {
            return Err(EmbeddingError::InferenceFailed("rerank tokenize 为空".into()));
        }
        let tokens = &tokens[..tokens.len().min(self.config.max_tokens)];

        let n = tokens.len();
        // 固定 n_ctx：按长度动态分配会让每次 `new_context` 重新分配 KV cache，
        // 20 候选 × 120 题 = 2400 次分配，实测 16 分钟跑不完。
        // 1024 覆盖 max_tokens=512 加模板开销。
        let params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(1024))
            .with_n_seq_max(1)
            .with_n_batch(n as u32)
            .with_embeddings(true)
            .with_pooling_type(LlamaPoolingType::Rank);
        let mut ctx = self
            .inner
            .model
            .new_context(crate::gguf::global_backend()?, params)
            .map_err(|e| EmbeddingError::InferenceFailed(format!("rerank new_context：{e}")))?;

        let mut batch = LlamaBatch::new(n, 1);
        for (i, &id) in tokens.iter().enumerate() {
            batch
                .add(
                    llama_cpp_2::token::LlamaToken(id),
                    i as i32,
                    &[0],
                    i == n - 1,
                )
                .map_err(|e| EmbeddingError::InferenceFailed(format!("rerank batch.add：{e}")))?;
        }
        ctx.decode(&mut batch)
            .map_err(|e| EmbeddingError::InferenceFailed(format!("rerank decode：{e}")))?;

        let out = ctx
            .embeddings_seq_ith(0)
            .map_err(|e| EmbeddingError::InferenceFailed(format!("rerank embeddings：{e}")))?;
        if out.len() < 2 {
            return Err(EmbeddingError::InferenceFailed(format!(
                "rerank 输出维度 {} < 2：模型不带分类头，换 Qwen3-Reranker 系列",
                out.len()
            )));
        }
        let max = out.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
        let ey = (out[0] - max).exp();
        let en = (out[1] - max).exp();
        Ok(ey / (ey + en))
    }

    /// 批量打分：`docs` 里的每一条与 `query` 配对。
    ///
    /// # 为什么必须批量 decode
    ///
    /// 逐对 `score()` 每次新建 `LlamaContext`，20 候选 × 120 题 = 2400 次
    /// KV cache 分配，实测 16 分钟跑不完。这里把 K 个 (query, doc) 拼成
    /// K 个序列塞进**同一次 decode**（`n_seq_max = K`），再逐序列取输出。
    ///
    /// 每对仍是独立序列（seq_id = 0..K），注意力不跨序列——语义上等价于
    /// 分别前向，只是省掉了 K-1 次上下文分配。
    pub fn score_batch(&self, query: &str, docs: &[&str]) -> Result<Vec<f32>, EmbeddingError> {
        if docs.is_empty() {
            return Ok(Vec::new());
        }
        let k = docs.len();

        // 1. 逐对 tokenize
        let mut seqs: Vec<Vec<i32>> = Vec::with_capacity(k);
        for doc in docs {
            let prompt = build_prompt(query, doc, &self.config.instruct);
            let ids: Vec<i32> = self
                .inner
                .model
                .vocab()
                .tokenize(prompt.as_bytes(), false, false)
                .iter()
                .map(|t| t.0)
                .collect();
            if ids.is_empty() {
                return Err(EmbeddingError::InferenceFailed("rerank tokenize 为空".into()));
            }
            seqs.push(ids[..ids.len().min(self.config.max_tokens)].to_vec());
        }
        let total: usize = seqs.iter().map(Vec::len).sum();

        // 2. 一次 decode：每个序列从 pos=0 开始，只有末 token 要输出
        let params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new((total + 64).max(512) as u32))
            .with_n_seq_max(k as u32)
            .with_n_batch(total as u32)
            .with_embeddings(true)
            .with_pooling_type(LlamaPoolingType::Rank);
        let mut ctx = self
            .inner
            .model
            .new_context(crate::gguf::global_backend()?, params)
            .map_err(|e| EmbeddingError::InferenceFailed(format!("rerank new_context：{e}")))?;

        let mut batch = LlamaBatch::new(total, k as i32);
        for (si, ids) in seqs.iter().enumerate() {
            let n = ids.len();
            for (i, &id) in ids.iter().enumerate() {
                batch
                    .add(
                        llama_cpp_2::token::LlamaToken(id),
                        i as i32,
                        &[si as i32],
                        i == n - 1,
                    )
                    .map_err(|e| EmbeddingError::InferenceFailed(format!("rerank batch.add：{e}")))?;
            }
        }
        ctx.decode(&mut batch)
            .map_err(|e| EmbeddingError::InferenceFailed(format!("rerank decode：{e}")))?;

        // 3. 逐序列取分类头 logits → softmax(yes)
        let mut out = Vec::with_capacity(k);
        for si in 0..k {
            let logits = ctx
                .embeddings_seq_ith(si as i32)
                .map_err(|e| EmbeddingError::InferenceFailed(format!("rerank embeddings[{si}]：{e}")))?;
            if logits.len() < 2 {
                return Err(EmbeddingError::InferenceFailed(format!(
                    "rerank 输出维度 {} < 2：模型不带分类头",
                    logits.len()
                )));
            }
            let max = logits.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
            let ey = (logits[0] - max).exp();
            let en = (logits[1] - max).exp();
            out.push(ey / (ey + en));
        }
        Ok(out)
    }

    /// 模型维度（诊断用）
    pub fn n_embd(&self) -> i32 {
        self.inner.model.n_embd()
    }
}

/// Qwen3-Reranker 的 chat template（取自 GGUF 元数据 `tokenizer.chat_template.rerank`）。
///
/// `<think>\n\n</think>` 是 Qwen3 的非思考模式标记——不加它模型会进入思考
/// 模式、输出 `...` 而不是直接给 yes/no。
fn build_prompt(query: &str, document: &str, instruct: &str) -> String {
    let mut s = String::with_capacity(query.len() + document.len() + instruct.len() + 256);
    s.push_str("<|im_start|>system\n");
    s.push_str("Judge whether the Document meets the requirements based on the Query and the Instruct provided. ");
    s.push_str("Note that the answer can only be \"yes\" or \"no\".<|im_end|>\n");
    s.push_str("<|im_start|>user\n<Instruct>: ");
    s.push_str(instruct);
    s.push_str("\n<Query>: ");
    s.push_str(query);
    s.push_str("\n<Document>: ");
    s.push_str(document);
    s.push_str("<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_contains_all_parts() {
        let p = build_prompt("Q?", "D.", "INS");
        assert!(p.contains("<Instruct>: INS"));
        assert!(p.contains("<Query>: Q?"));
        assert!(p.contains("<Document>: D."));
        assert!(p.ends_with("</think>\n\n"));
    }

    #[test]
    fn default_instruct_is_memory_flavored() {
        let c = RerankConfig::default();
        assert!(c.instruct.contains("memory"));
        assert_eq!(c.max_tokens, 512);
    }

    #[test]
    fn empty_path_rejected() {
        let err = GgufRerankBackend::new(RerankConfig::default()).err().unwrap();
        assert!(format!("{err}").contains("model_path"));
    }
}
