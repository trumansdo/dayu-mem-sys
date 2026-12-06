//! 系统配置

use super::enums::{BackendKind, InjectionMode, SplitMode};
use serde::{Deserialize, Serialize};

/// GPU 卸载策略
///
/// 为什么不是 `Option<u32>`：`None` 到底表示「按编译特性自动」还是「不卸载」，
/// 读者必须翻 `model_params` 才能确认。把这句话写进类型名。
///
/// toml 侧仍然只写数字或省略：
///
/// ```toml
/// embedding_gpu_layers = 24   # → Count(24)
/// # 省略                       # → Auto
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuLayers {
    /// 按编译特性自动：`gguf-cuda` 全部卸载，`gguf` 纯 CPU
    #[default]
    Auto,
    /// 指定层数；`0` = 强制纯 CPU
    Count(u32),
}

impl GpuLayers {
    /// 是否处于自动模式（序列化时据此省略字段）
    pub fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }

    /// 解析成 llama.cpp 需要的层数
    ///
    /// `cuda` 为真时 `Auto` 取 `u32::MAX`（全部卸载），否则取 `0`（纯 CPU）。
    pub fn resolve(self, cuda: bool) -> u32 {
        match self {
            Self::Auto => {
                if cuda {
                    u32::MAX
                } else {
                    0
                }
            }
            Self::Count(n) => n,
        }
    }
}

impl Serialize for GpuLayers {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Auto => s.serialize_none(),
            Self::Count(n) => s.serialize_some(n),
        }
    }
}

impl<'de> Deserialize<'de> for GpuLayers {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Option::<u32>::deserialize(d)? {
            Some(n) => Self::Count(n),
            None => Self::Auto,
        })
    }
}

