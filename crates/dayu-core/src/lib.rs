//! dayu-core: 门面 crate，组装所有模块
//!
//! DayuCore 是系统唯一入口，负责：
//! - 组装 StorageBackend + JudgeBackend + EmbeddingBackend + Config + LossModel
//! - 暴露 recall / judge_turn / archive_turn / correct_memory / get_stats

pub mod correction;
pub mod reembed;
pub mod split;

mod merge;
pub mod store;

use dayu_domain::error::*;
use dayu_domain::multivec::{MultiVector, content_fingerprint};
use dayu_domain::traits::*;
use dayu_domain::types::*;
use dayu_flow::engine::FlowEngine;
use dayu_lexical::LexicalStore;
use dayu_flow::loss::{LossModel, PipeWeightLossModel};
use dayu_flow::settle::SettleEngine;
use dayu_judge::JudgeEngine;
use std::sync::Arc;
use tracing::Instrument;

/// 归档扫描结果
#[derive(Clone, Debug, Default)]
pub struct ArchiveReport {
    /// 本次新归档的球数
    pub archived: usize,
    /// 本次被唤醒的球数（由 recall 触发，手动唤醒时也计）
    pub woken: usize,
    /// 本次新归档的管道数（条目 43）
    pub archived_pipes: usize,
}

/// 核心统计
#[derive(Clone, Debug, Default)]
pub struct CoreStats {
    /// 活跃球数
    pub active_balls: usize,
    /// 归档球数
    pub archived_balls: usize,
    /// 嵌入维度（由后端实际输出决定）
    pub embedding_dim: usize,
}

/// 单轮回忆的统计快照
///
/// 只记录"决策结果"，不记录中间过程；中间过程交给 `debug` 级日志。
#[derive(Clone, Debug, Default)]
pub struct RecallStats {
    /// 起始球数量
    pub start_count: usize,
    /// 被点亮的球数量
    pub lit_count: usize,
    /// 拿到路径强化的球数量
    pub strengthened_count: usize,
    /// 拿到最低强化值的印象球数量
    pub impression_count: usize,
    /// 生成的注入块数量
    pub block_count: usize,
    /// 注入的总 token 数
    pub token_count: usize,
    /// 记账"被挡一次"的管道数量
    pub blocked_pipe_count: usize,
    /// 本轮耗时（毫秒）
    pub elapsed_ms: u64,
}

/// 一轮结束的结果（条目 91）
#[derive(Clone, Debug)]
pub struct ArchiveTurnOutcome {
    /// 本轮内容写入的球（可能是新建的，也可能是被吸收的已有球）
    pub ball_id: BallId,
    /// 因语义矛盾被标记 `contested` 的球
    pub contested: Vec<BallId>,
}

/// 回忆输出：注入块 + 本轮统计 + 查询标识
#[derive(Clone, Debug)]
pub struct RecallOutput {
    /// 本轮查询标识，调用方可透传到后续 `judge_turn` / `archive_turn`
    pub qid: QueryId,
    /// 注入块
    pub injection_blocks: Vec<InjectionBlock>,
    /// 本轮统计
    pub stats: RecallStats,
    /// 被点亮的球（按到达顺序），供可观测层回放完整点亮路径
    ///
    /// 只报注入块的话，「为什么注入这几个球」就不可解释了——
    /// 起始球、跳数、水量、从哪条管道来，全在这里。
    pub lit_balls: Vec<dayu_domain::types::LitBall>,
}

/// 批量建球的单条输入
///
/// `chain_key` 用于把同一会话的相邻回合连成管道：相同 key 的相邻两条
/// 在 `create_turn_balls_batch` 里会自动建一条边。
pub struct NewBall<'a> {
    pub content: &'a str,
    pub embedding: &'a [f32],
    pub size: f64,
    pub source: TurnId,
    pub chain_key: Option<String>,
}

/// 球构造的唯一入口：所有创建路径（单个/批量/带来源）共用，避免字段漂移
fn build_ball(
    id: BallId,
    content: &str,
    embedding: &[f32],
    size: f64,
    source: TurnId,
    now: chrono::DateTime<chrono::Utc>,
    cfg: &CreateConfig,
) -> Ball {
    // 条目 16：初始大小由调用方给定
    //
    // - 正常建球（`create_ball`）传 `cfg.size_init_min`——所有新球一样大
    // - 批量导入（`create_turn_balls_batch` / `create_balls_batch`）传导入方指定的大小
    //
    // 不按「显著性」加权：这个念有多重不靠事前估计，靠事后演化——
    // 被反复召回的球在结算时自然变大（条目 7.4），长期不用的自然衰减（R(t)）。
    Ball {
        id,
        embedding: embedding.to_vec(),
        ball_stored_size: size.clamp(0.0, 10.0),
        ball_size_ceiling: 10.0,
        content_list: vec![Content {
            id: ContentId(0),
            text: content.to_string(),
            encoding: ContentEncoding::Raw,
            source,
            injected_count: 0,
            status: ContentStatus::Active,
            created_at: Some(now),
        }],
        content_list_max: cfg.content_list_max,
        last_watered: now,
        // 条目 16：稳定性初始值要与 `size_init_min` 联合校验，
        // 否则「保底可扩散」在第一次注水前就已经失效
        ball_stability: cfg.ball_stability_init,
        lit_count: 0,
        status: BallStatus::Active,
        domain: None,
        created_at: now,
        schema_version: 1,
        revision: 0,
    }
}

/// 大禹记忆系统门面
pub struct DayuCore {
    config: Arc<Config>,
    /// 统一时间源（流动 / 结算 / 巩固共用）
    ///
    /// 之前 `archive_sweep` 用 `chrono::Utc::now()` 硬编码，而 `SettleEngine`
    /// 支持注入时钟——同一系统里两个时间源，既无法测试「未来」，
    /// 回放时也会出现「流动用假时间、归档用真时间」的不一致。
    clock: Arc<dyn dayu_domain::traits::Clock>,
    flow_engine: FlowEngine,
    settle_engine: SettleEngine,
    judge_engine: JudgeEngine,
    judge_backend: Option<Arc<dyn JudgeBackend>>,
    embedding_backend: Arc<dyn EmbeddingBackend>,
    /// 多向量后端（`docs/35` §5.1）：`None` 时球不带多向量
    ///
    /// 与 `flow_engine` 里那份是**同一个 `Arc`**：检索侧用它算 MaxSim，
    /// 写入侧用它编码球摘要。两处必须一致，否则「写入的向量」和
    /// 「检索时的向量」来自不同模型，MaxSim 没有意义。
    multivec_backend: Option<Arc<dyn MultiVectorBackend>>,
    /// 词面索引（`docs/35` §3.5）：`None` 时不走 BM25
    ///
    /// 与 `flow_engine` 里那份是**同一个 `Arc`**：写入侧建球时 `index()`，
    /// 检索侧 `search()`。
    lexical: Option<Arc<std::sync::RwLock<LexicalStore>>>,
    /// 指标记录器（与 `flow_engine` / `settle_engine` 里那份是同一个 `Arc`）。
    ///
    /// `DayuCore` 自己也要记指标：管道创建来源（`pipe_creation_by_source`）
    /// 发生在建球/连边路径上，不在流动或结算里。不存这一份就只能靠日志
    /// 统计，而日志是分级开关的——指标必须是常态。
    metrics: Option<Arc<dyn dayu_observability::MetricsRecorder>>,
}

/// 按 `config.embedding_backend` 加载嵌入后端
///
/// 三种取值：
/// - `"http"` — OpenAI 兼容 HTTP 接口（需 `http` feature）
/// - `"onnx"` — ONNX Runtime 本地模型（需 `onnx` feature）
/// - `"test"` — 确定性哈希后端（需 `test-support` feature，仅测试）
///
/// 不做事后回退：选中的后端不可用就直接报错。
/// `config.embedding_dim` 为 `None` 时由后端自己报告维度（http 会发一次探测请求）。
pub async fn load_embedding_backend(config: &Config) -> Result<Arc<dyn EmbeddingBackend>, CoreError> {
    let kind = config
        .embedding_backend
        .trim()
        .to_ascii_lowercase();
    match kind.as_str() {
        "http" => {
            #[cfg(feature = "http")]
            {
                if config
                    .embedding_api_base
                    .is_empty()
                    || config
                        .embedding_api_model
                        .is_empty()
                {
                    return Err(CoreError::Config("http 后端需要 embedding_api_base 与 embedding_api_model".into()));
                }
                let dim = match config.embedding_dim {
                    Some(d) => d,
                    None => dayu_embedding::HttpBackend::probe_dimension(
                        &config.embedding_api_base,
                        &config.embedding_api_key,
                        &config.embedding_api_model,
                    )
                    .await
                    .map_err(|e| CoreError::Config(format!("HTTP 嵌入维度探测失败: {e}")))?,
                };
                let backend = dayu_embedding::HttpBackend::new(
                    &config.embedding_api_base,
                    &config.embedding_api_key,
                    &config.embedding_api_model,
                    dim,
                );
                tracing::info!(
                    dim,
                    base = %config.embedding_api_base,
                    model = %config.embedding_api_model,
                    "HTTP embedding backend loaded"
                );
                Ok(Arc::new(backend))
            }
            #[cfg(not(feature = "http"))]
            {
                Err(CoreError::Config("config 选了 http 后端，但编译时未启用 http feature".into()))
            }
        }
        "onnx" => {
            #[cfg(feature = "onnx")]
            {
                let model_path = std::path::Path::new(&config.embedding_model_path);
                let tokenizer_path = std::path::Path::new(&config.embedding_tokenizer_path);
                if model_path
                    .as_os_str()
                    .is_empty()
                    || tokenizer_path
                        .as_os_str()
                        .is_empty()
                {
                    return Err(CoreError::Config(
                        "onnx 后端需要 embedding_model_path 与 embedding_tokenizer_path".into(),
                    ));
                }
                let backend = dayu_embedding::OrtEmbeddingBackend::load(model_path, tokenizer_path, 512)
                    .map_err(|e| CoreError::Config(format!("ONNX 嵌入后端加载失败: {e}")))?;
                Ok(Arc::new(backend) as Arc<dyn EmbeddingBackend>)
            }
            #[cfg(not(feature = "onnx"))]
            {
                Err(CoreError::Config("config 选了 onnx 后端，但编译时未启用 onnx feature".into()))
            }
        }
        "gguf" => {
            #[cfg(feature = "gguf")]
            {
                if config.embedding_gguf_path.is_empty() {
                    return Err(CoreError::Config("gguf 后端需要 embedding_gguf_path".into()));
                }
                let cfg = dayu_embedding::GgufConfig {
                    model_path: std::path::PathBuf::from(&config.embedding_gguf_path),
                    colbert_dir: if config.embedding_gguf_colbert_dir.is_empty() {
                        None
                    } else {
                        Some(std::path::PathBuf::from(&config.embedding_gguf_colbert_dir))
                    },
                    n_threads: config.embedding_gguf_threads,
                    n_ctx: 0,
                    max_tokens: config.embedding_gguf_max_tokens,
                    batch_tokens: config.embedding_gguf_batch_tokens,
                    batch_seqs: config.embedding_gguf_batch_seqs,
                    call_mode: config.embedding_gguf_call_mode.clone(),
                    encode_archs: config.embedding_gguf_encode_archs.clone(),
                    n_gpu_layers: config.embedding_gpu_layers,
                };
                let backend = dayu_embedding::GgufEmbeddingBackend::new(cfg)
                    .map_err(|e| CoreError::Config(format!("GGUF 嵌入后端加载失败: {e}")))?;
                tracing::info!(
                    dim = backend.dimension(),
                    path = %config.embedding_gguf_path,
                    "GGUF embedding backend loaded"
                );
                Ok(Arc::new(backend) as Arc<dyn EmbeddingBackend>)
            }
            #[cfg(not(feature = "gguf"))]
            {
                Err(CoreError::Config("config 选了 gguf 后端，但编译时未启用 gguf feature".into()))
            }
        }
        "test" => {
            #[cfg(feature = "test-support")]
            {
                let dim = config
                    .embedding_dim
                    .unwrap_or(512);
                Ok(Arc::new(dayu_embedding::TestEmbeddingBackend::new(dim)))
            }
            #[cfg(not(feature = "test-support"))]
            {
                Err(CoreError::Config("config 选了 test 后端，但编译时未启用 test-support feature".into()))
            }
        }
        other => Err(CoreError::Config(format!("未知的 embedding_backend: `{other}`（可选 onnx / http / gguf / test）"))),
    }
}

