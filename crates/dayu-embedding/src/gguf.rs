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
//! 复用 context 需要线程局部池，第一版不做（`docs/35` §5.2.4 的同类判断）。
//!
//! # ColBERT 投影
//!
//! bge-m3 的 GGUF **不包含** `colbert_linear` 投影层（它在 `BAAI/bge-m3`
//! 仓库的 `colbert_linear.pt` 里）。本后端支持两种模式：
//!
//! | 配置 | `token_dim` | 说明 |
//! |:--|--:|:--|
//! | `colbert_dir` 有值 | 1024 | bge-m3 的 ColBERT 输出（`docs/35` §10 待定项） |
//! | `colbert_dir` 为 `None` | `n_embd` | 直接用 hidden state（Qwen3 等无投影层的模型） |
//!
//! 两种模式都强制 L2 归一化，满足 `maxsim_norm` 的 `[0, 1]` 假设
//! （`docs/35` §5.2.3 要点 7）。

use crate::colbert::ColbertLinear;
use async_trait::async_trait;
use dayu_domain::error::EmbeddingError;
use dayu_domain::multivec::MultiVector;
use dayu_domain::traits::{EmbeddingBackend, MultiVectorBackend};
use dayu_domain::GpuLayers;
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
pub(crate) fn global_backend() -> Result<&'static LlamaBackend, EmbeddingError> {
    static CELL: OnceLock<Result<&'static LlamaBackend, String>> = OnceLock::new();
    let cell = CELL.get_or_init(|| {
        // 关掉 llama.cpp 的 stderr 日志
        //
        // 默认每次 decode 都打印每个输入张量的形状（`llama_graph_n_input_tensors:`），
        // 一次长文本编码能刷几千行——评测里 30 题写出了 272 MB 的 serve.log。
        // 这个日志对调试模型加载有用，但加载完成后再刷就没意义了。
        // 需要时用 `DAYU_GGUF_VERBOSE=1` 打开。
        if std::env::var("DAYU_GGUF_VERBOSE").is_err() {
            llama_cpp_2::send_logs_to_tracing(llama_cpp_2::LogOptions::default().with_logs_enabled(false));
        }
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

/// 单批最多多少 token
///
/// llama.cpp 的 `n_ctx` 是硬上限，超过直接 decode 失败。
/// 4096 是安全值：bge-m3 原生支持 8192，留一半余量给
/// 「单条超长文本」和「特殊 token」。
///
/// 为什么需要分块：`archive_batch` 一次灌 500 轮，句子总数可达
/// 2500 条。不分块的话 `n_ctx` 要开到 50000+，直接爆。
/// 单次 `encode` 的 token 上限（默认值）
///
/// 4096 会触发 `llama_encode` 返回 -2：`n_ubatch` 抬到 4096 后
/// ggml 的内部缓冲按 `n_ubatch × n_embd` 分配，4096×1024×4B = 16 MB，
/// 多序列时再乘，超出默认计算缓冲。
///
/// 1024 是 CPU 实测稳定值：单条 516 token 的文本仍在同一块内。
/// CUDA 下计算缓冲按 `n_ubatch × n_embd × n_layer` 走显存，降到 512
/// 才能和 16 条序列一起塞进 8 GB。
///
/// 这是 `GgufConfig::batch_tokens` 的默认值，运行时可覆盖。
const DEFAULT_BATCH_TOKENS: usize = 512;

/// `n_ubatch` 上限
///
/// 实测：1024 稳定，2048 会让 `llama_encode` 返回 -2（unknown）。
/// llama.cpp 对 `n_ubatch × n_seq_max` 的总量有内部约束，
/// 而 `n_seq_max` 随批次大小变化，所以 1024 是安全上界。
const MAX_UBATCH: usize = 1024;

/// 根据配置判定某个架构该走 `encode` 还是 `decode`
///
/// 抽成纯函数是为了可测：这段逻辑错一次就是无日志段错误。
///
/// - `mode = "encode"` → 无条件 true
/// - `mode = "decode"` → 无条件 false
/// - `mode = "auto"` 或空 → 查 `whitelist`
/// - 其他值 → 按 `auto` 处理（调用方负责告警）
pub fn should_encode(mode: &str, arch: &str, whitelist: &[String]) -> bool {
    match mode {
        "encode" => true,
        "decode" => false,
        _ => whitelist.iter().any(|a| a == arch),
    }
}

/// 单批最多的序列数
///
/// 限制它的原因是 **KV cache 大小**：`n_ctx × n_layer × 2 × n_embd × 4B`。
/// 若允许 1024 条短序列同批，`n_ctx` 需要 `1024 + 1024×8` ≈ 9K，
/// KV cache 约 1.8 GB——远超模型本身。
///
/// 64 条 × 1024 token 上限时，`n_ctx ≈ 1600`，KV cache ≈ 300 MB，可接受。
///
/// CUDA 后端下 64 条同批会让计算缓冲超出 8 GB 显卡（`llama_encode` 返回
/// -2 = `GGML_STATUS_ALLOC_FAILED`）。改用 16 条：单批 token 上限不变，
/// 只是切得更细，CPU/GPU 的吞吐差异在 5% 以内（`gguf_short_bench` 实测）。
const DEFAULT_BATCH_SEQS: usize = 16;

/// `auto` 模式下走 `encode` 的默认架构白名单
///
/// 与 `Config::default()` 里的一致；`dayu-core` 会把配置值覆盖进来，
/// 这里保证单独使用 `GgufConfig::default()` 时行为也正确。
pub const DEFAULT_ENCODE_ARCHS: &[&str] = &[
    "bert",
    "nomic-bert",
    "nomic-bert-moe",
    "jina-bert-v2",
    "xlm-roberta",
    "distilbert",
    "eurobert",
    "eurobert2",
    "t5encoder",
];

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
    /// 为什么截断：`docs/35` §5.1 的存储预算按 32 token 算。
    /// 截断取**前 N 个**（不是随机采样）——前 N 个包含标题、首句、
    /// 主谓宾，是信息密度最高的部分。
    pub max_tokens: usize,
    /// 单批 token 总预算
    ///
    /// `chunk_indices` 按「token 总数 ≤ 本值 且 序列数 ≤ batch_seqs」切块。
    /// 默认 512 与 `batch_seqs=16`、`max_tokens=32` 互洽（512/32=16）。
    pub batch_tokens: usize,
    /// 单批最多的序列数
    pub batch_seqs: usize,
    /// 调用方式：`auto` / `encode` / `decode`（见 `Config::embedding_gguf_call_mode`）
    pub call_mode: String,
    /// `auto` 模式下走 `encode` 的架构白名单
    pub encode_archs: Vec<String>,
    /// 卸载到 GPU 的层数
    ///
    /// `None` → 按编译特性自动：`gguf-cuda` 全部卸载（999），否则 0（纯 CPU）。
    ///
    /// 为什么小模型应全部卸载：bge-m3 是 24 层 / 1.1 GB，8 GB 显存装得下，
    /// PCIe 传输成本高于混合计算的收益。实测 857 条短句：0 层 8.39 s、
    /// 8 层 6.94 s、16 层 5.21 s、24 层 3.55 s、999 层 3.33 s（单调递减）。
    ///
    /// 留部分层在 CPU 只在显存装不下时才有意义（7B/13B 模型）。
    pub n_gpu_layers: GpuLayers,
}

impl Default for GgufConfig {
    fn default() -> Self {
        Self {
            model_path: PathBuf::new(),
            colbert_dir: None,
            n_threads: 0,
            n_ctx: 0,
            max_tokens: 32,
            batch_tokens: DEFAULT_BATCH_TOKENS,
            batch_seqs: DEFAULT_BATCH_SEQS,
            call_mode: "auto".into(),
            encode_archs: DEFAULT_ENCODE_ARCHS.iter().map(|s| (*s).to_string()).collect(),
            n_gpu_layers: GpuLayers::Auto,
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
    /// 走 `llama_encode` 还是 `llama_decode`
    ///
    /// # 为什么必须区分
    ///
    /// 两条路径在 llama.cpp 里构建的是不同的图：
    /// - `encode` 传 `LLM_GRAPH_TYPE_ENCODER` 并强制 `causal_attn = false`，
    ///   只有 BERT/T5 系模型实现了这张图；
    /// - `decode` 走自回归解码图，Qwen3/Llama/Gemma 这些 decoder-only 模型只能走它。
    ///
    /// 用错会段错误，不是返回错误码：Qwen3 走 `encode` 时
    /// `process_ubatch` 拿不到合法图，随后在 `sched_reserve` 里解引用空指针。
    ///
    /// 判据不能用 `llama_model_has_encoder()`——它只认 T5/T5ENCODER/EAGLE3/DFLASH，
    /// 连 BERT 都不在内（而 BERT 恰恰是必须走 encode 的）。这里按
    /// `general.architecture` 字符串做白名单。
    use_encode: bool,
    /// 编码串行锁
    ///
    /// # 为什么必须串行
    ///
    /// llama.cpp 的 `encode` 是 CPU 密集的，且内部有自己的线程池。
    /// 4 个 HTTP worker 并发调编码时，每个 context 都拉起 `n_threads` 个线程，
    /// 总线程数 = 4 × n_threads，在 4 核机器上互相抢核。
    ///
    /// 实测：4 并发下单个 `archive_batch` 的 `chunk_ms` 从 12 秒涨到 75 秒。
    ///
    /// 串行化后总吞吐不变（CPU 是瓶颈），但每个请求的延迟可预测，
    /// 且避免了 llama.cpp 在多 context 并发时的 `foreign exception` 崩溃。
    encode_lock: std::sync::Mutex<()>,
}

// SAFETY: `LlamaModel` 加载后权重只读，`llama.cpp` 保证多线程并发
// `llama_decode` 时模型状态不被修改（每个 context 有独立 KV cache）。
// `LlamaBackend` 是零大小的全局句柄，无内部可变状态。
unsafe impl Send for GgufInner {}
unsafe impl Sync for GgufInner {}

/// 模型加载参数。
///
/// # `n_gpu_layers` 是**模型级**的，不是全局开关
///
/// 每个 `LlamaModel::load_from_file` 都要单独传一份。嵌入模型（bge-m3）与
/// 重排模型（Qwen3-Reranker）是两个独立加载的模型，**必须分别调用本函数**——
/// 只改一处不会让另一处也上 GPU。
///
/// 它只控制**权重**放哪；KV cache 的卸载由 `LlamaContextParams` 的
/// `offload_kqv` 控制（默认 `true`）。
///
/// # 取值优先级
///
/// `DAYU_N_GPU_LAYERS` 环境变量 > 编译 feature 默认值：
///
/// | 编译 feature | 默认层数 | 含义 |
/// |:--|--:|:--|
/// | `gguf-cuda` | 999 | 尽可能多卸载，显存不够时 llama.cpp 自动减 |
/// | `gguf` | 0 | 纯 CPU |
///
/// 设 `DAYU_N_GPU_LAYERS=0` 可在 cuda 构建上临时退回 CPU（对比用）。
/// 构造 `LlamaModelParams`，按 `n_gpu_layers` 决定卸载层数
///
/// `GpuLayers::Auto` → 按编译特性：`gguf-cuda` 全部卸载，否则 0。
///
/// 为什么自动模式用 999 而不是 `u32::MAX`：llama.cpp 会把 999 夹到模型
/// 实际层数，而 `u32::MAX` 在某些版本的层数循环里会溢出。
///
/// 为什么不是环境变量：三个用途（embedding / rerank / judge）要能独立配置，
/// 环境变量是进程级的，无法区分。
pub fn model_params(n_gpu_layers: GpuLayers) -> LlamaModelParams {
    let n = match n_gpu_layers {
        GpuLayers::Auto => {
            if cfg!(feature = "gguf-cuda") {
                999
            } else {
                0
            }
        }
        GpuLayers::Count(n) => n,
    };
    LlamaModelParams::default().with_n_gpu_layers(n)
}

impl GgufInner {
    fn load(config: GgufConfig) -> Result<Self, EmbeddingError> {
        // 这里必须带路径。`ModelNotLoaded` 是不带信息的单元变体，用户看到
        // 「模型未加载」完全不知道是配置写错还是文件没放对地方。
        if !config.model_path.is_file() {
            return Err(EmbeddingError::InferenceFailed(format!(
                "模型文件不存在：{}\n  请把 GGUF 文件放到该路径，或修改配置项 embedding_gguf_path",
                config.model_path.display()
            )));
        }

        let backend = global_backend()?;

        let model = LlamaModel::load_from_file(backend, &config.model_path, &model_params(config.n_gpu_layers))
            .map_err(|e| EmbeddingError::InferenceFailed(format!("加载 GGUF 失败：{e}")))?;

        let colbert = match &config.colbert_dir {
            Some(dir) => Some(
                ColbertLinear::load(dir)
                    .map_err(|e| EmbeddingError::InferenceFailed(format!("加载 ColBERT 权重失败：{e}")))?,
            ),
            None => None,
        };

        // 调用方式：`auto` 查白名单，`encode` / `decode` 强制。
        //
        // 名单来自 llama.cpp 的 `llm_build_*` 实现——这些架构的图
        // 只有 encoder 形态，没有自回归解码分支。Qwen3 等 decoder-only
        // 模型不在内，走 `decode`。
        let arch = model
            .meta_val_str("general.architecture")
            .unwrap_or_default();
        let use_encode = should_encode(&config.call_mode, &arch, &config.encode_archs);
        tracing::debug!(
            arch = %arch,
            mode = %config.call_mode,
            use_encode,
            "gguf 模型加载完成"
        );

        Ok(Self {
            backend,
            model,
            colbert,
            config,
            use_encode,
            encode_lock: std::sync::Mutex::new(()),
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

    /// 分词（不加 BOS / EOS）
    ///
    /// 决策模型的渲染格式由多个片段拼接而成，每个片段都加 BOS
    /// 会在序列中间插入 BOS token，slot 位置与语义全错。
    fn tokenize_raw(&self, text: &str) -> Vec<i32> {
        self.model
            .vocab()
            .tokenize(text.as_bytes(), false, false)
            .iter()
            .map(|t| t.0)
            .collect()
    }

    /// 取编码锁（中毒时不阻断：锁只保护串行性，不保护数据）
    fn lock_encode(&self) -> std::sync::MutexGuard<'_, ()> {
        self.encode_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// 按 `max_tokens` 截断
    fn truncate(&self, mut ids: Vec<i32>) -> Vec<i32> {
        if ids.len() > self.config.max_tokens {
            ids.truncate(self.config.max_tokens);
        }
        ids
    }

    /// 构造 context 参数
    ///
    /// # `n_ctx` 必须留足余量
    ///
    /// llama.cpp 的约束是 `n_seq_max × 每序列上下文 ≤ n_ctx`。
    /// 旧实现设 `n_ctx = batch_tokens + 64`，当 batch 装满（1024 token）
    /// 且序列数多（32 条 × 32 token）时，每序列只剩 34 token，
    /// 加上 BOS 就溢出——`llama_encode` 返回 -2（unknown）。
    ///
    /// 改成 `batch_tokens + n_seq × 8`：每条序列留 8 token 余量
    /// （BOS + 分词边界误差），仍远小于总预算。
    /// # `n_ctx` 必须大于 `n_batch`
    ///
    /// llama.cpp 在 `n_batch > n_ctx` 时**不报错**：它把 KV cache 压到内部
    /// 最小值（实测 256），随后 `llama_encode` 写入 704 个 token 就越界，
    /// 表现为无任何日志的 `STATUS_ACCESS_VIOLATION`（0xC0000005）。
    /// 所以这里必须给一个 ≥ `n_batch` 的下限。
    fn ctx_params(
        &self,
        total_tokens: usize,
        n_seq: usize,
        max_seq_len: usize,
        pooling: LlamaPoolingType,
    ) -> LlamaContextParams {
        // `n_ctx` 要同时满足两件事：
        //  1. 容得下整批 token（`total_tokens` 加每序列的 8 token 余量）
        //  2. 容得下「最长单序列 × 序列数」——`chunk_indices` 允许超限单条
        //     独占一块，此时若只按 `total_tokens` 算，每序列槽位会小于
        //     该条长度，`decode` 返回 `NoKvCacheSlot`。
        let by_batch = total_tokens + n_seq * 8 + 64;
        let by_longest = max_seq_len * n_seq + 64;
        let computed = if self.config.n_ctx > 0 {
            self.config.n_ctx as usize
        } else {
            by_batch.max(by_longest)
        };
        // 再兜一个 `MAX_UBATCH` 下限：`n_ctx < n_batch` 时 llama.cpp 不报错，
        // 而是把 KV cache 压到内部最小值（实测 256），随后写入越界——
        // 表现为无任何日志的 `STATUS_ACCESS_VIOLATION`。
        let n_ctx = computed.max(MAX_UBATCH) as u32;
        if std::env::var("DAYU_GGUF_DEBUG").is_ok() {
            eprintln!(
                "[ctx] total_tokens={total_tokens} n_seq={n_seq} max_seq_len={max_seq_len} \
                 by_batch={by_batch} by_longest={by_longest} n_ctx={n_ctx}"
            );
        }
        let params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(n_ctx))
            .with_n_seq_max(n_seq as u32)
            // `n_batch`/`n_ubatch` 必须容得下「最长的单块」：`chunk_indices`
            // 会把超限的单条独占成一块，所以按 `MAX_UBATCH` 给足，
            // 否则撞 `GGML_ASSERT(n_tokens_all <= cparams.n_batch)`。
            .with_n_batch(MAX_UBATCH as u32)
            .with_n_ubatch(MAX_UBATCH as u32)
            .with_embeddings(true)
            .with_pooling_type(pooling);
        match self.config.n_threads {
            0 => params,
            n => params.with_n_threads(n),
        }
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
        tokio::task::spawn_blocking(move || {
            let _guard = inner.lock_encode();
            encode_single(&inner, &owned)
        })
        .await
        .map_err(|e| EmbeddingError::InferenceFailed(format!("spawn_blocking：{e}")))?
    }

    fn dimension(&self) -> usize {
        self.inner.model.n_embd() as usize
    }
}

/// 按 token 预算与序列数上限把索引切成若干块，保持原顺序
///
/// 返回每组的下标。单条就超限的独占一块，让它自己报错。
fn chunk_indices(tokenized: &[Vec<i32>], limit: usize, max_seqs: usize) -> Vec<Vec<usize>> {
    let mut chunks: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut cur_tokens = 0usize;
    for (i, ids) in tokenized.iter().enumerate() {
        let full = cur_tokens + ids.len() > limit || cur.len() >= max_seqs;
        if !cur.is_empty() && full {
            chunks.push(std::mem::take(&mut cur));
            cur_tokens = 0;
        }
        cur.push(i);
        cur_tokens += ids.len();
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

/// 同步批量编码（Cls pooling）
///
/// **一个 context 循环复用**：`new_context` 要分配 KV cache
/// （`n_ctx × n_layer × 2 × n_embd × 4B`，约 300 MB），实测单次 80ms。
/// 70 块 × 80ms = 5.6 秒的纯开销，占总耗时的大头。
///
/// 复用方式：每块 encode 前 `clear_kv_cache()`。
fn encode_single(inner: &GgufInner, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    // 单条超长句必须截断：`chunk_indices` 会把超限的单条独占成一块，
    // 而 `n_ubatch` 上限是 `MAX_UBATCH`，不截断就会撞上
    // `GGML_ASSERT(cparams.n_ubatch >= n_tokens)`。
    let tokenized: Vec<Vec<i32>> = texts
        .iter()
        .map(|t| {
            let mut ids = inner.tokenize(t);
            ids.truncate(MAX_UBATCH);
            ids
        })
        .collect();
    let mut out: Vec<Vec<f32>> = vec![Vec::new(); texts.len()];

    let max_seq_len = tokenized.iter().map(|t| t.len()).max().unwrap_or(0);
    let params = inner.ctx_params(
        inner.config.batch_tokens.min(MAX_UBATCH),
        inner.config.batch_seqs,
        max_seq_len,
        // Qwen3-Embedding 只有 last-token 输出，没有 `cls` tensor；
        // bge-m3 两者都有。用 `Cls` 去读不存在的 tensor 会直接段错误。
        // 统一走 `Last`：bge-m3 的 last-token 语义也正确（句子末位
        // 通常汇聚了全句信息），而 Qwen3 只能这么用。
        LlamaPoolingType::Last,
    );
    let mut ctx = inner
        .model
        .new_context(inner.backend, params)
        .map_err(|e| EmbeddingError::InferenceFailed(format!("new_context：{e}")))?;

    let bt = inner.config.batch_tokens.min(MAX_UBATCH);
    let chunks = chunk_indices(&tokenized, bt, inner.config.batch_seqs);
    for chunk in chunks {
        let batch_tokens: usize = chunk.iter().map(|&i| tokenized[i].len()).sum();
        if batch_tokens == 0 {
            continue;
        }
        ctx.clear_kv_cache();

        let mut batch = LlamaBatch::new(batch_tokens, chunk.len() as i32);
        for (seq, &i) in chunk.iter().enumerate() {
            // `LlamaBatch::add` 的 position 是**该 token 在所属序列里的位置**，
            // 不是批内绝对下标。早先把 `pos` 提到循环外跨序列累加，
            // 16 条 32-token 的句子最后一条落在 pos=480..512，而
            // `n_ctx / n_seq_max` 只有 128，写 KV cache 直接越界——
            // STATUS_ACCESS_VIOLATION，无任何日志。
            let mut pos = 0i32;
            for &id in &tokenized[i] {
                batch
                    .add(LlamaToken(id), pos, &[seq as i32], false)
                    .map_err(|e| EmbeddingError::InferenceFailed(format!("batch.add：{e}")))?;
                pos += 1;
            }
        }
        // encoder-only 模型（BERT/T5 系）必须走 `encode`：`decode` 会静默降级
        // （llama.cpp 打印 "cannot decode batches with this context"）并返回错误向量。
        // decoder-only 模型（Qwen3/Llama 等）必须走 `decode`：`encode` 的
        // `LLM_GRAPH_TYPE_ENCODER` 图它们根本没实现，直接段错误。
        if inner.use_encode {
            ctx.encode(&mut batch)
                .map_err(|e| EmbeddingError::InferenceFailed(format!("encode：{e}")))?;
        } else {
            ctx.decode(&mut batch)
                .map_err(|e| EmbeddingError::InferenceFailed(format!("decode：{e}")))?;
        }

        for (seq, &i) in chunk.iter().enumerate() {
            let v = ctx
                .embeddings_seq_ith(seq as i32)
                .map_err(|e| EmbeddingError::InferenceFailed(format!("embeddings_seq_ith：{e}")))?;
            let mut v = v.to_vec();
            l2_normalize(&mut v);
            out[i] = v;
        }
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
        tokio::task::spawn_blocking(move || {
            let _guard = inner.lock_encode();
            encode_multi(&inner, &owned)
        })
        .await
        .map_err(|e| EmbeddingError::InferenceFailed(format!("spawn_blocking：{e}")))?
    }

    fn token_dim(&self) -> usize {
        self.token_dim
    }
}

/// 同步批量编码（None pooling）
///
/// 与 `encode_single` 同理：**一个 context 循环复用**。
fn encode_multi(inner: &GgufInner, texts: &[String]) -> Result<Vec<MultiVector>, EmbeddingError> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    // 截断后再统计，避免 n_ctx 被超长输入撑爆
    let tokenized: Vec<Vec<i32>> = texts
        .iter()
        .map(|t| inner.truncate(inner.tokenize(t)))
        .collect();

    let token_dim = inner
        .colbert
        .as_ref()
        .map_or_else(|| inner.model.n_embd() as usize, |c| c.dim_out());
    let mut out: Vec<MultiVector> = vec![
        MultiVector {
            data: Vec::new(),
            dim: token_dim,
            content_fingerprint: 0,
        };
        texts.len()
    ];

    let max_seq_len = tokenized.iter().map(|t| t.len()).max().unwrap_or(0);
    let params = inner.ctx_params(
        inner.config.batch_tokens.min(MAX_UBATCH),
        inner.config.batch_seqs,
        max_seq_len,
        LlamaPoolingType::None,
    );
    let mut ctx = inner
        .model
        .new_context(inner.backend, params)
        .map_err(|e| EmbeddingError::InferenceFailed(format!("new_context：{e}")))?;

    let bt = inner.config.batch_tokens.min(MAX_UBATCH);
    for chunk in chunk_indices(&tokenized, bt, inner.config.batch_seqs) {
        let batch_tokens: usize = chunk.iter().map(|&i| tokenized[i].len()).sum();
        if batch_tokens == 0 {
            continue;
        }
        ctx.clear_kv_cache();

        let mut batch = LlamaBatch::new(batch_tokens, chunk.len() as i32);
        for (seq, &i) in chunk.iter().enumerate() {
            // 同 `encode_single`：position 是序列内位置，不是批内绝对下标。
            // 绝对下标由下面 `starts` 单独算，两者不能共用一个变量。
            let mut pos = 0i32;
            for &id in &tokenized[i] {
                batch
                    .add(LlamaToken(id), pos, &[seq as i32], true)
                    .map_err(|e| EmbeddingError::InferenceFailed(format!("batch.add：{e}")))?;
                pos += 1;
            }
        }
        // encoder-only 走 `encode`，decoder-only 走 `decode`（见 `GgufInner::use_encode`）。
        if inner.use_encode {
            ctx.encode(&mut batch)
                .map_err(|e| EmbeddingError::InferenceFailed(format!("encode：{e}")))?;
        } else {
            ctx.decode(&mut batch)
                .map_err(|e| EmbeddingError::InferenceFailed(format!("decode：{e}")))?;
        }

        // 每个 seq 的 token 在 batch 里的绝对位置
        let mut starts = Vec::with_capacity(chunk.len());
        let mut p = 0i32;
        for &i in &chunk {
            starts.push(p);
            p += tokenized[i].len() as i32;
        }

        for (seq, &i) in chunk.iter().enumerate() {
            let ids = &tokenized[i];
            let start = starts[seq];
            let mut tokens: Vec<Vec<f32>> = Vec::with_capacity(ids.len());
            for k in 0..ids.len() {
                let abs = start + k as i32;
                let h = ctx.embeddings_ith(abs).map_err(|e| {
                    EmbeddingError::InferenceFailed(format!("embeddings_ith({abs})：{e}"))
                })?;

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
                // 必须归一化，否则 dot != cosine（docs/35 §5.2.3 要点 7）
                l2_normalize(&mut v);
                tokens.push(v);
            }

            // 全部是特殊 token（如空串）→ 空多向量，调用方回退单通道
            out[i] = MultiVector::from_tokens(&tokens, 0).unwrap_or(MultiVector {
                data: Vec::new(),
                dim: token_dim,
                content_fingerprint: 0,
            });
        }
    }
    Ok(out)
}

// ============================================================
// slot logits 打分器（决策模型后端用）
// ============================================================

/// slot 打分请求
///
/// 一次解码里要读哪些位置的 logits、每个位置读哪些 token 的分数。
/// 语义对应 `jev_score.cpp` 的 `{"ids", "slots", "rows"}`。
#[derive(Debug, Clone, Copy)]
pub struct SlotScoreRequest<'a> {
    /// 完整 token 序列（state + question + options + readout 拼起来）
    pub ids: &'a [i32],
    /// 需要读取 logits 的绝对位置（0-based，必须 < `ids.len()`）
    ///
    /// 只在这些位置请求 logits——`llama.cpp` 默认不输出全序列 logits，
    /// 全开会让 `n_vocab × n_tokens` 的 f32 缓冲撑爆内存。
    pub slots: &'a [usize],
    /// 每个 slot 要读的 token id（如 `[" yes", " no"]` 的 id）
    pub rows: &'a [u32],
}

/// slot logits 打分结果
#[derive(Debug, Clone, PartialEq)]
pub struct SlotScores {
    /// `scores[slot][row]`：第 `slot` 个位置、第 `row` 个 token 的 logit
    pub scores: Vec<Vec<f32>>,
    /// 全部数值是否有限（NaN / Inf 说明模型或输入有问题）
    pub finite: bool,
}

/// GGUF slot logits 打分器
///
/// 与 [`GgufEmbeddingBackend`] / [`GgufMultiVectorBackend`] 共享同一份模型权重，
/// 但走 **`decode`** 而不是 `encode`——logits 是因果 LM 的输出，
/// `encode`（embedding-only 模式）不产生它们。
///
/// # 与 `jev_score.cpp` 的差异
///
/// 参考实现在 `n_batch` 分块时要求「slots 必须在最后一块」，否则报错。
/// 本实现**逐块读完 logits 再继续**，所以 slots 可以落在任意位置。
/// 代价是每块 decode 后多一次 `get_logits_ith`，开销可忽略。
pub struct GgufLogitScorer {
    inner: Arc<GgufInner>,
}

impl GgufLogitScorer {
    /// 独立加载模型
    pub fn new(config: GgufConfig) -> Result<Self, EmbeddingError> {
        Ok(Self {
            inner: Arc::new(GgufInner::load(config)?),
        })
    }

    /// 与已有后端共享模型（避免加载两次）
    pub fn from_embedding(backend: &GgufEmbeddingBackend) -> Self {
        Self {
            inner: Arc::clone(&backend.inner),
        }
    }

    /// 分词（与嵌入后端同一套 tokenizer）
    ///
    /// `add_special = true`：会加 BOS。适合整句嵌入，
    /// **不适合**决策模型的片段拼接——每个片段都加 BOS 会让序列错位。
    #[must_use]
    pub fn tokenize(&self, text: &str) -> Vec<i32> {
        self.inner.tokenize(text)
    }

    /// 分词（不加特殊 token）
    ///
    /// 决策模型（Jev-Style）需要把渲染格式拆成多个片段分别编码再拼接，
    /// 与参考实现（HF `tokenizers` 的 `add_special_tokens=False`）一致。
    #[must_use]
    pub fn tokenize_raw(&self, text: &str) -> Vec<i32> {
        self.inner.tokenize_raw(text)
    }

    /// 词表大小
    #[must_use]
    pub fn n_vocab(&self) -> usize {
        self.inner.model.n_vocab() as usize
    }

    /// 读 slot logits
    ///
    /// # 为什么走 `spawn_blocking`
    ///
    /// 同 `encode`：`llama_decode` 是 CPU 密集的同步调用，
    /// 直接在 async 上下文里跑会占死 tokio worker。
    ///
    /// # 参数校验
    ///
    /// `ids` 为空、`slots` 越界、`rows` 超出词表，都返回
    /// [`EmbeddingError::InferenceFailed`]——这些是调用方的编程错误，
    /// 不是模型问题，但不应该 panic（上层要能把失败转成降级）。
    pub async fn score_slots(&self, request: SlotScoreRequest<'_>) -> Result<SlotScores, EmbeddingError> {
        validate_request(&self.inner, request)?;

        let inner = Arc::clone(&self.inner);
        let ids = request.ids.to_vec();
        let slots = request.slots.to_vec();
        let rows = request.rows.to_vec();
        tokio::task::spawn_blocking(move || {
            let _guard = inner.lock_encode();
            score_slots_sync(&inner, &ids, &slots, &rows)
        })
        .await
        .map_err(|e| EmbeddingError::InferenceFailed(format!("spawn_blocking：{e}")))?
    }

    /// 同步版本（调用方已在线程池里）
    ///
    /// 给「一次 `spawn_blocking` 里要同时做分词、渲染、解码」的调用方用。
    /// 在 `spawn_blocking` 内部再调异步 `score_slots` 需要嵌套 runtime，
    /// 既慢又容易死锁；直接暴露同步版本更干净。
    ///
    /// # 参数校验
    ///
    /// 与 [`Self::score_slots`] 完全一致。
    pub fn score_slots_blocking(&self, request: SlotScoreRequest<'_>) -> Result<SlotScores, EmbeddingError> {
        validate_request(&self.inner, request)?;
        let _guard = self.inner.lock_encode();
        score_slots_sync(&self.inner, request.ids, request.slots, request.rows)
    }
}

/// 参数校验（两个入口共用）
fn validate_request(inner: &GgufInner, request: SlotScoreRequest<'_>) -> Result<(), EmbeddingError> {
    if request.ids.is_empty() {
        return Err(EmbeddingError::InferenceFailed("slot 打分：ids 为空".into()));
    }
    if request.slots.is_empty() {
        return Err(EmbeddingError::InferenceFailed("slot 打分：slots 为空".into()));
    }
    let n_vocab = inner.model.n_vocab() as usize;
    if let Some(&bad) = request.rows.iter().find(|&&r| r as usize >= n_vocab) {
        return Err(EmbeddingError::InferenceFailed(format!(
            "slot 打分：row token {bad} 超出词表大小 {n_vocab}"
        )));
    }
    if let Some(&bad) = request.slots.iter().find(|&&s| s >= request.ids.len()) {
        return Err(EmbeddingError::InferenceFailed(format!(
            "slot 打分：slot 位置 {bad} 超出序列长度 {}",
            request.ids.len()
        )));
    }
    Ok(())
}

/// 同步 slot 打分（分块 decode，逐块读 logits）
fn score_slots_sync(
    inner: &GgufInner,
    ids: &[i32],
    slots: &[usize],
    rows: &[u32],
) -> Result<SlotScores, EmbeddingError> {
    // `n_ctx` 必须覆盖**完整序列**（跨块共享 KV cache），不是单块长度
    let n_ctx = if inner.config.n_ctx > 0 {
        inner.config.n_ctx
    } else {
        u32::try_from(ids.len())
            .map_err(|_| EmbeddingError::InferenceFailed("序列长度超出 u32".into()))?
            .max(512)
    };

    let params = LlamaContextParams::default()
        .with_n_ctx(NonZeroU32::new(n_ctx))
        .with_n_seq_max(1)
        .with_n_batch(MAX_UBATCH as u32)
        .with_n_ubatch(MAX_UBATCH as u32)
        // 因果 LM 模式：不取 embedding，只取 logits
        .with_embeddings(false);
    let params = match inner.config.n_threads {
        0 => params,
        n => params.with_n_threads(n),
    };

    let mut ctx = inner
        .model
        .new_context(inner.backend, params)
        .map_err(|e| EmbeddingError::InferenceFailed(format!("new_context：{e}")))?;

    let mut scores: Vec<Vec<f32>> = vec![vec![f32::NAN; rows.len()]; slots.len()];
    let mut finite = true;

    for (chunk_idx, chunk) in ids.chunks(MAX_UBATCH).enumerate() {
        let base = chunk_idx * MAX_UBATCH;

        // 本块内需要读 logits 的 slot（局部下标 → 全局下标）
        let wanted: Vec<(usize, usize)> = slots
            .iter()
            .enumerate()
            .filter(|&(_, &abs)| abs >= base && abs < base + chunk.len())
            .map(|(gi, &abs)| (gi, abs - base))
            .collect();

        let mut batch = LlamaBatch::new(chunk.len(), 1);
        for (local, &id) in chunk.iter().enumerate() {
            let want_logits = wanted.iter().any(|&(_, l)| l == local);
            batch
                .add(LlamaToken(id), (base + local) as i32, &[0], want_logits)
                .map_err(|e| EmbeddingError::InferenceFailed(format!("batch.add：{e}")))?;
        }

        ctx.decode(&mut batch)
            .map_err(|e| EmbeddingError::InferenceFailed(format!("decode：{e}")))?;

        for &(global_slot, local) in &wanted {
            let logits = ctx.get_logits_ith(local as i32);
            for (ri, &row) in rows.iter().enumerate() {
                let v = logits
                    .get(row as usize)
                    .copied()
                    .ok_or_else(|| {
                        EmbeddingError::InferenceFailed(format!(
                            "logits 长度 {} 不含 row {row}",
                            logits.len()
                        ))
                    })?;
                if !v.is_finite() {
                    finite = false;
                }
                scores[global_slot][ri] = v;
            }
        }
    }

    Ok(SlotScores { scores, finite })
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
        assert_eq!(c.call_mode, "auto");
        assert!(c.encode_archs.iter().any(|a| a == "bert"));
    }

    /// 白名单必须覆盖所有 encoder-only 架构，否则 bge-m3 类模型会走 decode
    /// 拿到垃圾向量（不报错，更难发现）。
    #[test]
    fn auto_mode_picks_encode_for_bert_family() {
        let wl: Vec<String> = DEFAULT_ENCODE_ARCHS.iter().map(|s| (*s).to_string()).collect();
        for arch in DEFAULT_ENCODE_ARCHS {
            assert!(should_encode("auto", arch, &wl), "{arch} 应该走 encode");
        }
        for arch in ["qwen3", "llama", "gemma3", "mistral"] {
            assert!(!should_encode("auto", arch, &wl), "{arch} 应该走 decode");
        }
    }

    /// 强制模式必须压过白名单：这是排查新架构的唯一手段。
    #[test]
    fn explicit_mode_overrides_whitelist() {
        let wl: Vec<String> = DEFAULT_ENCODE_ARCHS.iter().map(|s| (*s).to_string()).collect();
        assert!(should_encode("encode", "qwen3", &wl));
        assert!(!should_encode("decode", "bert", &wl));
    }

    /// 拼错模式名时按 auto 处理，而不是当成 decode——
    /// 默认走白名单至少能让 BERT 系模型正常工作。
    #[test]
    fn unknown_mode_falls_back_to_auto() {
        let wl: Vec<String> = DEFAULT_ENCODE_ARCHS.iter().map(|s| (*s).to_string()).collect();
        assert!(should_encode("encdoe", "bert", &wl));
        assert!(!should_encode("encdoe", "qwen3", &wl));
        assert!(should_encode("", "bert", &wl));
    }

    #[test]
    fn missing_model_file_reports_path() {
        let cfg = GgufConfig {
            model_path: PathBuf::from("/nonexistent/model.gguf"),
            ..Default::default()
        };
        match GgufInner::load(cfg) {
            Err(EmbeddingError::InferenceFailed(msg)) => {
                assert!(
                    msg.contains("/nonexistent/model.gguf"),
                    "错误信息里必须带路径，否则用户不知道去哪找：{msg}"
                );
            }
            other => panic!("期望 InferenceFailed，实际 {:?}", other.map(|_| "Ok")),
        }
    }
}