/// 系统配置（流动 + 结算 + 注入参数）
///
/// `#[serde(default)]`：任何缺失字段均回落到 `Default`，
/// 新增配置项不会让旧配置文件加载失败。
///
/// # 加字段时必须做的事
///
/// `config/default.toml` 是本结构体（含所有子结构体）的**全量清单**。
/// 在这里加一个字段，就必须同步在那边加一行，否则
/// `crates/dayu-config/tests/default_toml.rs::matches_default` 会红。
/// 改默认值同理——那个测试逐字段比对两边。
///
/// 这不是形式主义：`content_list_max` 曾经被硬编码成 100 而文档写 5，
/// 两者分叉了半年没人发现，因为没有任何机制在比对「文档/配置」与「代码」。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    // --- 流动参数 ---
    /// 最大流动深度（跳数）
    pub max_flow_depth: usize,
    /// 最大点亮球数（安全阀）
    pub max_lit_ball_count: usize,
    /// 起始球最大数量
    ///
    /// **默认 6**。实测（2026-12-02，pi-1-month 前 300 轮，`test/artifacts/exp/ANALYSIS.md`）：
    /// 3 会漏掉关键上下文——「工具栏的快捷和弦大小再大个 1/3」只召回和弦逻辑，
    /// 漏了「字体大小 10px→20px」的前序改动；「确认合并了就删除乱码文件」
    /// 漏了「docs 里还有 1 个乱码文件，内容唯一不能删」这个决定动作该不该做的判断。
    /// 6 两者都召回。代价是平均注入从 1522 降到 1214 字符（多起点竞争同一份预算）。
    pub start_top_n: usize,
    /// 起始球相似度阈值
    pub start_ball_threshold: f64,
    /// 起始球相似度下限（相对值）：`cos ≥ 最佳命中 × 此值` 才可作为起始球
    ///
    /// 绝对阈值 `start_ball_threshold` 在球数上万时失效——总会有几个球
    /// 余弦超过 0.3，导致起始球数量与图规模正相关。相对阈值让起始球
    /// 数量只取决于「与最佳命中的接近程度」，与图规模无关。
    pub start_ball_relative_threshold: f64,
    /// 起始球保底补足：相对阈值过滤后不足 `start_top_n` 个时，按分数从候选池补足
    ///
    /// **默认关**。
    ///
    /// 为什么需要：`fetch_n = start_top_n × 4` 的候选池与库规模无关，但候选池里
    /// 的**分数分布**与库规模强相关——大库里 top-24 的分数陡（第 6 名可能只有
    /// 最高分的 0.6 倍），小库里平。同一个 `relative_threshold = 0.85` 在小库上
    /// 几乎不起作用，在大库上变成硬性上限，`start_top_n` 配了 6 却只能拿到 1-2 个。
    ///
    /// 开启后表达的是「`start_top_n` 是承诺而不是愿望」：配了 6 就该拿到 6 个。
    /// 补足的球仍受绝对阈值 `start_ball_threshold` 约束，不会把纯噪声拉进来。
    ///
    /// 默认关的理由：补进来的球可能只是「勉强相关」，在小库上反而是噪声。
    /// 用户在大库上发现「调 start_top_n 没效果」时再打开。
    pub start_ball_fill_to_top_n: bool,
    /// 起始球去重阈值：候选与已选起始球的余弦 ≥ 此值时视为同一条记忆，跳过
    ///
    /// 为什么需要：`start_top_n` 的预算会被「同一句话的不同写法」吃光。
    /// 实测（Qwen3-Embedding-4B）：加口语前缀的副本 0.969，口语/书面同义 0.976，
    /// 而**语义反转**（喜欢/不喜欢）也有 0.828 —— 余弦分辨不了否定。
    /// 所以阈值必须卡在 0.95 附近：只去掉肉眼可辨的同一句，同义改写交给离线合并。
    ///
    /// `0.0` 关闭去重。
    pub start_dedupe_threshold: f64,
    /// 基础注水量
    ///
    /// 注意：注水量守恒——总量固定按余弦分给各起始球。
    /// 起始球去重后球数减少，单个起始球分到的水会变多，扩散会变强，
    /// 因此调整 `start_dedupe_threshold` 时需同步重调此值。
    pub total_water_budget: f64,
    /// 球自身补充比例
    pub supplement_ratio: f64,
    /// 补充上限：补充量 ≤ 扣损前水量 × 此值
    pub max_supplement_ratio: f64,
    /// 补充资格阈值：`cos(原始查询, 球)` 超过此值才释放补充（流动阶段逐跳用原始查询嵌入）
    pub supplement_threshold: f64,
    /// 多出边水量分配模式：`Weighted`（按 `1 + w` 加权，默认）/ `Equal`（平均，仅对照实验）
    pub split_mode: SplitMode,
    /// 路径长度折扣：每跳衰减比例
    pub discount_per_hop: f64,
    /// 路径长度折扣下限（最远路径也保留此比例）
    pub min_discount: f64,
    /// 强线索阈值（docs/03 §5.4）
    ///
    /// **尚未接入**：需要“用户明确指向某段记忆”这一独立信号，
    /// 当前 API 只有 `significance`（记忆价值），语义不同，不能复用。
    /// 待判别器/上层提供线索信号后再接入 `propagate` 的注水段。
    pub strong_cue_threshold: f64,
    /// 强线索放大倍数（同上，尚未接入）
    pub strong_cue_multiplier: f64,
    /// 注入排序指数 a：`score = sim^a × (size_eff/ceiling)^b`（docs/03 §7.4）
    pub sort_exponent_a: f64,
    /// 注入排序指数 b：默认 0（只看相关性，大小已通过补充影响流动）
    pub sort_exponent_b: f64,
    /// 饱和增长指数 gamma：增量 × (1 - size/ceiling)^gamma（docs/03 §2.4）
    pub size_saturation_gamma: f64,
    /// 被挡一次，下次有效阻力降低的比例（docs/03 §3.5）
    pub blocked_discount: f64,
    /// 被挡次数的计入上限（最多降低 50% 阻力）
    pub blocked_cap: f64,
    /// 被挡次数衰减时间常数（天）：长期不再被挡则逐渐遗忘
    pub blocked_decay: f64,
    /// 球稳定度上限 S_max（天）：避免老记忆永不衰减
    pub ball_stability_max: f64,
    /// 球稳定度增长系数 k：`S += (S_max - S) × delta / (delta + k)`（docs/03 §4.6）
    ///
    /// k 越大增长越慢。没有真实数据时取保守值 1.0。
    pub ball_stability_k: f64,
    /// 稳定度自身衰减时间常数（天）：`S_effective = S_stored × exp(-Δt / 此值)`
    ///
    /// 条目 12：S 与 size_stored 正交，但 S 也会退化——长期不活动的球，
    /// 抗遗忘能力也下降，否则 20 次强化的老球会「永生」。
    /// 建议 180–365 天，比 `blocked_decay` 慢得多：记忆本身淡化比
    /// 「差点通过的痕迹淡化」慢。`<= 0` 表示不衰减（测试用）。
    pub ball_stability_decay_days: f64,
    /// 点亮次数上限（条目 25）
    ///
    /// `lit_count` 只是「被水流到达过多少次」的轻量计数，用于舌尖效应折扣。
    /// 封顶避免长期运行后数值无意义地膨胀——超过上限后折扣已经饱和。
    pub lit_count_cap: usize,
    /// token 估算：每多少个非中文字符计 1 token
    pub chars_per_token: usize,
    /// Token 粗估系数：`est_tokens = ball_stored_size × tokens_per_size`（docs/03 §7.3）
    ///
    /// 只用于注入前的快速预筛（避免渲染全部内容再估算），
    /// 实际 token 计数仍按字符估算，更准。
    pub tokens_per_size: f64,
    /// 管道粗细上限（强化饱和值）
    pub pipe_thickness_ceiling: f64,
    /// 最小水量阈值（低于此值停止传播）
    pub min_water_threshold: f64,

    // --- 损失参数（管道双重角色：阻力+损耗） ---
    /// 粗管基准损失率（w_eff=1 时），默认 0.2
    pub base_loss: f64,
    /// 细管额外损耗系数，默认 0.8
    pub loss_pipe_factor: f64,
    /// 损失率上限，默认 0.8
    pub loss_max: f64,

    // --- 结算参数 ---
    /// 结算加权语境系数 α：`语境 = (1-α)×原始查询 + α×路径球水量加权平均`
    ///
    /// 上限 0.3（原始查询至少占 70%）；`0.0` 退化为原始查询、可作对照基线。
    /// 只影响结算语义相似度，不影响起始球选择与流动逐跳判定。
    pub flow_context_blend_alpha: f64,
    /// 强化球下限：语义相似度达到此值才判为“强化球”
    ///
    /// 作用在 `semantic_sim`（语义相似度）上，**不含跳数折扣**——
    /// 资格由语义决定，路径长度只影响强化幅度（docs/03 §7.1）。
    /// 介于 `impression_threshold` 与此值之间的为**印象球**（拿最低强化值但参与注入）。
    pub strengthen_eligibility_threshold: f64,
    /// 最低强化球强化值，**相对 `base_reinforcement` 的比例**（默认 0.05）
    ///
    /// 必须是相对量：绝对量会与达标球的最小增量（`base × 阈值 × min_discount`）
    /// 量级倒挂——`base_reinforcement = 0.1` 时，最深处的强相关球只能拿到 0.03，
    /// 而路过的弱相关球拿 0.05，弱相关反而被强化得更多。
    pub min_strengthen_value: f64,
    /// 基础强化量
    pub base_reinforcement: f64,
    /// 补充强化比例
    pub supplement_reinforce_ratio: f64,
    /// 最小强化阈值
    pub min_reinforcement_threshold: f64,
    /// 基础管道强化量
    pub pipe_strengthen_factor: f64,
    /// 最小管道强化阈值
    pub min_pipe_reinforce_threshold: f64,

    // --- 嵌入参数 ---
    /// 嵌入后端选择：`"onnx"` / `"http"` / `"test"`
    ///
    /// 不再有隐式回退：选中的后端不可用就直接报错。
    pub embedding_backend: String,

    // --- GGUF 后端（`embedding_backend = "gguf"`）---
    /// `.gguf` 模型文件路径
    ///
    /// 与 LM Studio 用同一份文件：LM Studio 的 `models/` 目录下的 GGUF
    /// 可以直接喂给进程内后端，不用重复下载。
    pub embedding_gguf_path: String,
    /// ColBERT 投影权重目录（含 `colbert_weight.f16` / `colbert_bias.f16`）
    ///
    /// 留空 → 不做投影，多向量的 `token_dim` = `n_embd`。
    /// bge-m3 必须填（GGUF 里没有 `colbert_linear`）；Qwen3 不需要。
    pub embedding_gguf_colbert_dir: String,
    /// 解码线程数；`0` → 由 llama.cpp 决定（= 物理核数）
    pub embedding_gguf_threads: i32,
    /// 嵌入模型卸载到 GPU 的层数
    ///
    /// `None` → 按编译特性自动：`gguf-cuda` 全部卸载（999），否则 0。
    ///
    /// 为什么默认全部卸载：bge-m3 是 24 层 / 1.1 GB，8 GB 显存装得下，
    /// PCIe 传输成本高于混合计算的收益。实测 857 条短句：0 层 8.39 s、
    /// 8 层 6.94 s、16 层 5.21 s、24 层 3.55 s（单调递减，没有拐点）。
    ///
    /// 留部分层在 CPU 只在显存装不下时才有意义（7B/13B 级模型）。
    #[serde(default, skip_serializing_if = "GpuLayers::is_auto")]
    pub embedding_gpu_layers: GpuLayers,
    /// 多向量的 token 上限（超出截断）
    ///
    /// 32 是存储与召回质量的折中（`docs/35` §5.1）：
    /// 1024 维 × 32 token × 4 字节 = 128 KB/球。
    pub embedding_gguf_max_tokens: usize,
    /// 单批 token 总预算（GGUF 批量编码的切分上限）
    ///
    /// `chunk_indices` 按「token 总数 ≤ 本值 且 序列数 ≤ batch_seqs」切块。
    /// 默认 512 与 `MAX_BATCH_SEQS = 16`、`max_tokens = 32` 刚好互洽
    /// （512 / 32 = 16），两条上限同时生效。
    ///
    /// 调大的唯一代价是显存：ggml 计算缓冲按 `n_ubatch × n_embd × n_layer`
    /// 分配，8 GB 卡上 1024 已接近上限。调大前先确认 `llama_encode`
    /// 不返回 -2（`GGML_STATUS_ALLOC_FAILED`）。
    ///
    /// 硬上限是 `gguf.rs` 的 `MAX_UBATCH`（1024）——`n_ubatch` 超过它
    /// 会让 llama.cpp 在 `GGML_ASSERT(cparams.n_ubatch >= n_tokens)` 处 abort。
    pub embedding_gguf_batch_tokens: usize,
    /// 单批最多的序列数（GGUF 批量编码的切分上限）
    ///
    /// 默认 16。源码实测：64 条同批在 8 GB 卡上会 `llama_encode` 返回 -2；
    /// 16 条时单批 token 上限不变，只是切得更细，CPU/GPU 吞吐差异 <5%。
    pub embedding_gguf_batch_seqs: usize,
    /// GGUF 模型的调用方式：`auto` / `encode` / `decode`
    ///
    /// 这不是「偏好」，而是**模型图只有一张**：
    /// - BERT 系（bge-m3 / jina / nomic）只有 encoder 图，`decode` 会打印
    ///   `cannot decode batches with this context` 并返回垃圾向量
    /// - Qwen3 / Llama / GPT 系只有 decoder 图，`encode` 会构建不存在的
    ///   `LLM_GRAPH_TYPE_ENCODER` 图，`process_ubatch` 拿到空图后解引用
    ///   空指针——**无任何日志的段错误**
    ///
    /// `auto`（默认）按 `embedding_gguf_encode_archs` 查表；
    /// `encode` / `decode` 强制指定，用于排查新架构。
    pub embedding_gguf_call_mode: String,
    /// `auto` 模式下走 `encode` 的架构白名单（其余一律 `decode`）
    ///
    /// 为什么是白名单：encoder-only 是少数（BERT 家族），decoder-only 是
    /// 绝大多数。新模型默认走 `decode` 更安全——错走 `decode` 只会得到
    /// 一条明确报错，错走 `encode` 会直接段错误。
    ///
    /// 取自 `general.architecture` 元数据，不是模型名。
    pub embedding_gguf_encode_archs: Vec<String>,
    /// 期望的嵌入向量维度
    ///
    /// - `None`（默认）：以模型实际输出维度为准，不校验（推荐）
    /// - `Some(n)`：锁定维度，后端不匹配时报错
    pub embedding_dim: Option<usize>,
    /// 重排模型（Qwen3-Reranker）卸载到 GPU 的层数
    ///
    /// `Auto` → 按编译特性自动。语义同 `embedding_gpu_layers`。
    /// cross-encoder 单次推理比 embedding 重得多，混合计算的逐层同步
    /// 开销更明显，更应全部卸载。
    #[serde(default, skip_serializing_if = "GpuLayers::is_auto")]
    pub rerank_gpu_layers: GpuLayers,
    /// 嵌入模型的规范化标识（`docs/02` 条目 6.8）
    ///
    /// 用于给库文件写「这个库的向量是谁算的」的指纹。**必须显式配置，
    /// 程序不推断**——算模型文件哈希会因量化版本、重新下载而误报。
    ///
    /// 空字符串 = 不启用指纹校验（测试、纯向量库场景）。生产环境应填
    /// 完整标识，如 `infinilabs/pizza-embed-zh-small-v1`。
    ///
    /// 为什么需要它：`pizza-embed-zh-small` 与 `bge-small-zh-v1.5` 都是
    /// 512 维，维度校验拦不住，混用算出的余弦「看起来正常、语义全错」。
    pub embedding_model_id: String,
    /// 嵌入输出是否做了 L2 归一化
    ///
    /// 同一模型归一化前后是两个不同的向量空间，所以它也是指纹的一部分。
    pub embedding_normalized: bool,
    /// 嵌入模型路径（ONNX 文件，`onnx` 后端用）
    pub embedding_model_path: String,
    /// 嵌入分词器路径（tokenizer.json，`onnx` 后端用）
    pub embedding_tokenizer_path: String,
    /// HTTP 嵌入服务地址（`http` 后端用，不含尾部 `/embeddings`）
    pub embedding_api_base: String,
    /// HTTP 嵌入服务密钥（`http` 后端用）
    pub embedding_api_key: String,
    /// HTTP 嵌入模型名（`http` 后端用，如 `Qwen/Qwen3-Embedding-4B`）
    pub embedding_api_model: String,
    /// 注入预算模式
    pub injection_mode: InjectionMode,
    /// Token 预算上限
    pub token_budget: usize,
    /// 球数上限
    pub max_balls_per_inject: usize,
    /// 清晰档下限（`sim ≥` 此值为清晰记忆）
    pub render_clear_threshold: f64,
    /// 印象档·深下限（0.6–0.7：有比较深的印象）
    pub render_deep_impression_threshold: f64,
    /// 印象档·中下限（0.5–0.6：有印象）
    pub render_impression_threshold: f64,
    /// 印象球下限（低于它属最低强化球、**不注入**）
    pub impression_threshold: f64,

    // --- 归档参数 ---
    /// 归档：超过这么多天未被注水才可能归档
    pub archive_inactive_days: f64,
    /// 归档：有效大小低于此值才可能归档
    pub archive_size_threshold: f64,
    /// 活跃球数上限：超过则按有效大小升序强制归档
    pub max_active_balls: usize,

    // --- 多源汇合参数 ---
    /// 起始球分组重叠阈值：两源扩散区域的 Jaccard 重叠度 ≥ 此值则并为一组
    ///
    /// 重叠度 = |A∩B| / |A∪B|，A/B 为各自在子图上的可达球集合（不涉及水量）。
    /// 阈值过低会把不相干的区域并成一组，过高则永远不合并。
    pub multi_source_overlap_threshold: f64,
    /// 同球多源命中时的水量上限系数：`min(各源之和, 最大单源 × 此值)`
    ///
    /// 不设上限则多源命中会让水量爆炸；上限系数保证“多源确实更强，但不是线性叠加”。
    pub multi_source_merge_cap: f64,
    /// 多输入源的总水量放大系数：`W₀ × min(1 + source_bonus × (n−1), source_cap)`
    ///
    /// 多个线索共同指向同一批球是强信号，值得比单源略强，但不该线性叠加。
    /// `0.0` 关闭放大（严格守恒），用于对照实验。
    pub source_bonus: f64,
    /// 多输入源总水量的放大上限
    pub source_cap: f64,

    // --- 存储参数 ---
    /// 数据库文件路径
    ///
    /// 优先级：`init(configToml, dbPath)` 的 `dbPath` 参数 > 本字段。
    /// **没有默认值**：两者都缺时 `init` 直接报错，不会静默落到当前工作目录。
    /// 测试环境统一指向 `test/` 下，避免污染仓库根。
    pub db_path: Option<String>,
    /// 每多少次写事务才真正把 TriviumDB 的索引落盘。`0` = 每次都刷。
    ///
    /// TriviumDB 的 `flush()` **无条件全量重写**全部文件（`.vec` / `.pld` /
    /// `.gidx` / `.quiver` / `.tdb`），555 MB 的库一次要 2.8-5.0 秒，
    /// 即使一个字节都没改。回放每轮调一次，归档耗时就被这 3 秒吃掉。
    ///
    /// 但 `flush()` 刷的是**派生物**：记忆本体（球 / 管道 / 水）走 WAL，
    /// `upsert_ball` 内部已同步落盘。延迟刷不丢记忆，最坏情况是进程崩溃
    /// 后重启时重建索引（86000 球约 3-5 秒）。
    ///
    /// 默认 100：摊销 30 ms/轮，占单轮归档 ~350 ms 的 8%；崩溃最多丢
    /// 100 次写入的索引增量，远低于 `needs_rebuild` 的 25% 阈值。
    pub storage_flush_every_n: u64,

    // --- 可观测性参数 ---
    /// 日志与指标输出目录（相对进程工作目录或绝对路径）
    pub log_dir: String,
    /// 控制台与主日志级别：`trace` / `debug` / `info` / `warn` / `error`
    pub log_level: String,
    /// `dayu.log` 保留天数（按天轮转）
    pub log_retention_days: usize,
    /// 是否启用指标采集（`metrics.jsonl`）
    pub metrics_enabled: bool,
    /// `metrics.jsonl` 保留天数
    pub metrics_retention_days: usize,

    // --- 球合并参数 ---
    /// 球合并（docs/32）
    pub merge: MergeConfig,

    // --- 球分裂参数 ---
    /// 球分裂（docs/01 条目 63）
    pub split: SplitConfig,

    // --- 离线巩固调度 ---
    /// 离线巩固的定时调度（`docs/03` §22、条目 165）
    pub consolidation: ConsolidationConfig,

    /// 否定强度系数（条目 89/90）：`扣减量 = size × severity × 此值`
    ///
    /// 0.5 表示「一次完全否定砍掉一半强度」——不归零，因为单次否定可能是
    /// 情绪化或误触，球仍应可被强线索唤醒。
    pub negate_ratio: f64,
    /// 管道归档：多久没被走通就休眠（天，条目 43）
    ///
    /// 比球的 `archive_inactive_days` 短：管道是「关联」，关联比记忆本身
    /// 更容易失效——很久没一起被想起的两个球，连接已经名存实亡。
    pub pipe_archive_inactive_days: f64,
    /// 管道归档：有效粗细低于此值才算休眠（条目 43）
    ///
    /// 两个条件必须同时满足：既久未走通、又已经细到几乎不存在。
    /// 只看时间会把「很久没走但依然很粗」的强关联误归档。
    pub pipe_archive_thickness_threshold: f64,
    /// 隐式纠正矛盾阈值（条目 91）
    ///
    /// 注入过的记忆与用户后续输入的余弦低于此值 → 认为语义矛盾，
    /// 标记 `contested` 等离线巩固确认。不扣强度、不删。
    ///
    /// 定得低是刻意的：单次矛盾可能只是「这次想换个话题」，不是「你记错了」。
    pub implicit_contradiction_threshold: f64,
    /// 隐式纠正的检测窗口（秒，条目 91）
    ///
    /// 只对「这么久之内注入过的记忆」做矛盾检测。太老的注入快照说明用户
    /// 早换话题了，拿它跟当前输入比余弦必然很低，会把正常对话误标成矛盾。
    pub implicit_correction_window_secs: u64,
    /// 判别器后端（条目 99）：`Rule` 不需要模型，`Ort` 需要 embedding 模型路径
    pub judge_backend: BackendKind,
    /// 判别器归属阈值：`belong_confidence >=` 此值 → 内容并进已有球
    ///
    /// 默认 0.70。定得高会让「本来该并的又新建了一个」，定得低会让
    /// 「两件事被并进同一条记忆」。注意与 `strengthen_eligibility_threshold`
    /// 语义不同：那个回答「注水时算不算强化球」，这个回答「写入时是不是同一件事」。
    pub judge_belong_confidence_threshold: f64,
    /// 判别器灰区下界：`belong_confidence ∈ [下界, 归属阈值)` → 建 Tentative 球
    ///
    /// 必须小于归属阈值；`JudgeEngine::with_thresholds` 会夹到合法区间。
    pub judge_gray_zone_lower: f64,
    /// 判别时喂给判别器的候选数（按余弦降序取前 N）
    ///
    /// 上限受决策模型 `max_options` 约束（它要留一个位置给「都不属于」）。
    pub judge_candidate_top_k: usize,
    // --- 新球创建参数 ---
    /// 新球创建（docs/01 条目 16/17/20/35）
    pub create: CreateConfig,

    // --- 文本切分与碎片判定（docs/33） ---
    /// 碎片判据：什么文本不值得成为一条记忆
    pub fragment: FragmentConfig,

    // --- 多向量与词面召回（docs/35） ---
    /// 多向量通道（ColBERT MaxSim）
    pub multivec: MultiVectorConfig,
    /// 词面召回通道（BM25）
    pub lexical: LexicalConfig,
    // --- 决策模型（Jev-Style）---
    /// 决策小模型后端（`docs/01` 条目 8.6）
    pub decision_model: DecisionModelConfig,
}

