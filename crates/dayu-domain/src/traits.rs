//! 抽象 trait 定义
//!
//! 四个核心 trait：
//! - StorageBackend + StorageTx：存储抽象
//! - JudgeBackend：判别器抽象
//! - EmbeddingBackend：嵌入抽象
//! - Clock：时间抽象（可测试性）

use crate::error::*;
use crate::multivec::MultiVector;
use crate::types::*;
use async_trait::async_trait;

// ============================================================
// 存储抽象
// ============================================================

/// 存储后端：流动和结算通过此 trait 读写数据，不感知底层实现
#[async_trait]
pub trait StorageBackend: Send + Sync {
    /// 刷盘：按后端自己的策略决定刷不刷（可能因计数而跳过）
    ///
    /// 默认空实现——内存实现与测试替身没有可刷的东西。
    fn flush(&self) -> Result<(), StorageError> {
        Ok(())
    }

    /// 无条件刷盘：进程退出前调用
    ///
    /// 与 [`flush`](Self::flush) 的区别是**不受降频策略影响**。默认与
    /// `flush` 相同；有降频逻辑的后端必须覆写。
    fn flush_force(&self) -> Result<(), StorageError> {
        self.flush()
    }

    /// 读取单个球
    async fn get_ball(&self, id: BallId) -> Result<Option<Ball>, StorageError>;

    /// 批量读取球
    async fn get_balls(&self, ids: &[BallId]) -> Result<Vec<Ball>, StorageError>;

    /// 加载子图：从起始球出发，加载 N 跳邻居
    async fn load_subgraph(&self, starts: &[BallId], depth: usize) -> Result<SubGraph, StorageError>;

    /// 按嵌入向量检索 Top-K 球
    async fn search_by_embedding(&self, query: &[f32], top_k: usize) -> Result<Vec<(BallId, f32)>, StorageError>;

    /// 获取活跃球总数
    async fn active_ball_count(&self) -> Result<usize, StorageError>;

    /// 分配新的球 ID（单调递增；未提交也会消耗，可接受）
    async fn allocate_ball_id(&self) -> Result<BallId, StorageError>;

    /// 分配新的管道 ID
    async fn allocate_pipe_id(&self) -> Result<PipeId, StorageError>;

    /// 按状态列出球（`None` = 全部，含归档）
    ///
    /// 归档扫描需要遍历全部活跃球；检索路径不用它，用 `search_by_embedding`。
    async fn list_balls(&self, status: Option<BallStatus>) -> Result<Vec<Ball>, StorageError>;

    /// 列出全部管道
    ///
    /// 用于观测与对照实验：管道粗细是否随「被走通」而增长，
    /// 是「联想被强化」最直接的证据，光看球的大小看不出来。
    async fn list_pipes(&self) -> Result<Vec<Pipe>, StorageError>;

    /// 读某个球的冷层内容（条目 85）
    ///
    /// 冷层是「被淘汰出内容列表的旧内容」，按球 ID 索引。没有则返回空。
    async fn load_cold_contents(&self, ball_id: BallId) -> Result<Vec<Content>, StorageError>;

    /// 批量读冷层内容（`hydrate_cold_contents` 用）
    ///
    /// # 为什么不是「对每个球调 `load_cold_contents`」
    ///
    /// 那个写法是 N+1：子图里有几十个球，每个球一次 `db.lock()`。
    /// TriviumDB 的 `get` 本身是 mmap 读、单次微秒级，但 `lock()` 是
    /// **全局互斥**——recall 与 archive 并发时，N 次加锁意味着 N 次
    /// 让出临界区的机会，延迟被放大成 N 倍。
    ///
    /// TriviumDB 0.9.0 **没有** `get_many`（`docs/36` §6.2 的读取组只有
    /// `get` / `get_payload`），所以「批量」能做到的是**一次加锁 + 循环**，
    /// 不是减少 I/O 次数。收益是锁竞争，不是磁盘读。
    ///
    /// 返回 `(ball_id, contents)`，只含**有冷层内容**的球——调用方不用
    /// 自己过滤空列表。
    async fn load_cold_contents_batch(
        &self,
        ids: &[BallId],
    ) -> Result<Vec<(BallId, Vec<Content>)>, StorageError>;