/// 按配置加载多向量后端（`docs/35` §5）
///
/// 只有 `embedding_backend = "gguf"` 能提供逐 token 向量——HTTP/ONNX
/// 后端只返回池化后的整句向量。其他后端返回 `None`，调用方据此跳过
/// `with_multivec`，多向量通道自动关闭。
///
/// # 为什么与 `load_embedding_backend` 分开
///
/// 两者要共享**同一个** `GgufInner`（模型只加载一次）。但 `DayuCore::new`
/// 只收 `Arc<dyn EmbeddingBackend>`，拿不到具体的 `GgufEmbeddingBackend`，
/// 所以共享只能在 `dayu-serve` 侧做：先建 dense，再 `dense.multi_vector()`
/// 拿多向量。这里提供的是「独立加载」版本，供不需要共享的场景（测试、CLI）。
pub fn load_multivec_backend(config: &Config) -> Result<Option<Arc<dyn MultiVectorBackend>>, CoreError> {
    let kind = config
        .embedding_backend
        .trim()
        .to_ascii_lowercase();
    if kind != "gguf" || !config.multivec.enabled {
        return Ok(None);
    }
    #[cfg(feature = "gguf")]
    {
        if config.embedding_gguf_path.is_empty() {
            return Err(CoreError::Config("gguf 多向量需要 embedding_gguf_path".into()));
        }
        let cfg = dayu_embedding::GgufConfig {
            model_path: std::path::PathBuf::from(&config.embedding_gguf_path),
            colbert_dir: if config.embedding_gguf_colbert_dir.is_empty() {
                None
            } else {
                Some(std::path::PathBuf::from(&config.embedding_gguf_colbert_dir))
            },
            n_threads: config.embedding_gguf_threads,
            n_ctx: 0,
            max_tokens: config.embedding_gguf_max_tokens,
            batch_tokens: config.embedding_gguf_batch_tokens,
            batch_seqs: config.embedding_gguf_batch_seqs,
            call_mode: config.embedding_gguf_call_mode.clone(),
            encode_archs: config.embedding_gguf_encode_archs.clone(),
            n_gpu_layers: config.embedding_gpu_layers,
        };
        let backend = dayu_embedding::GgufMultiVectorBackend::new(cfg)
            .map_err(|e| CoreError::Config(format!("GGUF 多向量后端加载失败: {e}")))?;
        tracing::info!(token_dim = backend.token_dim(), "GGUF multi-vector backend loaded");
        Ok(Some(Arc::new(backend) as Arc<dyn MultiVectorBackend>))
    }
    #[cfg(not(feature = "gguf"))]
    {
        Err(CoreError::Config("config 选了 gguf 多向量，但编译时未启用 gguf feature".into()))
    }
}

impl DayuCore {
    /// 校验后端维度与配置期望值一致
    ///
    /// `config.embedding_dim` 为 `None` 时不校验（以模型实际维度为准）；
    /// 为 `Some(n)` 时要求后端维度必须等于 `n`。
    fn check_embedding_dim(config: &Config, backend_dim: usize) -> Result<(), CoreError> {
        match config.embedding_dim {
            Some(expected) if backend_dim != expected => Err(CoreError::Config(format!(
                "embedding dimension mismatch: backend has {backend_dim}, config expects {expected}"
            ))),
            _ => Ok(()),
        }
    }

    /// 创建 DayuCore（嵌入后端必传，不再有 mock 默认值）
    ///
    /// 使用默认 PipeWeightLossModel。
    /// 若 config.embedding_dim 为 Some(n)，校验后端维度必须等于 n。
    pub fn new(config: Arc<Config>, embedding_backend: Arc<dyn EmbeddingBackend>) -> Result<Self, CoreError> {
        Self::check_embedding_dim(&config, embedding_backend.dimension())?;
        let clock: Arc<dyn dayu_domain::traits::Clock> = Arc::new(dayu_domain::traits::SystemClock);
        let loss_model: Arc<dyn LossModel> = Arc::new(PipeWeightLossModel);
        let (flow_engine, settle_engine, metrics) =
            Self::engines(Arc::clone(&config), loss_model, Arc::clone(&clock));
        Ok(Self {
            flow_engine,
            settle_engine,
            judge_engine: JudgeEngine::with_thresholds(
                config.judge_gray_zone_lower,
                config.judge_belong_confidence_threshold,
            ),
            judge_backend: None,
            embedding_backend,
            config,
            clock,
            multivec_backend: None,
            lexical: None,
            metrics,
        })
    }

    /// 创建 DayuCore（指定损失模型，用于对照实验）
    pub fn with_loss_model(
        config: Arc<Config>,
        embedding_backend: Arc<dyn EmbeddingBackend>,
        loss_model: Arc<dyn LossModel>,
    ) -> Result<Self, CoreError> {
        Self::check_embedding_dim(&config, embedding_backend.dimension())?;
        let clock: Arc<dyn dayu_domain::traits::Clock> = Arc::new(dayu_domain::traits::SystemClock);
        let (flow_engine, settle_engine, metrics) =
            Self::engines(Arc::clone(&config), loss_model, Arc::clone(&clock));
        Ok(Self {
            flow_engine,
            settle_engine,
            judge_engine: JudgeEngine::with_thresholds(
                config.judge_gray_zone_lower,
                config.judge_belong_confidence_threshold,
            ),
            judge_backend: None,
            embedding_backend,
            config,
            clock,
            multivec_backend: None,
            lexical: None,
            metrics,
        })
    }

    /// 注入多向量后端（`docs/35` §5.1）
    ///
    /// 同时注入两处：
    /// - `self.multivec_backend`：写入侧用它编码球的 token 矩阵
    /// - `flow_engine`：检索侧用它算 MaxSim 重排
    ///
    /// 两处必须是**同一个 `Arc`**——不同模型产出的向量空间不通用。
    pub fn with_multivec(mut self, backend: Arc<dyn MultiVectorBackend>) -> Self {
        self
            .flow_engine
            .set_multivec(Arc::clone(&backend));
        self.multivec_backend = Some(backend);
        self
    }

    /// 注入词面索引（`docs/35` §3.5）
    ///
    /// 同时注入两处：`self.lexical`（写入侧建索引）和 `flow_engine`（检索侧重排）。
    /// 必须传同一个 `Arc`，否则写入和检索看到的是两份不同的索引。
    pub fn with_lexical(
        mut self,
        index: Arc<std::sync::RwLock<LexicalStore>>,
    ) -> Self {
        self
            .flow_engine
            .set_lexical(Arc::clone(&index));
        self.lexical = Some(index);
        self
    }

    /// 按配置组装流动/结算引擎（含指标后端）
    fn engines(
        config: Arc<Config>,
        loss_model: Arc<dyn LossModel>,
        clock: Arc<dyn dayu_domain::traits::Clock>,
    ) -> (
        FlowEngine,
        SettleEngine,
        Option<Arc<dyn dayu_observability::MetricsRecorder>>,
    ) {
        let flow = FlowEngine::with_loss_model(Arc::clone(&config), loss_model);
        let settle = SettleEngine::new(Arc::clone(&config)).with_clock(clock);
        if !config.metrics_enabled {
            return (flow, settle, None);
        }
        let recorder: Arc<dyn dayu_observability::MetricsRecorder> =
            Arc::new(dayu_observability::TracingMetricsRecorder);
        (
            flow.with_metrics(Arc::clone(&recorder)),
            settle.with_metrics(Arc::clone(&recorder)),
            Some(recorder),
        )
    }

    /// 注入时钟（测试 / 回放）
    ///
    /// 只影响之后创建的引擎：已经构造好的 `SettleEngine` 仍持旧时钟，
    /// 所以要在 `new` 之后、任何业务调用之前调用。
    pub fn with_clock(mut self, clock: Arc<dyn dayu_domain::traits::Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// 当前时间源
    pub fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.clock.now()
    }

    /// 设置判别器后端
    pub fn with_judge_backend(mut self, backend: Arc<dyn JudgeBackend>) -> Self {
        self.judge_backend = Some(backend);
        self
    }

    /// 当前嵌入后端的实际维度
    pub fn embedding_dimension(&self) -> usize {
        self.embedding_backend
            .dimension()
    }

    /// 获取嵌入后端的引用（用于创建 scoped DayuCore）
    pub fn embedding_backend(&self) -> &Arc<dyn EmbeddingBackend> {
        &self.embedding_backend
    }

    /// 用当前嵌入后端把文本转成向量
    pub async fn embed_text(&self, text: &str) -> Result<Vec<f32>, CoreError> {
        self.embedding_backend
            .embed(text)
            .await
            .map_err(CoreError::Embedding)
    }

    /// 批量嵌入：一次调用送多条文本
    ///
    /// HTTP 后端会合并成一个请求，避免 N 次往返。
    pub async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, CoreError> {
        self.embedding_backend
            .embed_batch(texts)
            .await
            .map_err(CoreError::Embedding)
    }

    /// 尝试加载 ONNX 嵌入后端（从 config 读取路径），失败即返回 Err
    ///
    /// 仅在 `onnx` feature 启用时可用。不再回退到 mock。
    #[cfg(feature = "onnx")]
    pub fn with_ort_embedding(mut self) -> Result<Self, CoreError> {
        let model_path = std::path::Path::new(&self.config.embedding_model_path);
        let tokenizer_path = std::path::Path::new(
            &self
                .config
                .embedding_tokenizer_path,
        );

        if model_path
            .as_os_str()
            .is_empty()
            || tokenizer_path
                .as_os_str()
                .is_empty()
        {
            return Err(CoreError::Config("embedding_model_path 或 embedding_tokenizer_path 未配置".to_string()));
        }

        let ort_backend = dayu_embedding::OrtEmbeddingBackend::load(model_path, tokenizer_path, 512).map_err(|e| {
            CoreError::Config(format!(
                "ONNX 嵌入后端加载失败: {} (model={}, tokenizer={})",
                e,
                model_path.display(),
                tokenizer_path.display(),
            ))
        })?;

        let backend_dim = ort_backend.dimension();
        Self::check_embedding_dim(&self.config, backend_dim)?;

        tracing::info!(
            dim = backend_dim,
            model = %model_path.display(),
            "ONNX embedding backend loaded"
        );
        self.embedding_backend = Arc::new(ort_backend);
        Ok(self)
    }

    /// 尝试加载 ONNX 判别器后端（从 config 读取路径），失败即返回 Err
    #[cfg(feature = "judge-onnx")]
    pub fn with_ort_judge(mut self) -> Result<Self, CoreError> {
        let model_path = std::path::Path::new(&self.config.embedding_model_path);
        let tokenizer_path = std::path::Path::new(
            &self
                .config
                .embedding_tokenizer_path,
        );

        if model_path
            .as_os_str()
            .is_empty()
            || tokenizer_path
                .as_os_str()
                .is_empty()
        {
            return Err(CoreError::Config(
                "embedding_model_path 或 embedding_tokenizer_path 未配置（判别器需要模型）".to_string(),
            ));
        }

        let ort_backend = dayu_judge::OrtJudgeBackend::load(
            model_path,
            tokenizer_path,
            dayu_judge::DEFAULT_JUDGE_PROMPT_TEMPLATE,
            512,
        )
        .map_err(|e| CoreError::Config(format!("ONNX 判别器后端加载失败: {} (model={})", e, model_path.display(),)))?;

        tracing::info!(
            model = %model_path.display(),
            "ONNX judge backend loaded"
        );
        self.judge_backend = Some(Arc::new(ort_backend));
        Ok(self)
    }

    /// 执行一次纠正（`docs/02` 七：审计先行 / 软删默认 / 强度守恒 / 对称操作）
    pub async fn correct(
        &self,
        storage: &dyn StorageBackend,
        op: correction::CorrectionOp,
    ) -> Result<correction::CorrectionOutcome, CoreError> {
        correction::correct_memory(self.config.as_ref(), storage, op, "user_explicit", self.now()).await
    }

    /// 按日志回滚一次纠正（条目 92）
    pub async fn undo(
        &self,
        storage: &dyn StorageBackend,
        log_id: uuid::Uuid,
    ) -> Result<correction::CorrectionOutcome, CoreError> {
        correction::undo_correction(storage, log_id).await
    }

    /// 条目 63：球分裂——簇内内聚度不足时拆成多个球
    ///
    /// 判据（内容条数下限、内聚度阈值、聚类阈值）全部来自 `config.split`，
    /// 调用方不需要传。拆不开返回 `Ok(None)`。
    pub async fn split_ball(
        &self,
        storage: &dyn StorageBackend,
        ball_id: BallId,
    ) -> Result<Option<split::SplitOutcome>, CoreError> {
        split::split_ball(self.config.as_ref(), storage, self.embedding_backend.as_ref(), ball_id, self.now()).await
    }

    /// 条目 63：离线分裂扫描
    ///
    /// 由 CLI / napi / 离线巩固任务调用——巩固是离线过程，不挂写入路径。
    pub async fn split_sweep(
        &self,
        storage: &dyn StorageBackend,
        dry_run: Option<bool>,
    ) -> Result<split::SplitReport, CoreError> {
        split::sweep(self.config.as_ref(), storage, self.embedding_backend.as_ref(), dry_run, self.now()).await
    }

    /// 条目 91：隐式纠正——注入过的记忆与用户后续输入语义矛盾时标记 `contested`
    ///
    /// 只标记、不删除、不扣强度。等离线巩固用更多上下文确认。
    pub async fn detect_implicit_correction(
        &self,
        storage: &dyn StorageBackend,
        injected: &[(BallId, Vec<f32>)],
        user_embedding: &[f32],
        user_text: &str,
    ) -> Result<Vec<BallId>, CoreError> {
        correction::detect_implicit_correction(self.config.as_ref(), storage, injected, user_embedding, user_text, self.now()).await
    }