/// 多向量通道配置（`docs/35` §5）
///
/// 双通道之一：球的摘要文本经 ColBERT 编码成 `N × dim` token 矩阵，
/// 与 query 的 token 矩阵算 MaxSim，作为「词级证据」叠加到余弦上。
///
/// # 为什么是叠加而不是加权平均
///
/// 加权平均 `w·cos + (1-w)·maxsim` 会让两项都低的球得分更低——
/// 本来 `cos=0.8` 的球可能因为 `maxsim=0.2` 被拉到 0.5，**召回率反而下降**。
/// 叠加式 `cos + β·max(0, maxsim − cos)` 只在「词级证据强于整体语义」时
/// 加分，最坏情况退化为纯余弦（`docs/35` §5.2.2）。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MultiVectorConfig {
    /// 是否启用多向量通道（ColBERT 式 MaxSim）
    ///
    /// **默认 `false`，且实测结论是「不要开」**——不是「还没调好」。
    /// 完整数据见 `docs/33` §13.9–13.10，三个独立实验：
    ///
    /// | 实验 | 结果 |
    /// |:--|:--|
    /// | 120 球强干扰集（120 查询） | 总体 Top-1 **-1.7pp**，C 类主场持平 |
    /// | LoCoMo n=600 | R@1 -0.2 / R@5 -0.3 / R@10 -0.9 |
    /// | LoCoMo n=200 | R@1 +1.0 / **R@5 -1.5** / R@10 ±0 |
    ///
    /// **根因是冗余，不是参数**：4800 组 `(cos, maxsim)` 打分的
    /// Pearson r = 0.9421、Spearman ρ = 0.9101。`combined = cos + β·lift`，
    /// 而 `lift` 与 `cos` 高度正相关 → 抬升后排序几乎不变。
    /// 因为 MaxSim 与余弦用的是**同一个编码器的同一层 hidden state**，
    /// 只是池化方式不同——token 越少，重合度越高。
    ///
    /// 已排除的解释：
    /// - **不是通道没生效**：4800 次打分 ACTIVE 4798 / noop 2
    /// - **不是 `bias` 没校准**：`lift` 平均 0.1
    /// - **不是 `max_tokens` 截断**：32 → 128 结果完全一致
    /// - **不是 `beta` 太大**：0.5 → 0.3 → 0.2 单调变好，β→0 等于关掉
    ///
    /// **成本是 6 倍**：归档 139 min vs 23 min（`create_ms` 每批 512 turns
    /// 要 11–20 秒，`recall` 3 秒 vs 0.4 秒）。根因是每球多存一个
    /// 32×1024 token 矩阵（128 KB），TriviumDB 每节点 payload 的读写
    /// 开销被放大。
    ///
    /// **保留代码而不是删除的理由**：三个未验证的边界可能改变结论——
    /// ① 只测了 bge-m3 一个模型（换池化方式差异更大的模型可能降低冗余，
    /// 但那是换模型的收益，不是 MaxSim 的收益）；
    /// ② **只测了短文本球**（语料里的球大多 20–60 字、< 32 token，而代码
    /// 允许到 170 字符 ≈ 256 token；球越长池化丢的信息越多，MaxSim 可能
    /// 开始有增量——`max_tokens=128` 的实验没真正覆盖这种情况）；
    /// ③ 只测了 `merge_max` 融合（改成按通道可靠性加权，`+两者` 可能
    /// 不同于 `+多向量`，但那不改变「MaxSim 单独无增量」）。
    ///
    /// 要重开这个话题，先做 ② 的长球实验：50 条 × 150–170 字符的记忆、
    /// 查询指向「第 2/3 个要点」，对照纯余弦 vs +多向量。
    pub enabled: bool,
    /// 每个球最多保留多少 token 向量
    ///
    /// 32 是存储与召回质量的折中（`docs/35` §5.1）：
    /// 1024 维 × 32 token × 4 字节 = 128 KB/球；
    /// 1 万球 → 1.28 GB。再大就超出「本地单机」的内存预算。
    ///
    /// 截断取**前 N 个** token，不是随机采样——前 N 个包含标题、首句、
    /// 主谓宾，信息密度最高。
    ///
    /// **32 → 128 实测无差异**（`docs/33` §13.10）：语料里的球大多
    /// 20–60 字（< 32 token），截断根本没发生。要提高它必须先有长球语料，
    /// 否则只是把存储推到 512 KB/球而收益为零。
    pub max_tokens: usize,
    /// 叠加系数 β
    ///
    /// `combined = cos + β·max(0, maxsim_norm + bias − cos)`。
    ///
    /// **0.2 是实测最优**（`docs/33` §13.5 扫描）：0.5 / 0.3 / 0.2 单调
    /// 变好，β→0 等于关掉通道。0.5 时总体 Top-1 从 72.5% 掉到 70.8%。
    ///
    /// 但即使 0.2，通道仍然是负收益——这个值的意义只是「打开时别太伤」，
    /// 不是「打开就有用」。详见 `enabled` 的注释。
    pub beta: f64,
    /// 尺度校正偏置（`combined_calibrated` 的 `bias`）
    ///
    /// 实测 bge-m3 的 `maxsim_norm` 均值比 `cos` 低约 0.034
    /// （120 球集：cos 0.512 / maxsim 0.478）。换模型需重测。
    ///
    /// 0.15 是早期 30 球小库上的值。**注意**：它让通道 99.96% 的情况
    /// 都 ACTIVE，所以「通道没生效」不是问题所在——问题是抬升与 cos
    /// 正相关（ρ=0.91），抬完排序不变（`docs/33` §13.10）。
    pub bias: f64,
    /// 候选池大小：对余弦 Top-K 个球算 MaxSim
    ///
    /// 不做全库 MaxSim 的原因：MaxSim 是 `O(n_tokens × m_tokens × dim)`，
    /// 比一次点积贵 2–3 个数量级。先用余弦粗筛，只对可能入选的球精算。
    ///
    /// 64 的依据：`start_top_n` 默认 3，`start_ball_relative_threshold` 0.85
    /// 意味着实际入选的球通常在余弦 Top-10 内；64 留 6 倍余量。
    pub top_k: usize,
    /// 余弦门限：低于此值的球不算 MaxSim
    ///
    /// `docs/35` §5.2.3 要点 4：余弦极低说明「根本不是同一件事」，
    /// 此时 MaxSim 再高也是噪声（共享几个虚词就能拉高）。
    pub gate_min_cos: f64,
    /// 是否校验内容指纹
    ///
    /// 球的内容列表变了（追加/淘汰），旧的多向量就过期了。
    /// 打开时发现指纹不符 → 跳过该球（不回退到重算，避免在 recall 路径上
    /// 触发写入）。
    pub fingerprint_check: bool,
    /// token 向量维度；`0` → 由后端决定
    ///
    /// bge-m3 的 `colbert_linear` 输出 1024 维；独立小模型可能是 128 维。
    /// 填 0 时从 `MultiVectorBackend::token_dim()` 取。
    pub dim: usize,
}