    /// 读某个球的多向量（`docs/35` §5.1）
    ///
    /// 多向量是 1024 维 × N token 的稠密矩阵，与球的其余字段体积相差
    /// 两个数量级，所以**单独存一个节点**（`MULTIVECTOR_BASE - ball_id`），
    /// 而不是塞进 `Ball` 的 payload。这样 `list_balls` / `load_subgraph`
    /// 这类路径不会被迫把几十 MB 的向量一起读上来。
    ///
    /// 没开启多向量通道时返回 `None`。
    async fn get_multivector(&self, ball_id: BallId) -> Result<Option<MultiVector>, StorageError>;

    /// 批量读多向量（顺序与 `ids` 一致，缺失位置为 `None`）
    ///
    /// 检索路径一次要取 Top-K 个球的多向量，逐个 `await` 会让往返次数
    /// 等于候选数。批量读把往返压到一次。
    async fn get_multivectors(
        &self,
        ids: &[BallId],
    ) -> Result<Vec<Option<MultiVector>>, StorageError>;

    /// 最近一次注入快照（没有则 `None`）
    ///
    /// 隐式纠正用：`archive_turn` 拿到它才知道「上一轮注入了什么」。
    async fn latest_injection_snapshot(&self) -> Result<Option<InjectionSnapshot>, StorageError>;

    /// 全部纠正审计记录（按追加顺序）
    ///
    /// 条目 87：日志不删除，即使球被硬删——它是「这个球曾经存在过、
    /// 曾经被纠正过」的唯一记录。所以这里是全量读取，不做过滤。
    async fn list_correction_logs(&self) -> Result<Vec<CorrectionLog>, StorageError>;

    /// 当前图版本号（docs/01 条目 78「版本冲突重算」）
    ///
    /// 任何一次成功的写事务都会递增它。流动开始时记下 V_start，
    /// 结算开事务时比对 V_now：不相等说明流动期间图被改过，
    /// 基于旧状态算出的强化增量已失效，必须重读重算。
    ///
    /// 为什么需要它：结算增量基于流动时读到的 size / 粗细 / S / blocked_count，
    /// 这些值在流动期间被另一个进程改过时，旧增量会把新状态往回拽。
    async fn graph_version(&self) -> Result<u64, StorageError>;

    /// 开启写事务
    async fn begin_transaction(&self) -> Result<Box<dyn StorageTx>, StorageError>;
}

/// 存储写事务
#[async_trait]
pub trait StorageTx: Send + Sync {
    /// 插入或更新球
    async fn upsert_ball(&mut self, ball: &Ball) -> Result<(), StorageError>;

    /// 插入或替换球的多向量（`docs/35` §5.1）
    ///
    /// 与 `upsert_ball` 分开调用而不是合并：多向量的编码是**异步且可能失败**的
    /// （模型没加载、文本过长），失败了球本身仍应写入。拆开让「球写入」
    /// 和「向量写入」各自独立成败。
    async fn upsert_multivector(
        &mut self,
        ball_id: BallId,
        mv: &MultiVector,
    ) -> Result<(), StorageError>;

    /// 累加球水量（**只记变化量，不物化**）
    ///
    /// 与旧 `increment_ball_size` 的区别：旧版在这里读基线、算 `room`、
    /// 算出最终 `size` 存进 dirty map；两个并发结算各读同一个旧基线，
    /// 后提交的覆盖先提交的，丢更新。
    ///
    /// 新版只累加 `raw_delta`（水量，不含 `room`），到 `commit` 持锁后
    /// 再读最新值、用最新的 `room` 算一次（`docs/01` 条目 4.1）。
    /// `strengthen` 决定是否累加 `raw_stability`——印象球/路过球只加水、不动 S。
    async fn add_ball_water(
        &mut self,
        id: BallId,
        raw_delta: f64,
        strengthen: bool,
        now: chrono::DateTime<chrono::Utc>,
        params: &WaterParams,
    ) -> Result<(), StorageError>;