    /// 条目 85：内容列表空但冷层有内容的球，注入前按需回源
    ///
    /// 回源只发生在**注入路径**，且只对「active 内容为空」的球——
    /// 这些球在正常情况下几乎不存在（只有硬上限淘汰 + 纠正归档才会走到），
    /// 所以不是每轮每球一次 IO。回源结果只放内存，不写回 `content_list`：
    /// 冷层的内容不该因为被注入一次就回到热层，否则淘汰机制形同虚设。
    async fn hydrate_cold_contents(
        &self,
        storage: &dyn StorageBackend,
        mut sub: SubGraph,
    ) -> Result<SubGraph, CoreError> {
        // 只对「没有 Active 内容」的球回源——其余球的冷层用不上。
        let need: Vec<BallId> = sub
            .balls
            .iter()
            .filter(|b| {
                !b.content_list
                    .iter()
                    .any(|c| c.status == ContentStatus::Active)
            })
            .map(|b| b.id)
            .collect();
        if need.is_empty() {
            return Ok(sub);
        }

        // 批量读：一次加锁覆盖全部球，而不是每个球一次 `db.lock()`。
        // TriviumDB 没有 `get_many`，所以省的是锁竞争不是 I/O——但子图
        // 几十个球时，N 次进出全局临界区足以让并发的 archive 卡住。
        let cold = storage
            .load_cold_contents_batch(&need)
            .await?;
        let by_id: std::collections::HashMap<BallId, Vec<dayu_domain::types::Content>> =
            cold.into_iter().collect();
        for ball in sub.balls.iter_mut() {
            let Some(contents) = by_id.get(&ball.id) else {
                continue;
            };
            tracing::debug!(ball_id = ball.id.0, n = contents.len(), "冷层回源");
            ball.content_list.extend(contents.iter().cloned());
        }
        Ok(sub)
    }

    /// 一轮结束：写入内容 + 检测隐式纠正（条目 91）
    ///
    /// 这是 `turn_end` 钩子的内核侧实现。宿主只需要在每轮结束时调这一个方法：
    ///
    /// 1. 把本轮内容写成球（内部走 `create_ball`，含写入端兜底合并）
    /// 2. 读最近一次注入快照，与本轮用户输入做矛盾检测
    /// 3. 命中的球标 `contested`——不删、不扣强度，等离线巩固确认
    ///
    /// 为什么由内核做而不是宿主做：注入快照在 `recall` 时由内核写下，
    /// 宿主根本拿不到「上一轮注入了哪些球」；而且两个客户端（dsh/pi）
    /// 同时打开时，各自维护一份状态必然不一致。
    pub async fn archive_turn(
        &self,
        storage: &dyn StorageBackend,
        text: &str,
        embedding: &[f32],
    ) -> Result<ArchiveTurnOutcome, CoreError> {
        let ball_id = self
            .create_ball(storage, text, embedding)
            .await?;
        let contested = self
            .detect_implicit_correction_from_last_turn(storage, embedding, text)
            .await?;
        Ok(ArchiveTurnOutcome { ball_id, contested })
    }

    /// 用最近一次注入快照做隐式纠正检测（条目 91）
    ///
    /// 只对 `implicit_correction_window_secs` 之内的注入生效——太老的快照
    /// 说明用户早换话题了，拿它跟当前输入比余弦必然很低，会把正常对话
    /// 误标成矛盾。
    ///
    /// 用球的**当前** embedding 而不是注入时的副本：球会随强化 EMA 漂移，
    /// 检测要回答的是「这条记忆现在是什么意思」。
    pub async fn detect_implicit_correction_from_last_turn(
        &self,
        storage: &dyn StorageBackend,
        user_embedding: &[f32],
        user_text: &str,
    ) -> Result<Vec<BallId>, CoreError> {
        let Some(snap) = storage
            .latest_injection_snapshot()
            .await?
        else {
            return Ok(Vec::new());
        };
        let age = self
            .clock
            .now()
            .signed_duration_since(snap.timestamp)
            .num_seconds();
        if age
            > self
                .config
                .implicit_correction_window_secs as i64
        {
            tracing::debug!(qid = %snap.qid, age, "注入快照超出检测窗口，跳过");
            return Ok(Vec::new());
        }
        if snap.ball_ids.is_empty() {
            return Ok(Vec::new());
        }

        let balls = storage
            .get_balls(&snap.ball_ids)
            .await?;
        let injected: Vec<(BallId, Vec<f32>)> = balls
            .iter()
            .map(|b| (b.id, b.embedding.clone()))
            .collect();
        if injected.is_empty() {
            return Ok(Vec::new());
        }
        self.detect_implicit_correction(storage, &injected, user_embedding, user_text)
            .await
    }

    /// 全部纠正审计记录（条目 87：日志不删除，硬删后仍保留）
    pub async fn correction_logs(
        &self,
        storage: &dyn StorageBackend,
    ) -> Result<Vec<dayu_domain::types::CorrectionLog>, CoreError> {
        Ok(storage
            .list_correction_logs()
            .await?)
    }

    /// 条目 99：按配置分派判别器后端
    ///
    /// `Rule` 不加载模型（评测/冒烟/无模型环境可用），`Ort` 需要 embedding 模型路径。
    /// 显式配置优于「自动猜」：猜错时用户看到的是「判定结果很奇怪」而不是「加载失败」。
    pub fn with_judge_from_config(mut self) -> Result<Self, CoreError> {
        match self.config.judge_backend {
            dayu_domain::types::BackendKind::Rule => {
                self.judge_backend = Some(Arc::new(dayu_judge::RuleJudgeBackend::new()));
                tracing::info!(backend = "rule", "judge backend loaded");
                Ok(self)
            }
            // 判别器的 ONNX 后端需要独立 feature：ort 每进程只允许一个
            // Environment，嵌入与判别各建一个会互斥（见 Cargo.toml 注释）
            #[cfg(feature = "judge-onnx")]
            dayu_domain::types::BackendKind::Ort => self.with_ort_judge(),
            #[cfg(not(feature = "judge-onnx"))]
            dayu_domain::types::BackendKind::Ort => {
                Err(CoreError::Config("judge_backend = \"ort\" 需要开启 `judge-onnx` feature".into()))
            }
            // 决策小模型（Jev-Style）：需要 `judge-decision` feature，
            // 因为 `llama.cpp` 首次编译要 10–20 分钟，不应该成为默认依赖。
            #[cfg(feature = "judge-decision")]
            dayu_domain::types::BackendKind::DecisionModel => self.with_decision_model_judge(),
            #[cfg(not(feature = "judge-decision"))]
            dayu_domain::types::BackendKind::DecisionModel => Err(CoreError::Config(
                "judge_backend = \"decision_model\" 需要开启 `judge-decision` feature".into(),
            )),
        }
    }

    /// 加载 Jev-Style 决策模型后端
    ///
    /// 配置全部来自 `config.decision_model`（路径、线程数、温度、slot token id）。
    /// 加载失败时返回错误而不是静默回退到 `Rule`：用户显式选了
    /// `decision_model`，悄悄换成规则后端会让评测结果失去意义。
    #[cfg(feature = "judge-decision")]
    fn with_decision_model_judge(mut self) -> Result<Self, CoreError> {
        let backend = dayu_judge::DecisionModelBackend::from_config(&self.config.decision_model)
            .map_err(|e| CoreError::Config(format!("决策模型后端加载失败：{e}")))?;
        tracing::info!(
            backend = "decision_model",
            path = %self.config.decision_model.model_path.display(),
            "judge backend loaded"
        );
        self.judge_backend = Some(Arc::new(backend));
        Ok(self)
    }

    /// 回忆：query → 流动 → 结算 → 注入块
    ///
    /// 便利方法：内部生成 `QueryId`。需要串联链路时用 [`Self::recall_with_qid`]。
    pub async fn recall(
        &self,
        storage: &dyn StorageBackend,
        query_embedding: &[f32],
    ) -> Result<Vec<InjectionBlock>, CoreError> {
        let output = self
            .recall_with_qid(storage, query_embedding, QueryId::new(), None)
            .await?;
        Ok(output.injection_blocks)
    }

    /// 回忆（带查询标识）：整轮打一个 `info` span，退出时回填统计字段
    ///
    /// `query_text` 只用于渲染措辞的「关于 X」（`docs/01` 条目 77）。
    /// 传 `None` 时措辞退化为不带主题的短句——不拿记忆内容开头冒充主题。
    pub async fn recall_with_qid(
        &self,
        storage: &dyn StorageBackend,
        query_embedding: &[f32],
        qid: QueryId,
        query_text: Option<&str>,
    ) -> Result<RecallOutput, CoreError> {
        let span = tracing::info_span!(
            "recall",
            qid = %qid,
            query_dim = query_embedding.len(),
            starts = tracing::field::Empty,
            lit = tracing::field::Empty,
            strengthened = tracing::field::Empty,
            impression = tracing::field::Empty,
            blocks = tracing::field::Empty,
            tokens = tracing::field::Empty,
            blocked = tracing::field::Empty,
            elapsed_ms = tracing::field::Empty,
            // 分段耗时：全部是 span 字段，不是独立日志行——
            // 记 7 个字段和记 1 个的日志量相同（span 关闭时才输出一次）。
            // `starts_ms` 是 `flow_ms` 的子集：从哪开始 / 水怎么扩散。
            starts_ms = tracing::field::Empty,
            flow_ms = tracing::field::Empty,
            subgraph_ms = tracing::field::Empty,
            hydrate_ms = tracing::field::Empty,
            settle_ms = tracing::field::Empty,
            snapshot_ms = tracing::field::Empty,
            max_depth = tracing::field::Empty,
            cold_hydrated = tracing::field::Empty,
        );
        let recorder = span.clone();
        let qid_out = qid.clone();
        let started = std::time::Instant::now();

        let result: Result<RecallOutput, CoreError> = async move {
            // `query_text` 同时喂给三条通道（docs/35）：
            // - 渲染措辞的「关于 X」（条目 77）
            // - MaxSim 重排（需要原文，token 级编码无法从池化向量还原）
            // - BM25 词面重排（需要原文分词）
            let t_flow = std::time::Instant::now();
            let outcome = self
                .flow_engine
                .flow_with_query(storage, query_embedding, query_text)
                .await?;
            let flow_ms = t_flow.elapsed().as_millis() as u64;

            let start_ids: Vec<BallId> = outcome
                .lit_balls
                .iter()
                .filter(|l| l.depth == 0)
                .map(|l| l.ball_id)
                .collect();
            self.wake_archived(storage, &start_ids)
                .await?;
            let ball_ids: Vec<BallId> = outcome
                .iter()
                .map(|l| l.ball_id)
                .collect();

            let t_sub = std::time::Instant::now();
            let sub = storage
                .load_subgraph(&ball_ids, self.config.max_flow_depth)
                .await?;
            let subgraph_ms = t_sub.elapsed().as_millis() as u64;

            let t_hyd = std::time::Instant::now();
            let sub = self
                .hydrate_cold_contents(storage, sub)
                .await?;
            let hydrate_ms = t_hyd.elapsed().as_millis() as u64;

            let t_settle = std::time::Instant::now();
            let settled = self
                .settle_engine
                .settle(storage, &outcome.lit_balls, &sub, &[query_embedding], &outcome.blocked_pipes, query_text)
                .await?;
            let settle_ms = t_settle.elapsed().as_millis() as u64;

            let stats = RecallStats {
                start_count: start_ids.len(),
                lit_count: outcome.lit_balls.len(),
                strengthened_count: settled.reinforced_balls,
                impression_count: settled.impression_balls,
                block_count: settled.injection_blocks.len(),
                token_count: settled.total_tokens,
                blocked_pipe_count: settled.blocked_pipes,
                elapsed_ms: started.elapsed().as_millis() as u64,
            };
            recorder.record("starts", stats.start_count);
            recorder.record("lit", stats.lit_count);
            recorder.record("strengthened", stats.strengthened_count);
            recorder.record("impression", stats.impression_count);
            recorder.record("blocks", stats.block_count);
            recorder.record("tokens", stats.token_count);
            recorder.record("blocked", stats.blocked_pipe_count);
            recorder.record("elapsed_ms", stats.elapsed_ms);

            // 条目 91：记下这次注入了什么。
            //
            // 宿主（dsh/pi）只调 recall 和 archive_turn，中间的「注入了哪些球」
            // 由内核记——否则每个宿主都要自己维护一份跨调用状态，且两个客户端
            // 同时打开时会各记各的。
            //
            // 快照写入不进图版本：`commit` 只在 ball/pipe 变更时递增版本号，
            // 所以这一步不会让正在进行的 recall 触发重算。
            let injected: Vec<BallId> = settled
                .injection_blocks
                .iter()
                .flat_map(|b| b.ball_ids.iter().copied())
                .collect();
            let t_snap = std::time::Instant::now();
            if !injected.is_empty() {
                let mut tx = storage
                    .begin_transaction()
                    .await?;
                tx.append_injection_snapshot(InjectionSnapshot {
                    qid: qid_out.0.clone(),
                    ball_ids: injected,
                    timestamp: self.clock.now(),
                })
                .await?;
                tx.commit().await?;
            }
            let snapshot_ms = t_snap.elapsed().as_millis() as u64;

            // 分段耗时与流动形态：定位「慢在哪一步」「扩散了多深」。
            // 全部写进 span 字段——日常模式下这些字段随 span 一次性输出，
            // 不增加日志行数；诊断模式下它们就是排查的第一手数据。
            recorder.record("starts_ms", outcome.starts_ms);
            recorder.record("flow_ms", flow_ms);
            recorder.record("subgraph_ms", subgraph_ms);
            recorder.record("hydrate_ms", hydrate_ms);
            recorder.record("settle_ms", settle_ms);
            recorder.record("snapshot_ms", snapshot_ms);
            recorder.record(
                "max_depth",
                outcome.lit_balls.iter().map(|l| l.depth).max().unwrap_or(0),
            );
            recorder.record(
                "cold_hydrated",
                sub.balls
                    .iter()
                    .filter(|b| b.content_list.iter().any(|c| c.status == ContentStatus::Evicted))
                    .count(),
            );

            Ok(RecallOutput {
                qid: qid_out,
                injection_blocks: settled.injection_blocks,
                stats,
                lit_balls: outcome.lit_balls,
            })
        }
        .instrument(span)
        .await;

        result
    }