impl Default for MultiVectorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_tokens: 32,
            beta: 0.2,
            bias: 0.15,
            top_k: 64,
            gate_min_cos: 0.2,
            fingerprint_check: true,
            dim: 0,
        }
    }
}

/// 词面召回配置（`docs/35` §3.5）
///
/// 第二条通道：BM25 词面匹配。与多向量的区别是**不需要模型**——
/// 纯统计，靠词频和文档频率。
///
/// # 为什么需要它
///
/// 嵌入模型对「专有名词、型号、编号、错误码」这类**低频精确串**天然不敏感：
/// `HTTP 502` 和 `HTTP 503` 在语义空间里几乎重合。BM25 靠精确词匹配
/// 把这类查询救回来（`docs/35` §3.1 场景 5/12）。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct LexicalConfig {
    /// 是否启用词面召回
    pub enabled: bool,
    /// BM25 词频饱和参数 k1
    ///
    /// 1.2 是经典默认（Robertson & Walker 1994）：
    /// 词频到第 2–3 次后收益迅速递减，k1 控制饱和速度。
    pub k1: f64,
    /// BM25 长度归一化参数 b
    ///
    /// 0.75 是经典默认：0 = 完全不归一化（长文档占优），
    /// 1 = 完全归一化（长文档被过度惩罚）。
    pub b: f64,
    /// 候选池大小
    pub top_k: usize,
    /// 叠加系数
    ///
    /// 与 `multivec.beta` 同构：`combined = cos + β·max(0, bm25_norm − cos)`。
    ///
    /// **0.3 是实测值**（120 球强干扰集，`docs/33` 第十二节）：
    /// β=0.6 时总体 R@1 从 72.5% 降到 69.2%，B 类（精确串）从 93.5%
    /// 降到 90.3%——BM25 把「共享上下文但缺关键词」的干扰球抬得过高。
    /// β=0.3 时总体 74.2%、B 类持平，是唯一不伤基线的配置。
    pub beta: f64,
    /// 尺度校正偏置
    ///
    /// 与 `MultiVectorConfig::bias` 同构。`rel()` 把 BM25 映射到
    /// `[0.45, 0.70]`，加 `bias` 后与余弦可比。
    ///
    /// **0.05 是实测值**：0.25 时低余弦球被抬 0.21，足以压过正确球；
    /// 0.05 时抬升幅度降到 0.04，B 类从 90.3% 恢复到 93.5%。
    pub bias: f64,
}