    /// 点亮计数 +1（封顶），**不刷新 `last_watered`、不改 size 与 S**（条目 25）
    ///
    /// 与 `add_ball_water` 分开：被水流到达 ≠ 被强化。只被点亮没被强化的球
    /// （相关性没过阈值）如果也刷新 `last_watered`，会「永葆青春」，衰减机制失效。
    async fn increment_lit_count(&mut self, id: BallId, cap: usize) -> Result<(), StorageError>;

    /// 更新球的状态
    ///
    /// 归档/唤醒都走这一个方法，不引入临时状态：归档球被检索命中即直接
    /// 翻回 `Active`，下一次流动它就当作普通球参与。
    async fn update_ball_status(&mut self, id: BallId, status: BallStatus) -> Result<(), StorageError>;

    /// 插入或更新管道（**完整覆盖**，只用于新建 / 合并 / 重定向）
    ///
    /// 结算强化不能走这个——那会让并发结算互相覆盖。强化走
    /// [`Self::add_pipe_weight`] / [`Self::add_pipe_blocked`]。
    async fn upsert_pipe(&mut self, pipe: &Pipe) -> Result<(), StorageError>;

    /// 累加管道粗细（只记增量，`commit` 持锁后基于最新值物化）
    ///
    /// `docs/01` 条目 3.11 要求「原子增量 `w = w + ?`，不用读-改-写」。
    /// `a` / `b` 是端点（无向管道，`a < b`）：commit 按 id 反查边时需要。
    #[allow(clippy::too_many_arguments)]
    async fn add_pipe_weight(
        &mut self,
        id: PipeId,
        a: BallId,
        b: BallId,
        delta: f64,
        now: chrono::DateTime<chrono::Utc>,
        ceiling: f64,
    ) -> Result<(), StorageError>;

    /// 累加管道阻挡次数（条目 3.15：先衰减再叠加，`commit` 持锁后执行）
    #[allow(clippy::too_many_arguments)]
    async fn add_pipe_blocked(
        &mut self,
        id: PipeId,
        a: BallId,
        b: BallId,
        count: u32,
        now: chrono::DateTime<chrono::Utc>,
        cap: u32,
        decay_days: f64,
    ) -> Result<(), StorageError>;

    /// 物理删除球（`docs/32` R6）
    ///
    /// **调用方责任**：必须先把该球的边与内容归属处理完（合并到保留球），
    /// 再调此方法。实现侧会顺带断掉该球的所有管道边，但不会帮忙搬内容。
    ///
    /// 幂等：删除不存在的球不报错。合并流程里同一球可能被多簇引用，
    /// 让底层容忍重复删除比让每个调用方自己防重更省事。
    async fn delete_ball(&mut self, id: BallId) -> Result<(), StorageError>;

    /// 把内容转入冷层（条目 85）
    ///
    /// 淘汰不是删除：内容从球的 `content_list` 移除，但原文留在冷层，
    /// 按球 ID 可回源。这是「降低可提取性」而不是「销毁」。
    async fn append_cold_contents(&mut self, ball_id: BallId, contents: Vec<Content>) -> Result<(), StorageError>;

    /// 记录一次注入快照（条目 91：隐式纠正的输入）
    ///
    /// 保留最近若干轮（由实现侧决定上限），供 `archive_turn` 时的矛盾检测使用。
    async fn append_injection_snapshot(&mut self, snapshot: InjectionSnapshot) -> Result<(), StorageError>;

    /// 追加一条纠正审计记录（条目 87：审计先行，与状态变更同事务）
    ///
    /// 顺序不能反——先写日志再改状态。日志本身不删除，即使目标球被硬删。
    async fn append_correction_log(&mut self, log: CorrectionLog) -> Result<(), StorageError>;

    /// 提交事务
    async fn commit(self: Box<Self>) -> Result<(), StorageError>;

    /// 回滚事务
    async fn rollback(self: Box<Self>) -> Result<(), StorageError>;
}

// ============================================================
// 判别器抽象
// ============================================================

/// 判别器后端：异步旁路，判定是否产生新球
#[async_trait]
pub trait JudgeBackend: Send + Sync {
    /// 对候选片段进行判别
    async fn judge(&self, input: &JudgeInput) -> Result<Verdict, JudgeError>;

    /// 后端类型（用于指标标签）
    fn backend_kind(&self) -> BackendKind;

