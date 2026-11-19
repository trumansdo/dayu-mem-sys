//! 系统配置

use super::enums::{BackendKind, InjectionMode, SplitMode};
use serde::{Deserialize, Serialize};

/// 系统配置（流动 + 结算 + 注入参数）
///
/// `#[serde(default)]`：任何缺失字段均回落到 `Default`，
/// 新增配置项不会让旧配置文件加载失败。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    // --- 流动参数 ---
    /// 最大流动深度（跳数）
    pub max_flow_depth: usize,
    /// 最大点亮球数（安全阀）
    pub max_lit_ball_count: usize,
    /// 起始球最大数量
    pub start_top_n: usize,
    /// 起始球相似度阈值
    pub start_ball_threshold: f64,
    /// 起始球相似度下限（相对值）：`cos ≥ 最佳命中 × 此值` 才可作为起始球
    ///
    /// 绝对阈值 `start_ball_threshold` 在球数上万时失效——总会有几个球
    /// 余弦超过 0.3，导致起始球数量与图规模正相关。相对阈值让起始球
    /// 数量只取决于「与最佳命中的接近程度」，与图规模无关。
    pub start_ball_relative_threshold: f64,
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
    /// 期望的嵌入向量维度
    ///
    /// - `None`（默认）：以模型实际输出维度为准，不校验（推荐）
    /// - `Some(n)`：锁定维度，后端不匹配时报错
    pub embedding_dim: Option<usize>,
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
    /// 球合并（docs/13）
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
    // --- 新球创建参数 ---
    /// 新球创建（docs/01 条目 16/17/20/35）
    pub create: CreateConfig,

    // --- 多向量与词面召回（docs/16） ---
    /// 多向量通道（ColBERT MaxSim）
    pub multivec: MultiVectorConfig,
    /// 词面召回通道（BM25）
    pub lexical: LexicalConfig,
}

/// 多向量通道配置（`docs/16` §5）
///
/// 双通道之一：球的摘要文本经 ColBERT 编码成 `N × dim` token 矩阵，
/// 与 query 的 token 矩阵算 MaxSim，作为「词级证据」叠加到余弦上。
///
/// # 为什么是叠加而不是加权平均
///
/// 加权平均 `w·cos + (1-w)·maxsim` 会让两项都低的球得分更低——
/// 本来 `cos=0.8` 的球可能因为 `maxsim=0.2` 被拉到 0.5，**召回率反而下降**。
/// 叠加式 `cos + β·max(0, maxsim − cos)` 只在「词级证据强于整体语义」时
/// 加分，最坏情况退化为纯余弦（`docs/16` §5.2.2）。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MultiVectorConfig {
    /// 是否启用多向量通道
    ///
    /// 默认 `false`：需要 GGUF 后端 + ColBERT 权重，不是所有部署都有。
    /// 打开后球写入时要多一次 token 级编码（约 +30% 写入耗时）。
    pub enabled: bool,
    /// 每个球最多保留多少 token 向量
    ///
    /// 32 是存储与召回质量的折中（`docs/16` §5.1）：
    /// 1024 维 × 32 token × 4 字节 = 128 KB/球；
    /// 1 万球 → 1.28 GB。再大就超出「本地单机」的内存预算。
    ///
    /// 截断取**前 N 个** token，不是随机采样——前 N 个包含标题、首句、
    /// 主谓宾，信息密度最高。
    pub max_tokens: usize,
    /// 叠加系数 β
    ///
    /// `combined = cos + β·max(0, maxsim_norm − cos)`。
    ///
    /// 0.5 的含义：「词级证据比整体语义强多少，就补一半」。
    /// 取 1.0 会让 MaxSim 完全覆盖余弦（丢掉整体语义），
    /// 取 0 等于关掉通道。
    pub beta: f64,
    /// 尺度校正偏置（`combined_calibrated` 的 `bias`）
    ///
    /// 实测 bge-m3 的 `maxsim_norm` 均值比 `cos` 低约 0.03，
    /// 不校正的话叠加项只有 19% 的情况非零。换模型需重测。
    ///
    /// 0.15 的依据：实测 beta=0.5/bias=0.15 时 Top-1 从 85% 提到 90%，
    /// 且 A 类（语义改写）从 87.5% 提到 100%；bias=0.03 时通道几乎不触发。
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
    /// `docs/16` §5.2.3 要点 4：余弦极低说明「根本不是同一件事」，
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
            beta: 0.5,
            bias: 0.15,
            top_k: 64,
            gate_min_cos: 0.2,
            fingerprint_check: true,
            dim: 0,
        }
    }
}

/// 词面召回配置（`docs/16` §3.5）
///
/// 第二条通道：BM25 词面匹配。与多向量的区别是**不需要模型**——
/// 纯统计，靠词频和文档频率。
///
/// # 为什么需要它
///
/// 嵌入模型对「专有名词、型号、编号、错误码」这类**低频精确串**天然不敏感：
/// `HTTP 502` 和 `HTTP 503` 在语义空间里几乎重合。BM25 靠精确词匹配
/// 把这类查询救回来（`docs/16` §3.1 场景 5/12）。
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
    /// 取值比多向量略高（0.6），因为 BM25 的精确匹配证据更可靠。
    pub beta: f64,
    /// 尺度校正偏置
    ///
    /// 与 `MultiVectorConfig::bias` 同构。BM25 的归一化分数
    /// `1 - exp(-score/8)` 典型在 0.3–0.6，而余弦在 0.5–0.9，
    /// 不校正时 `max(0, bm25 − cos)` 几乎恒为 0。
    ///
    /// 0.25 的依据：单个强匹配词的 BM25 归一化分约 0.35–0.55，
    /// 与典型余弦的差距约 0.2–0.3。
    pub bias: f64,
}

impl Default for LexicalConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            k1: 1.2,
            b: 0.75,
            top_k: 64,
            beta: 0.6,
            bias: 0.25,
        }
    }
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
    /// 已废除（`docs/14` 12.15）。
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
        }
    }
}

/// 球合并配置（`docs/13-球合并机制.md` §5）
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
    /// 就断了）；太大则检索成本线性上涨。8 是 docs/13 §6 给出的起点。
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
/// 由 `dayu-serve` 常驻进程按间隔自己跑，不依赖任何 agent 客户端活着。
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
            start_top_n: 3,
            start_ball_threshold: 0.3,
            start_ball_relative_threshold: 0.85,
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
            create: CreateConfig::default(),
            multivec: MultiVectorConfig::default(),
            lexical: LexicalConfig::default(),
        }
    }
}