impl Default for LexicalConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            k1: 1.2,
            b: 0.75,
            top_k: 64,
            beta: 0.3,
            bias: 0.05,
        }
    }
}

/// 决策小模型配置（Jev-Style，`docs/01` 条目 8.6）
///
/// 后端把「候选文本 + 各候选球摘要」渲染成多选判定格式，
/// 用 slot logits 打分：每个选项读 `logit(" yes") - logit(" no")`，
/// `softmax(scores / T)` 后取 argmax。
///
/// # 为什么所有参数都在这里
///
/// 模型文件路径、slot token 数量、温度、渲染模板细节都是
/// **部署时才知道的事实**（不同机器路径不同、不同模型版本
/// 的 `readout_config.json` 不同）。写死在代码里就无法换模型，
/// 也无法在不重编的情况下复现别人的评测（`docs/26` 第五层「配置化」）。
///
/// # 默认 `enabled = false`
///
/// 模型文件不一定存在，且 `llama.cpp` 初始化有进程级副作用
/// （`LlamaBackend::init()` 只能调一次）。默认关闭意味着
/// 不配就不加载，不影响现有 `Rule` / `Ort` 路径。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DecisionModelConfig {
    /// 是否启用决策模型后端
    pub enabled: bool,
    /// `.gguf` 模型文件路径（空表示未配置，启用时报错）
    pub model_path: std::path::PathBuf,
    /// 解码线程数；`0` → 由 `llama.cpp` 决定（物理核数）
    pub n_threads: i32,
    /// 上下文窗口；`0` → 按输入长度动态设置
    pub n_ctx: u32,
    /// 温度（`readout_config.json` 的 `temperatures.global`）
    ///
    /// 它是**校准温度**，不是采样温度：分数除以它再做 softmax。
    /// `1.0` = 未校准。默认取自 Jev-Style v3 的 global 值。
    pub temperature: f64,
    /// 单次判定的最大选项数（含隐含的「都不属于」选项）
    ///
    /// `readout_config.json` 的 `option_buckets` 最大档是 `21+`，
    /// 但 slot logits 的内存开销与选项数线性相关，
    /// 20 是「够用且不慢」的经验上限（`docs/01` 条目 8.6 的
    /// `candidate_archetypes` 数量上限与之对齐）。
    pub max_options: usize,
    /// `State:` 段的最大字符数（超出截断，保留尾部）
    ///
    /// 保留尾部而不是头部：最近几轮对话才是判定「这段属于哪个球」
    /// 的直接语境，越早的内容越不重要。
    pub max_state_chars: usize,
    /// 「不属于任何已有记忆」选项的显示文本
    pub none_option_label: String,
    /// 解码超时（毫秒）
    ///
    /// `spawn_blocking` 里的 `llama_decode` 无法中途取消，
    /// 超时只能让调用方不再等待，阻塞线程会跑到完成。
    /// 这个值的作用是「不让上层无限挂住」，不是「终止推理」。
    pub decode_timeout_ms: u64,
    /// 校验 tokenizer 是否与 `readout_config.json` 一致
    ///
    /// 打开时启动阶段会 `tokenize(" yes")` / `(" no")` / `(" ->")`
    /// 并与配置里的 id 对比，不一致直接拒绝启动。
    /// 默认 `true`——错 tokenizer 会让所有分数静默错误，
    /// 比启动失败严重得多。
    pub verify_slot_tokens: bool,
    /// slot token id：`" yes"`
    pub token_yes: u32,
    /// slot token id：`" no"`
    pub token_no: u32,
    /// slot token id：`" ->"`
    pub token_arrow: u32,
    /// 卸载到 GPU 的层数；`None` → 按编译特性自动
    ///
    /// 语义同 `GgufConfig::n_gpu_layers`。判别模型（Jev-Decision 0.8B）
    /// 每次要跑 20 个选项的 slot logits，比 embedding 重得多，
    /// 卸载到 GPU 的收益比 embedding 更明显。
    #[serde(default, skip_serializing_if = "GpuLayers::is_auto")]
    pub n_gpu_layers: GpuLayers,
}

