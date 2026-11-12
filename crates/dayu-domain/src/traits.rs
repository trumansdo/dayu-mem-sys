//! 抽象 trait 定义
//!
//! 四个核心 trait：
//! - StorageBackend + StorageTx：存储抽象
//! - JudgeBackend：判别器抽象
//! - EmbeddingBackend：嵌入抽象
//! - Clock：时间抽象（可测试性）

use crate::types::*;
use crate::error::*;
use async_trait::async_trait;

// ============================================================
// 存储抽象
// ============================================================

/// 存储后端：流动和结算通过此 trait 读写数据，不感知底层实现
#[async_trait]
pub trait StorageBackend: Send + Sync {
    /// 读取单个球
    async fn get_ball(&self, id: BallId) -> Result<Option<Ball>, StorageError>;

    /// 批量读取球
    async fn get_balls(&self, ids: &[BallId]) -> Result<Vec<Ball>, StorageError>;

    /// 加载子图：从起始球出发，加载 N 跳邻居
    async fn load_subgraph(
        &self,
        starts: &[BallId],
        depth: usize,
    ) -> Result<SubGraph, StorageError>;

    /// 按嵌入向量检索 Top-K 球
    async fn search_by_embedding(
        &self,
        query: &[f32],
        top_k: usize,
    ) -> Result<Vec<(BallId, f32)>, StorageError>;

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

    /// 原子增量更新球大小（**物化衰减**）
    ///
    /// 写入值为 `size_effective(now) + delta`，并刷新 `last_watered = now`。
    /// 不做物化的话，一个衰减到接近零的球被强化后，`size` 会从历史峰值继续累加，
    /// 等于“衰减从未发生”——违反 docs/07 第五层「衰减必须物化」。
    /// `s_decay_days` 用于物化前的 `size_effective` 计算（条目 12：
    /// S 自身也在退化，衰减要用 `S_effective` 而非 `S_stored`）。
    async fn increment_ball_size(
        &mut self,
        id: BallId,
        delta: f64,
        now: chrono::DateTime<chrono::Utc>,
        s_decay_days: f64,
    ) -> Result<(), StorageError>;

    /// 点亮计数 +1（封顶），**不刷新 `last_watered`、不改 size 与 S**（条目 25）
    ///
    /// 与 `increment_ball_size` 分开：被水流到达 ≠ 被强化。只被点亮没被强化的球
    /// （相关性没过阈值）如果也刷新 `last_watered`，会「永葆青春」，衰减机制失效。
    async fn increment_lit_count(&mut self, id: BallId, cap: usize) -> Result<(), StorageError>;

    /// 更新球的稳定度 S（衰减时间常数，天）
    ///
    /// 与 `increment_ball_size` 分开是因为两者语义不同：
    /// size 是“现在多强”，S 是“变弱多快”。分开调用可单独观测、单独对照。
    async fn update_ball_stability(
        &mut self,
        id: BallId,
        stability: f64,
    ) -> Result<(), StorageError>;

    /// 更新球的状态
    ///
    /// 归档/唤醒都走这一个方法，不引入临时状态：归档球被检索命中即直接
    /// 翻回 `Active`，下一次流动它就当作普通球参与。
    async fn update_ball_status(
        &mut self,
        id: BallId,
        status: BallStatus,
    ) -> Result<(), StorageError>;

    /// 插入或更新管道
    async fn upsert_pipe(&mut self, pipe: &Pipe) -> Result<(), StorageError>;

    /// 物理删除球（`docs/13` R6）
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
    async fn append_cold_contents(
        &mut self,
        ball_id: BallId,
        contents: Vec<Content>,
    ) -> Result<(), StorageError>;

    /// 记录一次注入快照（条目 91：隐式纠正的输入）
    ///
    /// 保留最近若干轮（由实现侧决定上限），供 `archive_turn` 时的矛盾检测使用。
    async fn append_injection_snapshot(
        &mut self,
        snapshot: InjectionSnapshot,
    ) -> Result<(), StorageError>;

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
/// **只应在测试进程里启用**：`dayu-serve` 通过环境变量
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
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = Some(t);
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