    /// 回忆（文本输入）：自动嵌入 → 流动 → 结算 → 注入块
    pub async fn recall_with_text(
        &self,
        storage: &dyn StorageBackend,
        query_text: &str,
    ) -> Result<Vec<InjectionBlock>, CoreError> {
        let output = self
            .recall_with_text_qid(storage, query_text, QueryId::new())
            .await?;
        Ok(output.injection_blocks)
    }

    /// 起始球选择的只读探针（`docs/37` 评测用）
    ///
    /// 返回重排后的候选序列，不做扩散和结算。
    /// 用来看「两条增强通道把谁排到了前面」。
    pub async fn probe_starts(
        &self,
        storage: &dyn StorageBackend,
        query_text: &str,
    ) -> Result<Vec<(BallId, f64)>, CoreError> {
        let emb = self
            .embedding_backend
            .embed(query_text)
            .await
            .map_err(CoreError::Embedding)?;
        Ok(self
            .flow_engine
            .probe_starts(storage, &emb, Some(query_text))
            .await?)
    }

    /// 回忆（文本输入 + 查询标识）
    pub async fn recall_with_text_qid(
        &self,
        storage: &dyn StorageBackend,
        query_text: &str,
        qid: QueryId,
    ) -> Result<RecallOutput, CoreError> {
        let query_embedding = self
            .embedding_backend
            .embed(query_text)
            .await
            .map_err(CoreError::Embedding)?;
        // 文本一路传到结算层：条目 77 的 X 是「用户当前在问的事」，
        // 只有这里知道它是什么。
        self.recall_with_qid(storage, &query_embedding, qid, Some(query_text))
            .await
    }

    /// 异步判别：对候选片段进行判别，返回处理结果
    ///
    /// 若未设置 judge_backend，返回 `CoreError::Config`。
    pub async fn judge_turn(&self, input: &JudgeInput) -> Result<JudgeResult, CoreError> {
        let backend = self
            .judge_backend
            .as_ref()
            .ok_or_else(|| {
                CoreError::Config(
                    "判别器未初始化：请在 config 中配置 embedding_model_path 与 \
                 embedding_tokenizer_path（判别需要模型），或改用 recall 系列接口"
                        .to_string(),
                )
            })?;
        let result = self
            .judge_engine
            .judge(backend.as_ref(), input)
            .await
            .map_err(CoreError::Judge)?;
        Ok(result)
    }

    /// 获取当前配置快照
    pub fn config(&self) -> &Arc<Config> {
        &self.config
    }

    /// 无条件刷盘（进程退出前调用）
    ///
    /// 存储后端可能因 `storage_flush_every_n` 跳过部分 flush；
    /// 退出时必须强制刷一次，否则最多丢 `flush_every_n` 次写入的索引增量
    /// （数据本体在 WAL 里，不会丢）。
    pub fn flush_force(&self, storage: &dyn StorageBackend) -> Result<(), CoreError> {
        storage.flush_force().map_err(CoreError::Storage)
    }

    // ============================================================
    // 对外 API（供 napi / CLI / 插件工具调用）
    // ============================================================

    /// 回忆（多输入源）：一轮对话里的用户消息、工具结果、模型输出可各自产生查询嵌入
    pub async fn recall_multi(
        &self,
        storage: &dyn StorageBackend,
        query_embeddings: &[&[f32]],
    ) -> Result<Vec<InjectionBlock>, CoreError> {
        let output = self
            .recall_multi_with_qid(storage, query_embeddings, QueryId::new(), None)
            .await?;
        Ok(output.injection_blocks)
    }

    /// 回忆（多输入源 + 查询标识）
    pub async fn recall_multi_with_qid(
        &self,
        storage: &dyn StorageBackend,
        query_embeddings: &[&[f32]],
        qid: QueryId,
        query_text: Option<&str>,
    ) -> Result<RecallOutput, CoreError> {
        let span = tracing::info_span!(
            "recall_multi",
            qid = %qid,
            sources = query_embeddings.len(),
            starts = tracing::field::Empty,
            lit = tracing::field::Empty,
            strengthened = tracing::field::Empty,
            impression = tracing::field::Empty,
            blocks = tracing::field::Empty,
            tokens = tracing::field::Empty,
            blocked = tracing::field::Empty,
            elapsed_ms = tracing::field::Empty,
        );
        let recorder = span.clone();
        let started = std::time::Instant::now();

        let result: Result<RecallOutput, CoreError> = async move {
            if query_embeddings.is_empty() {
                return Ok(RecallOutput {
                    qid,
                    injection_blocks: Vec::new(),
                    stats: RecallStats::default(),
                    lit_balls: Vec::new(),
                });
            }
            let outcome = self
                .flow_engine
                .flow_multi_with_query(storage, query_embeddings, query_text)
                .await?;
            let start_ids: Vec<BallId> = outcome
                .lit_balls
                .iter()
                .filter(|l| l.depth == 0)
                .map(|l| l.ball_id)
                .collect();
            self.wake_archived(storage, &start_ids)
                .await?;
            let ball_ids: Vec<BallId> = outcome
                .iter()
                .map(|l| l.ball_id)
                .collect();
            let sub = storage
                .load_subgraph(&ball_ids, self.config.max_flow_depth)
                .await?;
            let sub = self
                .hydrate_cold_contents(storage, sub)
                .await?;
            let settled = self
                .settle_engine
                .settle(storage, &outcome.lit_balls, &sub, query_embeddings, &outcome.blocked_pipes, None)
                .await?;

            let stats = RecallStats {
                start_count: start_ids.len(),
                lit_count: outcome.lit_balls.len(),
                strengthened_count: settled.reinforced_balls,
                impression_count: settled.impression_balls,
                block_count: settled.injection_blocks.len(),
                token_count: settled.total_tokens,
                blocked_pipe_count: settled.blocked_pipes,
                elapsed_ms: started.elapsed().as_millis() as u64,
            };
            recorder.record("starts", stats.start_count);
            recorder.record("lit", stats.lit_count);
            recorder.record("strengthened", stats.strengthened_count);
            recorder.record("impression", stats.impression_count);
            recorder.record("blocks", stats.block_count);
            recorder.record("tokens", stats.token_count);
            recorder.record("blocked", stats.blocked_pipe_count);
            recorder.record("elapsed_ms", stats.elapsed_ms);

            Ok(RecallOutput {
                qid,
                injection_blocks: settled.injection_blocks,
                stats,
                lit_balls: outcome.lit_balls,
            })
        }
        .instrument(span)
        .await;

        result
    }

    /// 直接创建新球（AI 主动"记一件事"，不经判别器）
    pub async fn create_ball(
        &self,
        storage: &dyn StorageBackend,
        content: &str,
        embedding: &[f32],
    ) -> Result<BallId, CoreError> {
        self.create_ball_with_source(storage, content, embedding, TurnId(String::new()))
            .await
    }

    /// 创建新球并记录来源回合
    ///
    /// `source` 写入 `Content.source`，随 Ball 一起序列化进存储，重启后仍可读回。
    /// 用途：外部系统（评测服务、插件）需要把球映射回原始回合，
    /// 而 `create_ball` 无法携带这一信息。
    pub async fn create_ball_with_source(
        &self,
        storage: &dyn StorageBackend,
        content: &str,
        embedding: &[f32],
        source: TurnId,
    ) -> Result<BallId, CoreError> {
        // 写入端兜底（docs/32 §6）：内容与已有球高度相似时并进去，不新建
        if self.config.merge.write_enabled
            && let Some(id) = self
                .absorb_if_duplicate(storage, content, embedding, &source)
                .await?
        {
            return Ok(id);
        }

        let id = storage
            .allocate_ball_id()
            .await?;
        let now = self.clock.now();
        let ball = build_ball(id, content, embedding, self.config.create.size_init_min, source, now, &self.config.create);

        // 条目 17：新球接图，与建球同一事务——不出现「球建了但管道没建」的半完成状态。
        // 没有球超过阈值时新球就是孤岛，这是正常状态不是故障。
        let neighbors = self
            .new_ball_pipes(storage, embedding, id)
            .await?;

        // 多向量（docs/35 §5.1）：与球同事务提交
        //
        // 编码失败不阻断建球——多向量是「增强通道」，不是球的必要属性。
        // 失败时球照常写入，检索侧看到 `None` 会退化为纯余弦。
        let mv = self
            .encode_multivector(content)
            .await;

        let mut tx = storage
            .begin_transaction()
            .await?;
        tx.upsert_ball(&ball).await?;
        if let Some(mv) = mv.as_ref() {
            tx.upsert_multivector(id, mv).await?;
        }
        for (other, w) in neighbors {
            let pipe = Pipe {
                id: storage
                    .allocate_pipe_id()
                    .await?,
                a: id,
                b: other,
                pipe_base_thickness: w,
                pipe_stability: self
                    .config
                    .create
                    .ball_stability_init,
                last_blocked_at: None,
                blocked_pass_count_stored: 0,
                last_flowed: now,
                source: PipeSource::NewBall,
                status: PipeStatus::Active,
                revision: 0,
            };
            tx.upsert_pipe(&pipe).await?;
        }
        tx.commit().await?;

        // 词面索引（docs/35 §3.5）：提交后写，失败不影响球
        //
        // 顺序很重要：先提交存储再写索引。反过来的话，存储失败时索引里
        // 会留下一个指向不存在球的倒排项。
        self.index_lexical(id, content);

        Ok(id)
    }

    /// 批量编码多向量（`docs/35` §5.1）
    ///
    /// 与 [`Self::encode_multivector`] 的区别：一次调用编完一批，
    /// 避免逐条 `await` 造成的 N 次 `spawn_blocking` + N 次 context 创建。
    ///
    /// 实测：512 条逐条编要 40+ 秒（每次 new_context 约 80ms），
    /// 批量后降到 3–5 秒。
    ///
    /// 单条失败不连坐：整体编码失败时返回全 `None`（退化为纯余弦）。
    async fn encode_multivector_batch(&self, texts: &[&str]) -> Vec<Option<MultiVector>> {
        let none = || vec![None; texts.len()];
        let Some(backend) = self.multivec_backend.as_ref() else {
            return none();
        };
        if !self.config.multivec.enabled || texts.is_empty() {
            return none();
        }
        let owned: Vec<String> = texts.iter().map(|s| (*s).to_string()).collect();
        match backend.encode_tokens_batch(&owned).await {
            Ok(mut mvs) => {
                if mvs.len() != texts.len() {
                    tracing::warn!(
                        got = mvs.len(),
                        want = texts.len(),
                        "多向量批量编码返回数量不符，退化为纯余弦"
                    );
                    return none();
                }
                for (mv, t) in mvs.iter_mut().zip(texts) {
                    mv.content_fingerprint = content_fingerprint(&[t]);
                }
                mvs.into_iter().map(Some).collect()
            }
            Err(e) => {
                tracing::warn!(error = %e, n = texts.len(), "批量多向量编码失败，退化为纯余弦");
                none()
            }
        }
    }

    /// 写入词面索引（`docs/35` §3.5）
    ///
    /// 未注入索引或 `config.lexical.enabled == false` 时静默跳过：
    /// 词面通道是增强通道，缺了它球仍可用。
    fn index_lexical(&self, id: BallId, text: &str) {
        let Some(idx) = self.lexical.as_ref() else {
            return;
        };
        if !self.config.lexical.enabled {
            return;
        }
        match idx.write() {
            Ok(mut g) => {
                if let Err(e) = g.upsert_ball(id, text) {
                    tracing::warn!(error = %e, ball = id.0, "词面索引写入失败，跳过");
                }
            }
            Err(e) => tracing::warn!(error = %e, "词面索引写锁中毒，跳过"),
        }
    }

    /// 编码一段文本的多向量（`docs/35` §5.1）
    ///
    /// 三个前置条件全部不满足时返回 `None`：
    /// - 未注入多向量后端
    /// - `config.multivec.enabled` 为 false
    /// - 编码失败（模型未加载、文本过长等）
    ///
    /// 失败只记 warn，不向上传播：多向量是增强通道，缺了它球仍可用。
    async fn encode_multivector(&self, text: &str) -> Option<MultiVector> {
        let backend = self.multivec_backend.as_ref()?;
        if !self.config.multivec.enabled {
            return None;
        }
        match backend.encode_tokens(text).await {
            Ok(mut mv) => {
                // 写入指纹，供读取侧判断「多向量是否对应当前内容」
                mv.content_fingerprint = content_fingerprint(&[text]);
                Some(mv)
            }
            Err(e) => {
                tracing::warn!(error = %e, "球多向量编码失败，该球退化为纯余弦");
                None
            }
        }
    }