impl Default for DecisionModelConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model_path: std::path::PathBuf::new(),
            n_threads: 0,
            n_ctx: 0,
            // Jev-Style-0.8B-Decision-v3 的 `temperatures.global`
            temperature: 0.880_054_682_178_933_2,
            max_options: 20,
            max_state_chars: 2048,
            none_option_label: "不属于任何已有记忆".to_string(),
            decode_timeout_ms: 30_000,
            verify_slot_tokens: true,
            // 来自 `readout_config.json` 的 `slot_tokens`
            token_yes: 9542,
            token_no: 874,
            token_arrow: 1411,
            n_gpu_layers: GpuLayers::Auto,
        }
    }
}

/// 碎片判据配置（`docs/01` 条目 2.11 的配套）
///
/// 「碎片」= 不承载任何可陈述命题的文本：「好」「嗯」「收到」「第2条」。
/// 它们不该成为记忆——进图只会污染起始球选择。
///
/// 为什么不用长度判据：长度是相关性极弱的代理指标。
///
/// | 文本 | 长度 | 该不该建球 | 纯长度判据 |
/// |:--|--:|:--|:--|
/// | 「什么是 MVCC」 | 8 | **该** | 误判为碎片 |
/// | 「好的，我明白了，那就按你说的办吧」 | 16 | 不该 | 误判为正常 |
///
/// 四层判据逐层收紧，任一层命中即碎片，每层都刻意做窄——宁可漏判
/// （碎片存进去靠衰减淘汰），也不误判（有内容的短句丢掉是永久损失）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FragmentConfig {
    /// ① 极短阈值：去空白后字符数 ≤ 此值，直接判碎片。
    ///
    /// **1 是保守值**。2 字符的文本分两类：「收到」「ok」是纯应答，
    /// 「对的」「为啥」是有效确认或提问——长度无法区分，只能交给第 ② 层
    /// 的白名单。所以这一层只拦 1 字符。
    pub hard_max_chars: usize,

    /// ② 是否启用应答白名单。
    ///
    /// 白名单是**整条匹配**（去标点、去空白、转小写后比较），不是包含匹配
    /// ——「好的」是碎片，「好的，那我们开始吧」不是。
    pub ack_whitelist_enabled: bool,

    /// ③ 是否启用裸引用判定。
    pub bare_reference_enabled: bool,

    /// ④ 去停用字后的剩余字符数上限（≤ 此值判碎片）。
    ///
    /// **默认 0 = 关闭**。理由：这一层依赖停用字表的质量，而当前表
    /// （`dayu-chunk::tier::is_stop_char`）有两个缺陷——把「好」「来」「看」
    /// 这类实词当停用字，又漏了「呀」「啦」这类语气词。结果是「对的」
    /// 剩「对」（1 字）被判碎片，而「好的呀」剩「呀」（1 字）也被判碎片
    /// ——前者是误判。
    ///
    /// 等停用字表修好再打开。当前靠 ①②③ 三层已经够用。
    pub min_content_chars: usize,

    /// 纯应答词（整条匹配，归一化后比较）。
    ///
    /// `None` → 用内置默认表。词表大时用 `lexicon_path` 指向单独文件，
    /// 避免主配置被几百个词撑爆。
    pub ack_words: Option<Vec<String>>,

    /// 裸引用词（整条匹配）。
    ///
    /// `None` → 用内置默认表。
    pub bare_references: Option<Vec<String>>,

    /// 词表文件路径（TOML，与主配置同一解析器）。
    ///
    /// 配了就从文件读 `ack_words` / `bare_references`，**替换**上面两个内联值。
    /// 格式：
    ///
    /// ```toml
    /// ack_words = ["好", "好的", "收到", "ok"]
    /// bare_references = ["上面那个", "再说一遍"]
    /// ```
    ///
    /// 为什么不内联：词表会随场景增长（客服/技术/中医各一套），
    /// 塞进 `base.toml` 会把主配置变成一张大词表。
    pub lexicon_path: Option<std::path::PathBuf>,
}

impl Default for FragmentConfig {
    fn default() -> Self {
        Self {
            hard_max_chars: 1,
            ack_whitelist_enabled: true,
            bare_reference_enabled: true,
            min_content_chars: 0,
            ack_words: None,
            bare_references: None,
            lexicon_path: None,
        }
    }
}

/// 词表文件的解析结果（`lexicon_path` 指向的 TOML）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FragmentLexicon {
    pub ack_words: Vec<String>,
    pub bare_references: Vec<String>,
}