    /// 能力声明（条目 97）：默认全 false —— 只声明**确实会产出**的字段
    ///
    /// 默认全 false 是刻意的：新增后端若忘了实现，调用方会走「字段不可用」
    /// 分支，而不是拿到一堆默认值当成真判定。
    fn capabilities(&self) -> JudgeCapabilities {
        JudgeCapabilities::default()
    }
}

// ============================================================
// 嵌入抽象
// ============================================================

/// 嵌入后端：文本 → 语义向量
#[async_trait]
pub trait EmbeddingBackend: Send + Sync {
    /// 单条文本嵌入
    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError>;

    /// 批量文本嵌入
    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError>;

    /// 嵌入向量维度
    fn dimension(&self) -> usize;
}

// ============================================================
// 多向量（token 级）编码
// ============================================================

/// 多向量（token 级）编码后端
///
/// 与 [`EmbeddingBackend`] 分开定义，而不是在它上面加方法，理由有三：
///
/// 1. **能力不同**：HTTP / ORT 单向量后端**不提供** token 级表示，强行加方法
///    只能返回 `Err` 或 `None`，把「不支持」伪装成「运行时失败」。
/// 2. **模型可以不同**：单向量是 bge-m3（1024 维），多向量是 ColBERT（128 维），
///    两者来自不同模型、不同生命周期。
/// 3. **可选降级**：多向量后端不存在时，调用方回退单通道（`docs/35` §3.4），
///    这个「没有」是类型层面的 `Option<Arc<dyn MultiVectorBackend>>`，
///    不是运行时的 `Result::Err`。
///
/// **实现约束**：返回的每个 token 向量必须已 L2 归一化。
/// 否则 `dot != cosine`，`maxsim_norm` 的 `[0, 1]` 假设失效
/// （`docs/35` §5.2.3 要点 7）。实现方在返回前必须归一化。
#[async_trait]
pub trait MultiVectorBackend: Send + Sync {
    /// 编码单条文本为 token 级多向量
    async fn encode_tokens(&self, text: &str) -> Result<MultiVector, EmbeddingError>;

    /// 批量编码
    ///
    /// 默认实现逐条调用 [`encode_tokens`](Self::encode_tokens)；
    /// 有批处理能力的后端应覆盖它。
    async fn encode_tokens_batch(
        &self,
        texts: &[String],
    ) -> Result<Vec<MultiVector>, EmbeddingError> {
        let mut out = Vec::with_capacity(texts.len());
        for t in texts {
            out.push(self.encode_tokens(t).await?);
        }
        Ok(out)
    }

    /// 每 token 维度
    fn token_dim(&self) -> usize;
}

// ============================================================
// 时间抽象
// ============================================================

/// 时钟抽象：使时间相关逻辑可测试
pub trait Clock: Send + Sync {
    fn now(&self) -> chrono::DateTime<chrono::Utc>;
}

/// 真实系统时钟
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
    }
}

/// 可设置的假时钟（评测 / 回放）
///
/// 用途：把历史对话按时间顺序灌入，让「衰减、归档、强化」按对话的真实
/// 时间轴演化，而不是按真实墙钟。没有它，任何长周期机制都没法在
/// 几分钟内验证。
///
/// **只应在测试进程里启用**：`dayu-mem-serve` 通过环境变量
/// `DAYU_TEST_CLOCK=1` 决定是否使用它。生产环境用 `SystemClock`，
/// 否则外部请求可以把时钟拨到任何地方。
#[derive(Debug, Default)]
pub struct MockClock {
    inner: std::sync::RwLock<Option<chrono::DateTime<chrono::Utc>>>,
}

impl MockClock {
    /// 从真实时间开始（未设置时回落到 `Utc::now()`）
    pub fn new() -> Self {
        Self::default()
    }

    /// 拨到指定时刻
    ///
    /// 锁中毒时直接取回内部值——时钟数据是单个 `Option<DateTime>`，
    /// 不存在「写了一半」的中间状态，恢复它是安全的。
    pub fn set(&self, t: chrono::DateTime<chrono::Utc>) {
        *self
            .inner
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(t);
    }
}

impl Clock for MockClock {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or_else(chrono::Utc::now)
    }
}