    /// 从存储全量重建词面索引（`docs/35` §3.5）
    ///
    /// BM25 索引在内存里，进程重启即失。不重建的话，词面通道在
    /// 重启后对旧球完全失效——只有新写入的球能被召回。
    ///
    /// # 为什么扫全部球而不是 active 球
    ///
    /// 条目 2.14 规定 `archived` 球仍参与检索（只是权重低），
    /// 若只索引 active，归档球就永远搜不到，与「归档不等于删除」冲突。
    ///
    /// # 代价
    ///
    /// 读一遍全库球的 `content_list`。1 万球约 100–300 ms（纯内存操作）。
    /// 启动时调一次可接受；不要在请求路径上调。
    /// 词面库当前已索引的球数；通道关闭时返回 `None`
    ///
    /// 供宿主判断「库是空的、需要补建」——重启时库非空就跳过重建，
    /// 这才是把索引落盘的意义。
    pub fn lexical_doc_count(&self) -> Option<usize> {
        let idx = self.lexical.as_ref()?;
        let guard = idx.read().ok()?;
        guard.doc_count().ok()
    }

    pub async fn rebuild_lexical_index(&self, storage: &dyn StorageBackend) -> Result<usize, CoreError> {
        let Some(idx) = self.lexical.as_ref() else {
            return Ok(0);
        };
        let balls = storage.list_balls(None).await?;
        let mut guard = idx
            .write()
            .map_err(|e| CoreError::Config(format!("词面索引锁中毒：{e}")))?;
        guard
            .clear()
            .map_err(|e| CoreError::Config(format!("词面索引清空失败：{e}")))?;
        let batch: Vec<(BallId, String)> = balls
            .iter()
            .filter_map(|ball| {
                let text: String = ball
                    .content_list
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                (!text.is_empty()).then_some((ball.id, text))
            })
            .collect();
        let n = batch.len();
        guard
            .upsert_batch(&batch)
            .map_err(|e| CoreError::Config(format!("词面索引重建失败：{e}")))?;
        drop(guard);
        tracing::info!(indexed = n, total = balls.len(), "词面索引重建完成");
        Ok(n)
    }

    /// 条目 17：新球接图候选
    ///
    /// 用嵌入与已有 active 球算余弦，过滤低于 `new_pipe_threshold` 的，
    /// 取 Top-K，初始粗细 `w = 余弦 × new_pipe_initial_factor`。
    /// 刻意做细：关联强度还没被验证，常规水流不容易通过，强线索可以突破。
    async fn new_ball_pipes(
        &self,
        storage: &dyn StorageBackend,
        embedding: &[f32],
        self_id: BallId,
    ) -> Result<Vec<(BallId, f64)>, CoreError> {
        let cfg = &self.config.create;
        if embedding.is_empty() || cfg.new_pipe_top_k == 0 {
            return Ok(Vec::new());
        }
        // 多取一个：检索结果可能包含自己（某些后端在提交前就能看到）
        let hits = match storage
            .search_by_embedding(embedding, cfg.new_pipe_top_k + 1)
            .await
        {
            Ok(hits) => hits,
            // 切模型导致维度不匹配时不阻断建球，按「无邻居」处理
            Err(StorageError::DimensionMismatch { .. }) => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let pipes: Vec<(BallId, f64)> = hits
            .into_iter()
            .filter(|(id, cos)| *id != self_id && f64::from(*cos) >= cfg.new_pipe_threshold)
            .take(cfg.new_pipe_top_k)
            .map(|(id, cos)| (id, f64::from(cos) * cfg.new_pipe_initial_factor))
            .collect();
        // 管道创建来源：`new_ball` 是唯一默认开启的路径（共激活默认关闭、
        // 离线补边走单独 CLI）。如果长期只有这一种来源，说明图在「新建时
        // 一次性定型」、缺少后续演化（`docs/01` 9.8）。
        if let Some(ref m) = self.metrics {
            m.record_counter(
                dayu_observability::METRIC_PIPE_CREATION_BY_SOURCE,
                pipes.len() as u64,
                &[("source", "new_ball")],
            );
        }
        Ok(pipes)
    }

    /// 写入端兜底：查最近邻，命中则把内容并进已有球
    ///
    /// 只在 `merge.write_enabled` 时被调用。返回 `Ok(Some(id))` 表示已合并进
    /// 球 `id`，调用方不要再新建。
    ///
    /// 维度不匹配（切了嵌入模型）时**不阻断写入**——按未命中处理，正常建球。
    /// 阻断写入比多几个重复球严重得多。
    async fn absorb_if_duplicate(
        &self,
        storage: &dyn StorageBackend,
        content: &str,
        embedding: &[f32],
        source: &TurnId,
    ) -> Result<Option<BallId>, CoreError> {
        if embedding.is_empty() {
            return Ok(None);
        }

        let hits = match storage
            .search_by_embedding(
                embedding,
                self.config
                    .merge
                    .write_top_k
                    .max(1),
            )
            .await
        {
            Ok(hits) => hits,
            Err(StorageError::DimensionMismatch { .. }) => return Ok(None),
            Err(e) => return Err(e.into()),
        };

        let best = hits
            .into_iter()
            .filter(|(_, sim)| {
                f64::from(*sim)
                    >= self
                        .config
                        .merge
                        .write_threshold
            })
            .fold(None::<(BallId, f32)>, |acc, (id, sim)| match acc {
                Some((_, s)) if s >= sim => acc,
                _ => Some((id, sim)),
            });

        let Some((id, sim)) = best else {
            return Ok(None);
        };
        let Some(ball) = storage.get_ball(id).await? else {
            return Ok(None);
        };
        if ball.status != BallStatus::Active {
            return Ok(None);
        }

        let item = Content {
            id: ContentId(ball.content_list.len() as u64),
            text: content.to_string(),
            encoding: ContentEncoding::Raw,
            source: source.clone(),
            injected_count: 0,
            status: ContentStatus::Active,
            created_at: Some(self.clock.now()),
        };
        // 条目 16：已有球不需要「保底可扩散」，所以只加强化项，不叠加 size_init_min
        //
        // 强化量是固定值（`size_init_factor`，现在是「单位强化量」）——
        // 「这段内容多重」不由调用方声明，由后续被召回的次数自然累积。
        let gain = self
            .config
            .create
            .size_init_factor;
        if !merge::absorb_content(
            storage,
            &ball,
            item,
            embedding,
            gain,
            self.config
                .create
                .embedding_blend_beta,
            self.config
                .ball_stability_decay_days,
            self.clock.now(),
        )
        .await?
        {
            return Ok(None);
        }

        tracing::debug!(
            ball_id = id.0,
            similarity = f64::from(sim),
            threshold = self
                .config
                .merge
                .write_threshold,
            "写入端兜底合并：内容并进已有球"
        );
        Ok(Some(id))
    }

    /// 把一段内容并进已有球（判别器判「归属这条」时宿主调这个）
    ///
    /// # 为什么需要这个公开入口
    ///
    /// 判别器返回 `belongs_to = Some(球 7)` 时，宿主要做的事是「把这句内容
    /// 追加到球 7 的内容列表」，而不是「新建一个球」。但 `merge::absorb_content`
    /// 在私有模块里，宿主拿不到——于是判别结果只能被丢弃，退化回
    /// 「每次都新建」。这个方法是那条缺失的写入路径。
    ///
    /// 与 [`Self::absorb_if_duplicate`] 的区别：后者是「余弦高就自动并」的
    /// 兜底，判据是余弦；这里是「调用方已经决定并到哪」，判据在外部（判别器）。
    ///
    /// 返回 `Ok(false)` 表示目标球不存在或不是 `Active`——不是错误，是
    /// 「这条记忆已经不接受了」，调用方应该退回新建。
    pub async fn absorb_into(
        &self,
        storage: &dyn StorageBackend,
        ball_id: BallId,
        content: &str,
        embedding: &[f32],
    ) -> Result<bool, CoreError> {
        let Some(ball) = storage.get_ball(ball_id).await? else {
            return Ok(false);
        };
        if ball.status != BallStatus::Active {
            return Ok(false);
        }

        let item = Content {
            id: ContentId(ball.content_list.len() as u64),
            text: content.to_string(),
            encoding: ContentEncoding::Raw,
            source: TurnId(String::new()),
            injected_count: 0,
            status: ContentStatus::Active,
            created_at: Some(self.clock.now()),
        };
        // 与 `absorb_if_duplicate` 用同一个强化量：已有球只加强化项，
        // 不叠加 `size_init_min`（条目 16）。
        let gain = self
            .config
            .create
            .size_init_factor;
        let absorbed = merge::absorb_content(
            storage,
            &ball,
            item,
            embedding,
            gain,
            self.config
                .create
                .embedding_blend_beta,
            self.config
                .ball_stability_decay_days,
            self.clock.now(),
        )
        .await?;

        if absorbed {
            tracing::debug!(ball_id = ball_id.0, "判别归属：内容并进已有球");
        }
        Ok(absorbed)
    }

    /// 批量建球 + 同会话相邻回合自动连管道（评测灌库）
    ///
    /// 与逐个调 `create_ball_with_source` + `link_balls` 语义等价，但整批只开一个事务。
    /// 实测逐球提交 ~37ms/球（fsync 主导），批量后降到毫秒级——评测每题要灌
    /// 几百到几千回合，不批量的话单次评测跑不完。
    ///
    /// `link_weight` 为 `Some(w)` 时，`chain_key` 相同的相邻两球之间建一条粗细 `w`
    /// 的管道（`PipeSource::NewBall`），且与球同事务写入。
    pub async fn create_turn_balls_batch(
        &self,
        storage: &dyn StorageBackend,
        items: &[NewBall<'_>],
        link_weight: Option<f64>,
    ) -> Result<Vec<BallId>, CoreError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        // ID 在事务外分配：allocate 失败时尚未写任何数据，重试安全
        let mut ids = Vec::with_capacity(items.len());
        for _ in items {
            ids.push(
                storage
                    .allocate_ball_id()
                    .await?,
            );
        }

        // 多向量批量编码（`docs/35` §5.1）
        //
        // 必须批量：`archive_batch` 一次传几百到上千条，逐条编会让
        // 每次 `new_context` 的 80ms 开销乘以条数（512 条 ≈ 40s）。
        let texts: Vec<&str> = items.iter().map(|i| i.content).collect();
        let mvs = self.encode_multivector_batch(&texts).await;

        let now = self.clock.now();
        let mut tx = storage
            .begin_transaction()
            .await?;
        let mut last_in_chain: std::collections::HashMap<&str, BallId> = std::collections::HashMap::new();

        for (idx, (item, id)) in items
            .iter()
            .zip(ids.iter().copied())
            .enumerate()
        {
            let ball =
                build_ball(id, item.content, item.embedding, item.size, item.source.clone(), now, &self.config.create);
            tx.upsert_ball(&ball).await?;
            if let Some(mv) = mvs[idx].as_ref() {
                tx.upsert_multivector(id, mv).await?;
            }

            let Some(weight) = link_weight else { continue };
            let Some(key) = item.chain_key.as_deref() else {
                continue;
            };
            if let Some(prev) = last_in_chain.insert(key, id) {
                let (lo, hi) = if prev < id { (prev, id) } else { (id, prev) };
                let pipe = Pipe {
                    id: storage
                        .allocate_pipe_id()
                        .await?,
                    a: lo,
                    b: hi,
                    pipe_base_thickness: weight.clamp(
                        0.0,
                        self.config
                            .pipe_thickness_ceiling,
                    ),
                    pipe_stability: 3.0,
                    last_blocked_at: None,
                    blocked_pass_count_stored: 0,
                    last_flowed: now,
                    source: PipeSource::NewBall,
                    status: PipeStatus::Active,
                    revision: 0,
                };
                tx.upsert_pipe(&pipe).await?;
            }
        }

        tx.commit().await?;

        // 词面索引：提交后写（理由同 `create_ball`）
        for (item, id) in items.iter().zip(ids.iter()) {
            self.index_lexical(*id, item.content);
        }

        Ok(ids)
    }

    /// 批量建球：一个事务写入整批，适合规模冒烟与批量导入
    ///
    /// 语义与逐个调 `create_ball` 一致（size 夹到 `[0,10]`、新球不自动接图）。
    /// 逐条建球在十万级规模下会因每球一个事务而慢到不可用。
    pub async fn create_balls_batch(
        &self,
        storage: &dyn StorageBackend,
        items: &[(String, Vec<f32>, f64)],
    ) -> Result<Vec<BallId>, CoreError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let now = self.clock.now();

        // 多向量批量编码（同 `create_turn_balls_batch`）
        let texts: Vec<&str> = items.iter().map(|(c, _, _)| c.as_str()).collect();
        let mvs = self.encode_multivector_batch(&texts).await;

        let mut tx = storage
            .begin_transaction()
            .await?;
        let mut ids = Vec::with_capacity(items.len());
        for (idx, (content, embedding, size)) in items.iter().enumerate() {
            let id = storage
                .allocate_ball_id()
                .await?;
            let ball = build_ball(id, content, embedding, *size, TurnId(String::new()), now, &self.config.create);
            tx.upsert_ball(&ball).await?;
            if let Some(mv) = mvs[idx].as_ref() {
                tx.upsert_multivector(id, mv).await?;
            }
            ids.push(id);
        }
        tx.commit().await?;

        // 词面索引：提交后写（理由同 `create_ball`）
        for (id, (content, _, _)) in ids.iter().zip(items) {
            self.index_lexical(*id, content);
        }

        Ok(ids)
    }