/// 新球创建配置（`docs/01` 条目 16/17/20/35）
///
/// 三件事：新球多大（16）、新球接哪几条边（17）、
/// 追加内容时嵌入怎么平滑（20）。创建来源（35）由调用路径决定，不需配置。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CreateConfig {
    /// 新球初始大小
    ///
    /// 存在的理由：初始大小接近零的球释放的补充不足以突破任何中等阻力管道，
    /// 会变成永远扩散不出去的「死球」。这个保底值保证新球至少能扩散一次。
    ///
    /// **所有新球初始一样大**——「这个念有多重」不靠事前估计，靠事后演化：
    /// 被反复召回的球在结算时自然变大（条目 7.4），长期不用的自然衰减（`R(t)`）。
    /// 早期实现用 `size_init_min + 显著性 × size_init_factor` 按判别器给的显著性
    /// 加权，但「值不值得记」只能事后知道，事前给一个值等于用猜测替代演化，
    /// 已废除（`docs/33` 12.15）。
    pub size_init_min: f64,
    /// 单位强化量：确认/归属已有球时叠加到 `size` 的增量
    ///
    /// 名字里的 `init` 是历史残留（它曾经是「显著性 → 初始大小」的系数）。
    /// 现在 `size` 不再随显著性变化，这个值只用于条目 7.4 的强化。
    pub size_init_factor: f64,
    /// 稳定性初始值（天）
    ///
    /// 与 `size_init_min` 联合校验：`size_init_min × exp(-Δt_first / 此值)`
    /// 必须仍大于最小可扩散阈值，否则「保底可扩散」是空头承诺。
    pub ball_stability_init: f64,

    /// 新球接图余弦阈值
    ///
    /// 0.5 是「语义上有明确关联」的保守分界。太低会让新球连上一堆弱相关球、
    /// 图变乱麻；太高会让大多数新球成为孤岛。
    pub new_pipe_threshold: f64,
    /// 新球接图 Top-K
    ///
    /// Top-2 而非 Top-5：新球刚创建、语义身份还不稳定（只有一条内容），
    /// 连太多球会让它过早绑定到多个方向，后续强化时水流分散。
    pub new_pipe_top_k: usize,
    /// 新球接图初始粗细系数：`w = 余弦 × 此值`
    ///
    /// 刻意做细——新球刚建立，关联强度还没被验证。常规水流不容易通过，
    /// 但强线索可以突破；后续共激活或结算强化会让它自然变粗。
    pub new_pipe_initial_factor: f64,

    /// 嵌入 EMA 平滑系数：追加内容时 `e = normalize((1-β)·e_old + β·e_new)`
    ///
    /// 球积累多条表述后，语义重心会漂移。整条替换会让最早的内容被遗忘，
    /// 不更新会让球越来越偏离真实语义。EMA 让球的语义身份**缓慢**漂移，
    /// 不会因为追加一条内容就突变——所以 β 取 0.1 而非 0.5。
    pub embedding_blend_beta: f64,

    /// 是否启用共激活建边（默认关闭）
    ///
    /// 会增加图密度，MVP 阶段先不开。
    pub enable_co_activation_pipe: bool,
    /// 共激活建边初始粗细
    pub co_activation_initial: f64,

    /// 离线相似补边阈值
    pub offline_pipe_threshold: f64,
    /// 离线补边加粗下限：已有管道 `pipe_effective_thickness` 低于此值时允许加粗
    pub offline_pipe_min: f64,

    /// 新球的内容列表上限（`docs/01` 2.11）
    ///
    /// 写进球自己的 `Ball::content_list_max`，不是全局常量——已经落库的球
    /// 不会因为改配置而变，只有新球采用新值。
    ///
    /// **5 是设计值**：一个球代表「一件事」，超过 5 条不同表述基本说明
    /// 它已经不只是「一件事」了，该靠分裂机制（`docs/01` 3.17）拆开，
    /// 而不是靠加大上限把矛盾塞进同一个球。
    ///
    /// 溢出不是丢弃：`demote_overflow` 把最少被注入的标成 `Evicted`，
    /// 到 `上限 × 2` 才物理移除，全程可审计可恢复。
    pub content_list_max: usize,
}

impl Default for CreateConfig {
    fn default() -> Self {
        Self {
            size_init_min: 0.1,
            size_init_factor: 0.5,
            ball_stability_init: 30.0,
            new_pipe_threshold: 0.5,
            new_pipe_top_k: 2,
            new_pipe_initial_factor: 0.5,
            embedding_blend_beta: 0.1,
            enable_co_activation_pipe: false,
            co_activation_initial: 0.1,
            offline_pipe_threshold: 0.7,
            offline_pipe_min: 0.05,
            content_list_max: 5,
        }
    }
}

/// 球合并配置（`docs/32-球合并机制.md` §5）
///
/// 两条路径：写入端兜底（新记忆进来时先查相似球）与离线合并（定时扫描全库）。
/// 两者共用同一套合并规则，只是候选集与阈值不同。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MergeConfig {
    /// 写入端兜底是否启用
    pub write_enabled: bool,
    /// 写入端相似度阈值：新记忆与已有球的余弦 ≥ 此值则合并进已有球
    ///
    /// 下限约束：必须高于**语义反转**的余弦（实测 Qwen3-Embedding-4B 为 0.828），
    /// 否则「我喜欢」与「我不喜欢」会被合并。上限约束：必须低于
    /// 「同事实不同细节」（0.9315），否则会把相关但不同的记忆吃掉。
    pub write_threshold: f64,
    /// 写入端检索邻居数
    pub write_top_k: usize,

    /// 离线合并是否启用
    pub offline_enabled: bool,
    /// 离线合并阈值（比写入端更松，用于覆盖换词改写）
    pub offline_threshold: f64,
    /// 一轮最多扫描多少个球
    pub offline_max_balls: usize,
    /// 离线合并时每个球取多少个近邻做并查集
    ///
    /// 太小会漏掉簇（球 A 与 B 相似、B 与 C 相似，但 A 与 C 不在彼此的 k 近邻里
    /// 就断了）；太大则检索成本线性上涨。8 是 docs/32 §6 给出的起点。
    pub offline_neighbor_k: usize,
    /// 一轮最多执行多少次合并
    pub offline_max_merges: usize,
    /// 是否处理归档球（默认否：归档球被唤醒后语义可能漂移）
    pub merge_archived: bool,

    /// 试运行：只统计不落库，用于调阈值
    pub dry_run: bool,
}

impl Default for MergeConfig {
    fn default() -> Self {
        Self {
            write_enabled: true,
            write_threshold: 0.90,
            write_top_k: 3,
            offline_enabled: true,
            offline_threshold: 0.88,
            offline_max_balls: 2_000,
            offline_neighbor_k: 8,
            offline_max_merges: 500,
            merge_archived: false,
            dry_run: false,
        }
    }
}

/// 球分裂参数（`docs/01` 条目 63）
///
/// 判据只有两条：**内容条数够**且**内聚度低**。两个都是配置，不写死——
/// 阈值该多少取决于嵌入模型和语料，写在代码里等于把某次实测结果固化。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SplitConfig {
    /// 离线分裂是否启用
    pub offline_enabled: bool,
    /// 内聚度阈值：球内内容两两平均余弦低于此值 → 语义方向不集中
    ///
    /// 0.6 是条目 63 的建议起点。太低会让「本来就是一个方向、只是表述不同」
    /// 的球被拆开（拆完每个球只剩一条内容，图会碎成渣）；太高则永远不拆。
    pub cohesion_threshold: f64,
    /// 内容条数下限
    ///
    /// 条目 63 的「样本不足」约束：两条内容的内聚度只有一对余弦，
    /// 噪声就能让它低于阈值。5 是建议起点。
    pub min_contents: usize,
    /// 聚类阈值：组内平均余弦 ≥ 此值才归为一组
    ///
    /// 必须严格大于 `cohesion_threshold`，否则「判为不集中」的球
    /// 聚出来还是一组，自相矛盾。
    pub cluster_threshold: f64,
    /// 一轮最多扫描多少个球
    pub max_balls: usize,
    /// 一轮最多执行多少次分裂
    ///
    /// 和合并同理：一次拆太多会让图在短时间内剧烈变形，
    /// 观测上看不出是哪个参数造成的。
    pub max_splits: usize,
    /// 试运行：只统计不落库，用于调阈值
    pub dry_run: bool,
}

impl Default for SplitConfig {
    fn default() -> Self {
        Self {
            offline_enabled: true,
            cohesion_threshold: 0.6,
            min_contents: 5,
            cluster_threshold: 0.75,
            max_balls: 2_000,
            max_splits: 100,
            dry_run: false,
        }
    }
}

/// 离线巩固的定时调度
///
/// 条目 165 说「离线巩固可 CLI 化」，这一节是**另一种部署形态**：
/// 由 `dayu-mem-serve` 常驻进程按间隔自己跑，不依赖任何 agent 客户端活着。
///
/// 默认 `enabled = false`：评测时 profile 数 = 样本数（100–500），
/// 一轮巩固遍历全部 profile 会把评测拖慢；生产环境才打开。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ConsolidationConfig {
    /// 是否启用定时巩固
    pub enabled: bool,
    /// 多久跑一轮（秒）
    ///
    /// 3600 是起点：巩固是离线增量过程，不需要频繁跑；太频繁会让
    /// 「图在短时间内剧烈变形」，观测上看不出是哪个参数造成的。
    pub interval_secs: u64,
    /// 空闲多久才算「没人用」（秒）
    ///
    /// 巩固会写库、让 `graph_version` 跳变，正在进行的 recall 会因此重算。
    /// 所以必须等一段时间没有请求再跑。
    pub idle_secs: u64,
    /// 一轮最多处理多少个 profile
    ///
    /// 评测场景下 profile 可能上百个，全跑一遍要很久。按数量截断，
    /// 剩下的下一轮继续——巩固不是必须一次跑完。
    pub max_profiles_per_round: usize,
    /// 试运行：只统计不落库
    pub dry_run: bool,
}

impl Default for ConsolidationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_secs: 3600,
            idle_secs: 300,
            max_profiles_per_round: 8,
            dry_run: false,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_flow_depth: 5,
            max_lit_ball_count: 50,
            start_top_n: 6,
            start_ball_threshold: 0.3,
            start_ball_relative_threshold: 0.85,
            start_ball_fill_to_top_n: false,
            start_dedupe_threshold: 0.95,
            // 6.0 不是拍脑袋：单跳通过条件是
            //   (budget / 起始球数) × (1 - loss(w)) > 1/(1+w)
            // 默认 w=0.5 时 loss=0.6、阻力=0.667，要求单球水量 > 1.67；
            // 起始球 3 个 → budget 至少要 5.0。取 6.0 留余量。
            // 2.5 时水过不了第一跳，联想机制完全失效（见
            // test/out/flow-threshold-diagnosis.md）。
            total_water_budget: 6.0,
            supplement_ratio: 0.2,
            max_supplement_ratio: 2.0,
            supplement_threshold: 0.45,
            split_mode: SplitMode::Weighted,
            discount_per_hop: 0.1,
            min_discount: 0.5,
            strong_cue_threshold: 0.8,
            strong_cue_multiplier: 3.0,
            sort_exponent_a: 1.0,
            sort_exponent_b: 0.0,
            size_saturation_gamma: 1.0,
            blocked_discount: 0.1,
            blocked_cap: 5.0,
            blocked_decay: 7.0,
            ball_stability_max: 30.0,
            ball_stability_k: 1.0,
            ball_stability_decay_days: 365.0,
            lit_count_cap: 1000,
            chars_per_token: 4,
            tokens_per_size: 20.0,
            pipe_thickness_ceiling: 1.0,
            min_water_threshold: 0.01,
            base_loss: 0.2,
            loss_pipe_factor: 0.8,
            loss_max: 0.8,
            flow_context_blend_alpha: 0.2,
            strengthen_eligibility_threshold: 0.7,
            min_strengthen_value: 0.05,
            base_reinforcement: 0.1,
            supplement_reinforce_ratio: 0.5,
            min_reinforcement_threshold: 0.001,
            pipe_strengthen_factor: 0.05,
            min_pipe_reinforce_threshold: 0.01,
            injection_mode: InjectionMode::Token,
            embedding_backend: "onnx".to_string(),
            embedding_gguf_path: String::new(),
            embedding_gguf_colbert_dir: String::new(),
            embedding_gguf_threads: 0,
            embedding_gpu_layers: GpuLayers::Auto,
            rerank_gpu_layers: GpuLayers::Auto,
            embedding_gguf_max_tokens: 32,
            embedding_gguf_batch_tokens: 512,
            embedding_gguf_batch_seqs: 16,
            embedding_gguf_call_mode: "auto".into(),
            embedding_gguf_encode_archs: [
                "bert",
                "nomic-bert",
                "nomic-bert-moe",
                "jina-bert-v2",
                "xlm-roberta",
                "distilbert",
                "eurobert",
                "eurobert2",
                "t5encoder",
            ]
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
            embedding_dim: None,
            embedding_model_id: String::new(),
            embedding_normalized: true,
            embedding_model_path: String::new(),
            embedding_tokenizer_path: String::new(),
            embedding_api_base: String::new(),
            embedding_api_key: String::new(),
            embedding_api_model: String::new(),
            token_budget: 2048,
            max_balls_per_inject: 10,
            render_clear_threshold: 0.7,
            render_deep_impression_threshold: 0.6,
            render_impression_threshold: 0.5,
            impression_threshold: 0.3,
            archive_inactive_days: 90.0,
            archive_size_threshold: 0.2,
            max_active_balls: 10_000,
            multi_source_overlap_threshold: 0.3,
            multi_source_merge_cap: 1.5,
            source_bonus: 0.2,
            source_cap: 2.0,
            db_path: None,
            storage_flush_every_n: 100,
            log_dir: "logs".to_string(),
            log_level: "info".to_string(),
            log_retention_days: 7,
            metrics_enabled: true,
            metrics_retention_days: 90,
            merge: MergeConfig::default(),
            split: SplitConfig::default(),
            consolidation: ConsolidationConfig::default(),
            negate_ratio: 0.5,
            implicit_contradiction_threshold: 0.3,
            implicit_correction_window_secs: 600,
            pipe_archive_inactive_days: 180.0,
            pipe_archive_thickness_threshold: 0.01,
            judge_backend: BackendKind::Rule,
            judge_belong_confidence_threshold: 0.70,
            judge_gray_zone_lower: 0.50,
            judge_candidate_top_k: 8,
            create: CreateConfig::default(),
            fragment: FragmentConfig::default(),
            multivec: MultiVectorConfig::default(),
            lexical: LexicalConfig::default(),
            decision_model: DecisionModelConfig::default(),
        }
    }
}

#[cfg(test)]
mod content_list_tests {
    use super::*;

    /// `content_list_max` 默认 5：一个球代表「一件事」，超过 5 条不同表述
    /// 说明该靠分裂机制拆开，而不是把矛盾塞进同一个球（`docs/01` 2.11）。
    ///
    /// 锁这个值是因为它曾经在 `build_ball` 里被硬编码成 100——那个数字
    /// 让 `docs/01` 写的「默认 5」和实际行为不符，且不可配置。
    #[test]
    fn create_config_content_list_max_default_is_five() {
        assert_eq!(CreateConfig::default().content_list_max, 5);
    }

    /// 配置里的 `create.content_list_max` 必须能覆盖默认值。
    #[test]
    fn content_list_max_is_overridable() {
        let mut cfg = Config::default();
        cfg.create.content_list_max = 20;
        assert_eq!(cfg.create.content_list_max, 20);
    }

}