    /// 手动建管道（AI 主动建立关联）
    pub async fn link_balls(
        &self,
        storage: &dyn StorageBackend,
        a: BallId,
        b: BallId,
        weight: f64,
    ) -> Result<PipeId, CoreError> {
        if a == b {
            return Err(CoreError::Config("不能把球连到它自己".into()));
        }
        // 一次读两个，而不是两次 `get_ball`——`db.lock()` 是全局互斥，
        // 两次加锁会让并发的 recall 多一次被阻塞的机会。
        let found = storage
            .get_balls(&[a, b])
            .await?;
        if found.len() != 2 {
            return Err(CoreError::Config(format!("球不存在: {a:?} / {b:?}")));
        }
        let id = storage
            .allocate_pipe_id()
            .await?;
        let now = self.clock.now();
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        let clamped = weight.clamp(
            0.0,
            self.config
                .pipe_thickness_ceiling,
        );

        // 条目 27「唯一性约束」：同一对球只能有一条管道。
        //
        // triviumdb 的 edge 按 `(src, dst, label)` 唯一，数据层本来就不会出现两条边；
        // 但应用层每次都 allocate 新 PipeId，会让 id 漂移：旧 id 写的管道在库里已经
        // 不存在（被同一条边的 upsert 覆盖），而 `upsert_pipe` 会整份覆盖 metadata，
        // 把 `blocked_pass_count` / `last_flowed` 这类历史丢掉。
        //
        // 所以这里先查已有边：有就复用 PipeId，粗细取 max（关联只会变强），
        // 其余元数据原样保留。
        if let Some(existing) = storage
            .load_subgraph(&[lo], 1)
            .await?
            .pipes
            .into_iter()
            .find(|p| p.a == lo && p.b == hi)
        {
            if clamped > existing.pipe_base_thickness {
                let mut updated = existing.clone();
                updated.pipe_base_thickness = clamped;
                let mut tx = storage
                    .begin_transaction()
                    .await?;
                tx.upsert_pipe(&updated).await?;
                tx.commit().await?;
            }
            return Ok(existing.id);
        }

        let pipe = Pipe {
            id,
            a: lo,
            b: hi,
            pipe_base_thickness: clamped,
            pipe_stability: 3.0,
            last_blocked_at: None,
            blocked_pass_count_stored: 0,
            last_flowed: now,
            source: PipeSource::Manual,
            status: PipeStatus::Active,
            revision: 0,
        };
        let mut tx = storage
            .begin_transaction()
            .await?;
        tx.upsert_pipe(&pipe).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// 批量建管道：一次事务写入全部边
    ///
    /// 语义与逐个调 `link_balls` 一致（端点规范化、粗细夹取），
    /// 但只为整批开一个事务。规模冒烟时逐条建图会成为瓶颈。
    ///
    /// 返回实际写入的管道数；自连或端点不存在的边会被跳过。
    pub async fn link_balls_batch(
        &self,
        storage: &dyn StorageBackend,
        edges: &[(BallId, BallId, f64)],
    ) -> Result<usize, CoreError> {
        if edges.is_empty() {
            return Ok(0);
        }
        let mut ids: Vec<BallId> = Vec::with_capacity(edges.len() * 2);
        for (a, b, _) in edges {
            ids.push(*a);
            ids.push(*b);
        }
        let existing: std::collections::HashSet<BallId> = storage
            .get_balls(&ids)
            .await?
            .into_iter()
            .map(|b| b.id)
            .collect();

        let now = self.clock.now();

        // 条目 27：批量路径同样要先查已有边，否则同一对球会拿到多个 PipeId、
        // 元数据互相覆盖。一次加载所有端点的 1 跳邻域，避免逐条查询。
        let mut uniq = ids.clone();
        uniq.sort();
        uniq.dedup();
        let mut known: std::collections::HashMap<(BallId, BallId), Pipe> = storage
            .load_subgraph(&uniq, 1)
            .await?
            .pipes
            .into_iter()
            .map(|p| ((p.a, p.b), p))
            .collect();

        let mut tx = storage
            .begin_transaction()
            .await?;
        let mut written = 0usize;
        for (a, b, weight) in edges {
            if a == b || !existing.contains(a) || !existing.contains(b) {
                continue;
            }
            let (lo, hi) = if a < b { (*a, *b) } else { (*b, *a) };
            let clamped = weight.clamp(
                0.0,
                self.config
                    .pipe_thickness_ceiling,
            );

            if let Some(prev) = known.get(&(lo, hi)) {
                if clamped > prev.pipe_base_thickness {
                    let mut updated = prev.clone();
                    updated.pipe_base_thickness = clamped;
                    tx.upsert_pipe(&updated).await?;
                    known.insert((lo, hi), updated);
                    written += 1;
                }
                continue;
            }

            let id = storage
                .allocate_pipe_id()
                .await?;
            let pipe = Pipe {
                id,
                a: lo,
                b: hi,
                pipe_base_thickness: clamped,
                pipe_stability: 3.0,
                last_blocked_at: None,
                blocked_pass_count_stored: 0,
                last_flowed: now,
                source: PipeSource::Manual,
                status: PipeStatus::Active,
                revision: 0,
            };
            tx.upsert_pipe(&pipe).await?;
            known.insert((lo, hi), pipe);
            written += 1;
        }
        tx.commit().await?;
        Ok(written)
    }

    /// 读单个球
    pub async fn get_ball(&self, storage: &dyn StorageBackend, id: BallId) -> Result<Option<Ball>, CoreError> {
        Ok(storage.get_ball(id).await?)
    }

    /// 按状态列球
    pub async fn list_balls(
        &self,
        storage: &dyn StorageBackend,
        status: Option<BallStatus>,
    ) -> Result<Vec<Ball>, CoreError> {
        Ok(storage
            .list_balls(status)
            .await?)
    }

    /// 列出全部管道
    pub async fn list_pipes(&self, storage: &dyn StorageBackend) -> Result<Vec<Pipe>, CoreError> {
        Ok(storage.list_pipes().await?)
    }

    /// 改球状态
    pub async fn set_ball_status(
        &self,
        storage: &dyn StorageBackend,
        id: BallId,
        status: BallStatus,
    ) -> Result<(), CoreError> {
        let mut tx = storage
            .begin_transaction()
            .await?;
        tx.update_ball_status(id, status)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 统计
    pub async fn stats(&self, storage: &dyn StorageBackend) -> Result<CoreStats, CoreError> {
        let active = storage
            .list_balls(Some(BallStatus::Active))
            .await?;
        let archived = storage
            .list_balls(Some(BallStatus::Archived))
            .await?;
        Ok(CoreStats {
            active_balls: active.len(),
            archived_balls: archived.len(),
            embedding_dim: self.embedding_dimension(),
        })
    }

    /// 离线合并扫描：把历史遗留的近似副本合成一个球（`docs/32` §6）
    ///
    /// 与 `archive_sweep` 对称：都是离线任务，都由 CLI / 定时器驱动。
    /// 见 `merge::sweep` 的算法说明。
    pub async fn merge_sweep(&self, storage: &dyn StorageBackend) -> Result<merge::MergeReport, CoreError> {
        merge::sweep(storage, self.config.as_ref(), self.now()).await
    }

    /// 条目 35③：离线相似补边（孤岛补边 + 衰减管道加粗）
    ///
    /// 与 `merge_sweep` 是两条独立的离线任务：合并减少球数，补边增加边数。
    /// 都按 `offline_max_balls` 限制单轮扫描量。
    pub async fn similarity_sweep(
        &self,
        storage: &dyn StorageBackend,
    ) -> Result<merge::SimilaritySweepReport, CoreError> {
        merge::similarity_sweep(self, storage).await
    }

    /// 归档扫描：把长期未注水且已衰减的活跃球移出主图
    pub async fn archive_sweep(&self, storage: &dyn StorageBackend) -> Result<ArchiveReport, CoreError> {
        let now = self.now();
        let cfg = self.config.as_ref();
        let active = storage
            .list_balls(Some(BallStatus::Active))
            .await?;

        let mut victims: Vec<BallId> = active
            .iter()
            .filter(|b| {
                let idle_days = (now - b.last_watered)
                    .num_seconds()
                    .max(0) as f64
                    / 86_400.0;
                idle_days > cfg.archive_inactive_days
                    && b.size_effective(now, cfg.ball_stability_decay_days) < cfg.archive_size_threshold
            })
            .map(|b| b.id)
            .collect();

        let remaining = active
            .len()
            .saturating_sub(victims.len());
        if remaining > cfg.max_active_balls {
            let mut rest: Vec<&Ball> = active
                .iter()
                .filter(|b| !victims.contains(&b.id))
                .collect();
            rest.sort_by(|a, b| {
                a.size_effective(now, cfg.ball_stability_decay_days)
                    .partial_cmp(&b.size_effective(now, cfg.ball_stability_decay_days))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.id.cmp(&b.id))
            });
            let need = remaining - cfg.max_active_balls;
            victims.extend(
                rest.into_iter()
                    .take(need)
                    .map(|b| b.id),
            );
        }

        // 条目 43：管道归档与球同构——`last_flowed` + `w_eff` 两个条件同时满足
        let pipe_victims: Vec<Pipe> = storage
            .list_pipes()
            .await?
            .into_iter()
            .filter(|p| {
                p.status == PipeStatus::Active
                    && (now - p.last_flowed)
                        .num_seconds()
                        .max(0) as f64
                        / 86_400.0
                        > cfg.pipe_archive_inactive_days
                    && p.effective_thickness(now) < cfg.pipe_archive_thickness_threshold
            })
            .collect();

        if victims.is_empty() && pipe_victims.is_empty() {
            return Ok(ArchiveReport::default());
        }

        let mut tx = storage
            .begin_transaction()
            .await?;
        for id in &victims {
            tx.update_ball_status(*id, BallStatus::Archived)
                .await?;
        }
        for mut pipe in pipe_victims.iter().cloned() {
            pipe.status = PipeStatus::Archived;
            tx.upsert_pipe(&pipe).await?;
        }
        tx.commit().await?;

        Ok(ArchiveReport {
            archived: victims.len(),
            woken: 0,
            archived_pipes: pipe_victims.len(),
        })
    }

    /// 唤醒归档球
    pub async fn wake_archived(&self, storage: &dyn StorageBackend, ids: &[BallId]) -> Result<usize, CoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let archived: Vec<dayu_domain::types::Ball> = storage
            .get_balls(ids)
            .await?
            .into_iter()
            .filter(|b| b.status == BallStatus::Archived)
            .collect();
        if archived.is_empty() {
            return Ok(0);
        }
        // 唤醒必须同时重置 `last_watered`。
        //
        // 只改 status 的话，球的 `idle_days` 仍按归档前的天数算，
        // `size_effective = size × exp(-idle/S)` 依旧接近 0——状态回到 Active，
        // 但在流动中释放不了补充，等于「醒了还是瘫着」。
        //
        // 只更新 `last_watered` 而不动 `size`：唤醒恢复的是**可提取性**，
        // 不是强度。强度要靠之后的真实注水。
        let now = self.clock.now();
        let count = archived.len();
        let mut tx = storage
            .begin_transaction()
            .await?;
        for mut ball in archived {
            ball.status = BallStatus::Active;
            ball.last_watered = now;
            tx.upsert_ball(&ball).await?;
        }
        tx.commit().await?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayu_storage::testing::{seed, temp_store};
    use dayu_testkit::*;
    #[cfg(feature = "onnx")]
    use std::sync::LazyLock;

    // ============================================================
    // 全局单例：ort 只允许一个 Environment per process
    // ============================================================

    /// 全局嵌入后端（真模型），进程内只加载一次。
    ///
    /// 模型缺失**直接 panic**，不跳过：跳过会让 ONNX 测试在缺模型时静默变绿。
    /// 详见 `dayu_testkit::require_onnx_model_paths` 的注释。
    #[cfg(feature = "onnx")]
    static GLOBAL_EMBEDDING: LazyLock<Arc<dyn EmbeddingBackend>> = LazyLock::new(|| {
        // 必须在任何 ort 调用之前：系统 PATH 里那个旧 onnxruntime.dll 会先被找到
        dayu_testkit::ensure_ort_dylib();

        let (model_path, tokenizer_path) = dayu_testkit::require_onnx_model_paths();
        let backend =
            dayu_embedding::OrtEmbeddingBackend::load(&model_path, &tokenizer_path, 512).expect("ONNX 模型加载失败");
        Arc::new(backend) as Arc<dyn EmbeddingBackend>
    });

    #[cfg(feature = "onnx")]
    fn ort_backend() -> Arc<dyn EmbeddingBackend> {
        GLOBAL_EMBEDDING.clone()
    }

    #[cfg(feature = "onnx")]
    fn make_ort_core() -> DayuCore {
        DayuCore::new(Arc::new(Config::default()), ort_backend()).expect("DayuCore::new 应成功")
    }

    // ============================================================
    // 测试后端：确定性哈希向量，不依赖模型文件与 ONNX Runtime
    // ============================================================

    /// 确定性嵌入后端（同文本→同向量，不同文本→近似正交）
    /// 方向互不相同的测试向量：第 `idx` 个基向量（余弦 = 0）
    ///
    /// 不能用 `vec![0.1; 512]` 之类的常量向量——它们彼此余弦为 1.0，
    /// 会被写入端兜底合并成同一个球（`docs/32` §6）。
    fn basis_embedding(idx: usize) -> Vec<f32> {
        let mut v = vec![0.0_f32; 512];
        v[idx % 512] = 1.0;
        v
    }

    fn test_backend() -> Arc<dyn EmbeddingBackend> {
        Arc::new(dayu_embedding::TestEmbeddingBackend::new(512))
    }

    /// 不需要真实语义的用例统一用这个构造
    fn test_core() -> DayuCore {
        DayuCore::new(Arc::new(Config::default()), test_backend())
            .expect("DayuCore::new with test backend should succeed")
    }

    // ============================================================
    // 基础 recall 测试（需要 ONNX）
    // ============================================================

    #[cfg(feature = "onnx")]
    #[tokio::test]
    async fn dayu_core_recall_returns_blocks() {
        let store = temp_store();
        let core = make_ort_core();

        // 用真实嵌入建球
        let emb_a = core
            .embed_text("Rust的所有权系统保证内存安全")
            .await
            .unwrap();
        let emb_b = core
            .embed_text("Python的装饰器是一种高阶函数")
            .await
            .unwrap();
        let emb_c = core
            .embed_text("Rust的借用和生命周期机制")
            .await
            .unwrap();

        let a = core
            .create_ball(&store, "Rust所有权", &emb_a)
            .await
            .unwrap();
        let b = core
            .create_ball(&store, "Python装饰器", &emb_b)
            .await
            .unwrap();
        let c = core
            .create_ball(&store, "Rust借用生命周期", &emb_c)
            .await
            .unwrap();

        core.link_balls(&store, a, b, 0.3)
            .await
            .unwrap();
        core.link_balls(&store, a, c, 0.8)
            .await
            .unwrap();
        core.link_balls(&store, c, b, 0.2)
            .await
            .unwrap();

        let query_emb = core
            .embed_text("Rust的内存管理机制")
            .await
            .unwrap();
        let blocks = core
            .recall(&store, &query_emb)
            .await
            .unwrap();
        assert!(!blocks.is_empty(), "recall should return injection blocks");
    }

    #[cfg(feature = "onnx")]
    #[tokio::test]
    async fn dayu_core_with_constant_loss_model() {
        let store = temp_store();
        let config = Arc::new(Config::default());
        let loss_model: Arc<dyn LossModel> = Arc::new(dayu_flow::loss::ConstantLossModel);
        let backend = ort_backend();
        let core = DayuCore::with_loss_model(config, backend, loss_model).unwrap();

        let emb = core
            .embed_text("测试内容")
            .await
            .unwrap();
        core.create_ball(&store, "测试", &emb)
            .await
            .unwrap();

        let query_emb = core
            .embed_text("测试查询")
            .await
            .unwrap();
        let blocks = core
            .recall(&store, &query_emb)
            .await
            .unwrap();
        assert!(!blocks.is_empty(), "constant loss model should still produce blocks");
    }

    // ============================================================
    // 维度校验（不需要 ONNX，用 config 直接测）
    // ============================================================

    #[tokio::test]
    async fn dimension_mismatch_rejected() {
        // 后端实际 512 维，config 期望 384 维 → 构造阶段就应报错
        let cfg = Config {
            embedding_dim: Some(384),
            ..Config::default()
        };
        let err = match DayuCore::new(Arc::new(cfg), test_backend()) {
            Ok(_) => panic!("维度不匹配时构造应失败"),
            Err(e) => e,
        };
        assert!(matches!(err, CoreError::Config(_)), "维度不匹配应返回 CoreError::Config，实得 {err:?}");

        // config 不指定维度时不校验，以后端为准
        let cfg = Config {
            embedding_dim: None,
            ..Config::default()
        };
        let core = DayuCore::new(Arc::new(cfg), test_backend()).unwrap();
        assert_eq!(core.embedding_dimension(), 512);
    }

    // ============================================================
    // 归档 / 唤醒（不需要嵌入后端，只测存储逻辑）
    // ============================================================

    fn idle_ball(id: u64, size: f64, stability: f64, days: i64) -> dayu_domain::types::Ball {
        let mut b = sample_ball(id, size, vec![0.1; 512]);
        b.ball_stability = stability;
        b.last_watered = chrono::Utc::now() - chrono::Duration::days(days);
        b
    }

    /// 创建一个最小 DayuCore 用于归档测试（无需真实模型）
    fn archive_test_core() -> DayuCore {
        test_core()
    }

    #[tokio::test]
    async fn archive_sweep_archives_only_idle_and_decayed() {
        let core = archive_test_core();
        let store = temp_store();
        seed(
            &store,
            vec![
                idle_ball(1, 0.05, 7.0, 200),
                // S=100：同样 100 天不注水，但抗遗忘能力强得多，不该归档
                idle_ball(2, 9.0, 100.0, 100),
                idle_ball(3, 0.05, 7.0, 0),
            ],
            vec![],
        )
        .await;

        let report = core
            .archive_sweep(&store)
            .await
            .unwrap();
        assert_eq!(report.archived, 1);
        assert_eq!(
            store
                .get_ball(BallId(1))
                .await
                .unwrap()
                .unwrap()
                .status,
            BallStatus::Archived
        );
        assert_eq!(
            store
                .get_ball(BallId(2))
                .await
                .unwrap()
                .unwrap()
                .status,
            BallStatus::Active
        );
    }

    #[tokio::test]
    async fn archive_sweep_enforces_active_cap_by_weakest_first() {
        let cfg = Config {
            max_active_balls: 1,
            ..Config::default()
        };
        let config = Arc::new(cfg);
        let core = DayuCore::new(config, test_backend()).unwrap();
        let store = temp_store();
        seed(&store, vec![idle_ball(1, 1.0, 30.0, 0), idle_ball(2, 5.0, 30.0, 0), idle_ball(3, 9.0, 30.0, 0)], vec![])
            .await;

        let report = core
            .archive_sweep(&store)
            .await
            .unwrap();
        assert_eq!(report.archived, 2, "超出上限的 2 个应被强制归档");
        let active: Vec<u64> = store
            .list_balls(Some(BallStatus::Active))
            .await
            .unwrap()
            .iter()
            .map(|b| b.id.0)
            .collect();
        assert_eq!(active, vec![3], "应保留最强的球");
    }

    /// 归档扫描必须用注入的时钟——否则无法测「未来」
    ///
    /// 之前 `archive_sweep` 用 `chrono::Utc::now()` 硬编码，测试只能靠
    /// 把 `last_watered` 改成过去时间来模拟；注入 `MockClock` 后可以直接
    /// 把时钟拨到未来。
    #[tokio::test]
    async fn archive_sweep_uses_injected_clock() {
        use dayu_domain::traits::MockClock;

        let clock = Arc::new(MockClock::new());
        let t0 = chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        clock.set(t0);

        let core = DayuCore::new(Arc::new(Config::default()), test_backend())
            .unwrap()
            .with_clock(clock.clone());
        let store = temp_store();

        // 球 1：S=7 天，抗遗忘弱
        let mut weak = sample_ball(1, 0.05, vec![0.1; 512]);
        weak.ball_stability = 7.0;
        weak.last_watered = t0;
        // 球 2：S=100 天，抗遗忘强
        let mut strong = sample_ball(2, 9.0, vec![0.1; 512]);
        strong.ball_stability = 100.0;
        strong.last_watered = t0;
        seed(&store, vec![weak, strong], vec![]).await;

        // t0 时两个都刚注水，不该归档
        let at_t0 = core
            .archive_sweep(&store)
            .await
            .unwrap();
        assert_eq!(at_t0.archived, 0, "刚注水的球不该归档");

        // 拨到 200 天后：弱球应归档，强球存活
        clock.set(t0 + chrono::Duration::days(200));
        let later = core
            .archive_sweep(&store)
            .await
            .unwrap();
        assert_eq!(later.archived, 1, "只有弱球应被归档");
        assert_eq!(
            store
                .get_ball(BallId(1))
                .await
                .unwrap()
                .unwrap()
                .status,
            BallStatus::Archived
        );
        assert_eq!(
            store
                .get_ball(BallId(2))
                .await
                .unwrap()
                .unwrap()
                .status,
            BallStatus::Active
        );
    }

    /// 方案 7 假设验证：size 小的球是否更快被归档
    ///
    /// 默认 `archive_size_threshold = 0.2`、`archive_inactive_days = 90`、
    /// `ball_stability_decay_days = 365`。90 天不注水时
    /// `size_effective = size × exp(-90/365) ≈ size × 0.781`，
    /// 归档临界点约在 `size = 0.2 / 0.781 ≈ 0.256`。
    ///
    /// 这决定了「按长度给 size」的长度分档该给到多少才有效。
    #[tokio::test]
    async fn archive_threshold_sweep_by_size() {
        use dayu_domain::traits::MockClock;

        let clock = Arc::new(MockClock::new());
        let t0 = chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        clock.set(t0);

        let core = DayuCore::new(Arc::new(Config::default()), test_backend())
            .unwrap()
            .with_clock(clock.clone());
        let store = temp_store();

        // size 从 0.10 到 0.60，步长 0.05，共 11 个球
        let sizes: Vec<f64> = (0..11).map(|i| 0.10 + i as f64 * 0.05).collect();
        let balls: Vec<_> = sizes
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let mut b = sample_ball(i as u64 + 1, s, vec![0.1; 512]);
                b.ball_stability = 365.0;
                b.last_watered = t0;
                b
            })
            .collect();
        seed(&store, balls, vec![]).await;

        // `archive_inactive_days` 是严格大于，拨到 91 天才越过阈值
        clock.set(t0 + chrono::Duration::days(91));
        let report = core
            .archive_sweep(&store)
            .await
            .unwrap();

        let mut archived = Vec::new();
        let mut survived = Vec::new();
        for (i, &s) in sizes.iter().enumerate() {
            let b = store
                .get_ball(BallId(i as u64 + 1))
                .await
                .unwrap()
                .unwrap();
            if b.status == BallStatus::Archived {
                archived.push(s);
            } else {
                survived.push(s);
            }
        }

        assert_eq!(report.archived, archived.len());
        eprintln!(
            "91 天后归档的 size: {archived:?}\n存活的 size: {survived:?}\n临界点: {}",
            archived
                .iter()
                .cloned()
                .fold(f64::MIN, f64::max)
        );
        // 归档的必须全部是小的，存活的必须全部是大的（单调性）
        assert!(
            archived
                .iter()
                .cloned()
                .fold(f64::MIN, f64::max)
                < survived
                    .iter()
                    .cloned()
                    .fold(f64::MAX, f64::min),
            "归档/存活不应交错：archived={archived:?} survived={survived:?}"
        );
        // 临界点落在 0.25–0.30 之间
        let cutoff = archived
            .iter()
            .cloned()
            .fold(f64::MIN, f64::max);
        assert!(
            (0.25..=0.30).contains(&cutoff),
            "90 天归档临界点应在 0.25–0.30，实际 {cutoff}"
        );
    }

    /// 方案 7 假设验证：不同 size 的球活多久
    ///
    /// size ≤ `archive_size_threshold`（0.2）时，`size_effective` 恒低于阈值，
    /// 只要 idle > 90 天就归档。size 越大，需要越久才能衰减到 0.2 以下。
    #[tokio::test]
    async fn archive_time_to_live_scales_with_size() {
        use dayu_domain::traits::MockClock;

        let t0 = chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        // 测一个 size 在指定天数后是否会被归档
        async fn archived_after(
            t0: chrono::DateTime<chrono::Utc>,
            size: f64,
            days: i64,
        ) -> bool {
            let clock = Arc::new(MockClock::new());
            clock.set(t0);
            let core = DayuCore::new(Arc::new(Config::default()), test_backend())
                .unwrap()
                .with_clock(clock.clone());
            let store = temp_store();
            let mut b = sample_ball(1, size, vec![0.1; 512]);
            b.ball_stability = 365.0;
            b.last_watered = t0;
            seed(&store, vec![b], vec![]).await;
            clock.set(t0 + chrono::Duration::days(days));
            core.archive_sweep(&store)
                .await
                .unwrap()
                .archived
                == 1
        }

        // size 0.1 < 阈值 0.2：90 天一到就归档
        assert!(archived_after(t0, 0.1, 91).await, "size 0.1 应 91 天归档");
        assert!(!archived_after(t0, 0.1, 89).await, "size 0.1 不该 89 天归档");

        // size 0.6：0.6 × exp(-d/365) < 0.2 → d > 365 × ln(3) ≈ 401
        assert!(!archived_after(t0, 0.6, 90).await, "size 0.6 不该 90 天归档");
        assert!(archived_after(t0, 0.6, 410).await, "size 0.6 应 410 天归档");
    }

    #[tokio::test]
    async fn wake_archived_flips_only_archived_balls() {
        let core = archive_test_core();
        let store = temp_store();
        let mut archived = sample_ball(1, 1.0, vec![0.1; 512]);
        archived.status = BallStatus::Archived;
        let active = sample_ball(2, 1.0, vec![0.1; 512]);
        seed(&store, vec![archived, active], vec![]).await;

        let woken = core
            .wake_archived(&store, &[BallId(1), BallId(2)])
            .await
            .unwrap();
        assert_eq!(woken, 1, "只有归档球被翻转");
        assert_eq!(
            store
                .get_ball(BallId(1))
                .await
                .unwrap()
                .unwrap()
                .status,
            BallStatus::Active
        );
    }

    /// 归档不销毁：唤醒后 size / stability 原样保留
    ///
    /// 条目 88 说归档是「降可提取性」不是「删除」。如果唤醒把 size 清零，
    /// 那归档就等于静默删除——用户想起一件旧事，发现它变得和新记忆一样轻。
    #[tokio::test]
    async fn wake_preserves_size_and_stability() {
        let core = archive_test_core();
        let store = temp_store();
        let mut b = sample_ball(1, 7.5, vec![0.1; 512]);
        b.status = BallStatus::Archived;
        b.ball_stability = 42.0;
        b.last_watered = chrono::Utc::now() - chrono::Duration::days(120);
        seed(&store, vec![b.clone()], vec![]).await;

        let woken = core
            .wake_archived(&store, &[BallId(1)])
            .await
            .unwrap();
        assert_eq!(woken, 1);

        let after = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, BallStatus::Active);
        assert!((after.ball_stored_size - 7.5).abs() < 1e-9, "唤醒不该动 size：{}", after.ball_stored_size);
        assert!((after.ball_stability - 42.0).abs() < 1e-9, "唤醒不该动 stability：{}", after.ball_stability);
        assert!(after.last_watered > b.last_watered, "唤醒必须重置 last_watered");
    }

    /// 唤醒要真正恢复可提取性，不能只翻状态位
    ///
    /// 只改 status 时，`size_effective` 仍按 120 天前的 idle 算，
    /// 球虽然回到 Active，在流动里却释放不了补充——「醒了还是瘫着」。
    #[tokio::test]
    async fn wake_restores_effective_size() {
        let core = archive_test_core();
        let store = temp_store();
        let mut b = sample_ball(1, 8.0, vec![0.1; 512]);
        b.status = BallStatus::Archived;
        b.ball_stability = 10.0;
        b.last_watered = chrono::Utc::now() - chrono::Duration::days(120);
        seed(&store, vec![b], vec![]).await;

        let now = chrono::Utc::now();
        let eff_before = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap()
            .size_effective(now, 30.0);
        assert!(eff_before < 0.01, "120 天没注水应几乎归零：{eff_before}");

        core.wake_archived(&store, &[BallId(1)])
            .await
            .unwrap();

        let eff_after = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap()
            .size_effective(now, 30.0);
        assert!(eff_after > 7.99, "唤醒后有效大小应恢复：{eff_before} → {eff_after}");
    }

    #[tokio::test]
    async fn recall_wakes_archived_start_ball() {
        let core = archive_test_core();
        let store = temp_store();
        let mut ball = sample_ball(1, 5.0, vec![0.1; 512]);
        ball.status = BallStatus::Archived;
        seed(&store, vec![ball], vec![]).await;

        let _ = core
            .recall(&store, &vec![0.1f32; 512])
            .await
            .unwrap();

        assert_eq!(
            store
                .get_ball(BallId(1))
                .await
                .unwrap()
                .unwrap()
                .status,
            BallStatus::Active,
            "被检索命中的归档球应直接翻回 Active（无临时态）"
        );
    }

    // ============================================================
    // 对外 API
    // ============================================================

    #[tokio::test]
    async fn create_ball_writes_content_and_allocates_ids() {
        let core = archive_test_core();
        let store = temp_store();

        let a = core
            .create_ball(&store, "第一件事", &basis_embedding(0))
            .await
            .unwrap();
        let b = core
            .create_ball(&store, "第二件事", &basis_embedding(1))
            .await
            .unwrap();
        assert_ne!(a, b, "ID 必须递增分配");

        let ball = store
            .get_ball(a)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ball.content_list.len(), 1);
        assert_eq!(ball.content_list[0].text, "第一件事");
        // 条目 16：所有新球初始大小都等于 size_init_min
        assert_eq!(ball.ball_stored_size, 0.1);
        assert_eq!(ball.status, BallStatus::Active);

        let other = store
            .get_ball(b)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(other.ball_stored_size, 0.1, "不同内容的新球初始一样大");
    }

    /// 条目 17：新球接图 —— 只连超阈值的前 Top-K，初始粗细 = 余弦 × factor
    #[tokio::test]
    async fn new_ball_links_top_k_above_threshold() {
        let core = archive_test_core();
        let store = temp_store();

        // 三个已有球与 query 的余弦：0.8 / 0.8 / 0.4（低于阈值 0.5）
        // 彼此之间余弦 0.28，不会被写入端兜底合并掉
        // 默认 store 是 512 维：只在前 3 维放分量，余弦等价于三维情形
        let basis = |x: f32, y: f32, z: f32| {
            let mut v = vec![0.0f32; 512];
            v[0] = x;
            v[1] = y;
            v[2] = z;
            v
        };
        let a = core
            .create_ball(&store, "近一", &basis(0.8, 0.6, 0.0))
            .await
            .unwrap();
        let b = core
            .create_ball(&store, "近二", &basis(0.8, -0.6, 0.0))
            .await
            .unwrap();
        let c = core
            .create_ball(&store, "远", &basis(0.4, 0.0, 0.9165))
            .await
            .unwrap();

        let new_id = core
            .create_ball(&store, "新球", &basis(1.0, 0.0, 0.0))
            .await
            .unwrap();

        let pipes = store
            .list_pipes()
            .await
            .unwrap();
        let mine: Vec<_> = pipes
            .iter()
            .filter(|p| p.a == new_id || p.b == new_id)
            .collect();
        assert_eq!(mine.len(), 2, "只连 Top-2");

        let others: Vec<_> = mine
            .iter()
            .map(|p| if p.a == new_id { p.b } else { p.a })
            .collect();
        assert!(others.contains(&a) && others.contains(&b), "应连两个近邻");
        assert!(!others.contains(&c), "余弦 0.4 < 阈值 0.5 的球不该被连");

        for p in &mine {
            assert_eq!(p.source, PipeSource::NewBall);
            assert!(
                (p.pipe_base_thickness - 0.8 * 0.5).abs() < 1e-6,
                "初始粗细应为 余弦 × new_pipe_initial_factor，实际 {}",
                p.pipe_base_thickness
            );
        }
    }

    #[tokio::test]
    async fn create_ball_with_source_persists_turn_id() {
        let core = archive_test_core();
        let store = temp_store();

        // 外部系统把「会话 + 回合」编码进 TurnId，需能原样读回（TriviumDB 重启后也在）
        let source = TurnId(r#"{"session_id":"s1","turn_idx":7}"#.to_string());
        let id = core
            .create_ball_with_source(&store, "用户说要去成都", &basis_embedding(0), source.clone())
            .await
            .unwrap();

        let ball = store
            .get_ball(id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ball.content_list[0].source, source, "来源回合必须随球落库");

        // create_ball 保持旧行为：来源为空串
        let plain = core
            .create_ball(&store, "无关的一句话", &basis_embedding(1))
            .await
            .unwrap();
        let plain_ball = store
            .get_ball(plain)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(plain_ball.content_list[0].source, TurnId(String::new()));
    }

    #[tokio::test]
    async fn create_turn_balls_batch_chains_same_session_only() {
        let core = archive_test_core();
        let store = temp_store();

        // 两条会话交错灌入：s1 三回合、s2 两回合
        let mk = |text: &'static str, sid: &'static str| NewBall {
            content: text,
            embedding: &[0.1; 512],
            size: 1.0,
            source: TurnId(sid.to_string()),
            chain_key: Some(sid.to_string()),
        };
        let items = vec![mk("s1-0", "s1"), mk("s2-0", "s2"), mk("s1-1", "s1"), mk("s2-1", "s2"), mk("s1-2", "s1")];

        let ids = core
            .create_turn_balls_batch(&store, &items, Some(0.5))
            .await
            .unwrap();
        assert_eq!(ids.len(), 5);

        let pipes = store
            .list_pipes()
            .await
            .unwrap();
        // 只有同 session 的相邻回合连边：s1 两条、s2 一条；跨会话不得连
        assert_eq!(pipes.len(), 3, "实际管道：{pipes:?}");
        let has = |a: BallId, b: BallId| {
            let (lo, hi) = if a < b { (a, b) } else { (b, a) };
            pipes
                .iter()
                .any(|p| p.a == lo && p.b == hi)
        };
        assert!(has(ids[0], ids[2]), "s1 的 0↔1 应连边");
        assert!(has(ids[2], ids[4]), "s1 的 1↔2 应连边");
        assert!(has(ids[1], ids[3]), "s2 的 0↔1 应连边");
        assert!(!has(ids[0], ids[1]), "不同会话不得连边");
        assert!(
            pipes
                .iter()
                .all(|p| (p.pipe_base_thickness - 0.5).abs() < 1e-9),
            "管道粗细应等于 link_weight"
        );

        // link_weight = None：只建球不建边
        let store2 = temp_store();
        core.create_turn_balls_batch(&store2, &items, None)
            .await
            .unwrap();
        assert!(
            store2
                .list_pipes()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn link_balls_rejects_self_and_missing() {
        let core = archive_test_core();
        let store = temp_store();
        let a = core
            .create_ball(&store, "A", &basis_embedding(0))
            .await
            .unwrap();

        assert!(
            core.link_balls(&store, a, a, 0.5)
                .await
                .is_err(),
            "自连应报错"
        );
        assert!(
            core.link_balls(&store, a, BallId(999), 0.5)
                .await
                .is_err(),
            "球不存在应报错"
        );
    }

    #[tokio::test]
    async fn link_balls_creates_pipe_with_clamped_weight() {
        let core = archive_test_core();
        let store = temp_store();
        let a = core
            .create_ball(&store, "A", &basis_embedding(0))
            .await
            .unwrap();
        let b = core
            .create_ball(&store, "B", &basis_embedding(1))
            .await
            .unwrap();

        let pid = core
            .link_balls(&store, b, a, 5.0)
            .await
            .unwrap();
        let sub = store
            .load_subgraph(&[a], 1)
            .await
            .unwrap();
        let pipe = sub
            .pipes
            .iter()
            .find(|p| p.id == pid)
            .expect("管道应存在");
        assert_eq!(pipe.pipe_base_thickness, 1.0, "粗细应夹到 pipe_thickness_ceiling");
        assert_eq!((pipe.a, pipe.b), (a, b), "端点应规范化成 (min, max)");
        assert_eq!(pipe.source, PipeSource::Manual);
    }

    /// 条目 27「唯一性约束」：同一对球只能有一条管道
    ///
    /// triviumdb 的 edge 按 `(src, dst, label)` 唯一，数据层不会出现两条边；
    /// 但应用层若每次 allocate 新 PipeId，旧 id 就指向不存在的边，
    /// 且 upsert 会整份覆盖 metadata、丢掉 blocked 计数。
    #[tokio::test]
    async fn link_balls_reuses_existing_pipe() {
        let core = archive_test_core();
        let store = temp_store();
        let a = core
            .create_ball(&store, "A", &basis_embedding(0))
            .await
            .unwrap();
        let b = core
            .create_ball(&store, "B", &basis_embedding(1))
            .await
            .unwrap();

        let first = core
            .link_balls(&store, a, b, 0.3)
            .await
            .unwrap();

        // 反向再建一条更粗的：必须复用同一个 PipeId，粗细取 max
        let second = core
            .link_balls(&store, b, a, 0.5)
            .await
            .unwrap();
        assert_eq!(first, second, "同一对球必须复用同一个 PipeId");

        let pipes = store
            .list_pipes()
            .await
            .unwrap();
        assert_eq!(pipes.len(), 1, "库里只能有一条边，实际 {} 条", pipes.len());
        assert!(
            (pipes[0].pipe_base_thickness - 0.5).abs() < 1e-9,
            "粗细应取 max = 0.5，实际 {}",
            pipes[0].pipe_base_thickness
        );

        // 再建一条更细的：不能把已有的粗边降回去
        let third = core
            .link_balls(&store, a, b, 0.1)
            .await
            .unwrap();
        assert_eq!(third, first);
        let pipes = store
            .list_pipes()
            .await
            .unwrap();
        assert_eq!(pipes.len(), 1);
        assert!(
            (pipes[0].pipe_base_thickness - 0.5).abs() < 1e-9,
            "细边不能覆盖粗边，实际 {}",
            pipes[0].pipe_base_thickness
        );
    }

    #[tokio::test]
    async fn recall_multi_returns_blocks_for_two_sources() {
        let core = archive_test_core();
        let store = temp_store();
        let qa = vec![0.1f32; 512];
        let qb = vec![0.2f32; 512];
        core.create_ball(&store, "关于 A", &qa)
            .await
            .unwrap();
        core.create_ball(&store, "关于 B", &qb)
            .await
            .unwrap();

        let blocks = core
            .recall_multi(&store, &[&qa, &qb])
            .await
            .unwrap();
        assert!(!blocks.is_empty(), "多源回忆应返回注入块");
    }

    #[tokio::test]
    async fn stats_counts_active_and_archived() {
        let core = archive_test_core();
        let store = temp_store();
        let a = core
            .create_ball(&store, "A", &basis_embedding(0))
            .await
            .unwrap();
        let b = core
            .create_ball(&store, "B", &basis_embedding(1))
            .await
            .unwrap();
        core.set_ball_status(&store, b, BallStatus::Archived)
            .await
            .unwrap();

        let stats = core
            .stats(&store)
            .await
            .unwrap();
        assert_eq!(stats.active_balls, 1);
        assert_eq!(stats.archived_balls, 1);

        assert_eq!(
            core.list_balls(&store, Some(BallStatus::Active))
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            core.get_ball(&store, a)
                .await
                .unwrap()
                .is_some()
        );
    }
}
