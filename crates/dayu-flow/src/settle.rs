//! 结算引擎
//!
//! 对流动点亮结果进行结算：
//! 1. 路径相关性计算
//! 2. 多路径取最大值
//! 3. 强化（球大小 + 管道粗细）
//! 4. 饱和（上限裁剪）
//! 5. 注入排序
//! 6. 渲染注入块

use dayu_domain::error::*;
use dayu_domain::traits::*;
use dayu_domain::types::*;
use dayu_observability::{
    METRIC_INJECTION_TOKEN_USED, METRIC_PATH_SUPPLEMENT_LOSS_RATIO, METRIC_REINFORCED_BALL_COUNT,
    METRIC_REINFORCED_PIPE_COUNT, MetricsRecorder,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

// ============================================================
// 结算引擎
// ============================================================

/// 结算引擎：将点亮结果转化为持久化变更
pub struct SettleEngine {
    config: Arc<Config>,
    metrics: Option<Arc<dyn MetricsRecorder>>,
    clock: Arc<dyn dayu_domain::traits::Clock>,
}

/// 一条路径的结算度量。
///
/// 拆成两个量是因为它们回答不同问题（docs/03 §7.1）：
/// - `semantic_sim`：这条记忆够不够相关、值得被强化（**资格**）
/// - `path_relevance = semantic_sim × 跳数折扣`：强化多少、排序多靠前（**幅度**）
///
/// 路径长度不该否定“想起来”，只该决定“想得多深”——否则最深的球
/// 在 `strengthen_eligibility_threshold > min_discount` 时永远过不了资格线。
#[derive(Clone, Copy, Debug)]
struct PathRelevance {
    ball_id: BallId,
    /// `None` = 无法计算（嵌入维度不匹配 / 球不在子图中），不是“相关度为 0”。
    /// 两者必须区分：无法计算时不能给最低强化值，否则切模型后所有球都被微弱强化。
    semantic_sim: Option<f64>,
    path_relevance: f64,
}

/// 记忆档位（docs/03 §7.1）：由语义相似度划分，决定强化幅度与是否参与注入
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BallTier {
    /// 强化球：拿到完整强化，参与注入
    Strengthened,
    /// 印象球：拿到最低强化值，参与注入
    Impression,
    /// 最低强化球：拿到最低强化值，**不参与注入**
    Minimum,
}

impl BallTier {
    /// 日志/指标用名称
    fn as_str(self) -> &'static str {
        match self {
            Self::Strengthened => "strengthened",
            Self::Impression => "impression",
            Self::Minimum => "minimum",
        }
    }
}

/// 结算结果
#[derive(Debug)]
pub struct SettleResult {
    /// 拿到路径强化的球数量（语义相似度 ≥ 强化球下限）
    pub reinforced_balls: usize,
    /// 拿到最低强化值的印象球数量（`impression_threshold ≤ sim < 强化球下限`）
    pub impression_balls: usize,
    /// 拿到最低强化值的最低强化球数量（`sim < impression_threshold`，不注入）
    pub min_reinforced_balls: usize,
    /// 强化的管道数量
    pub reinforced_pipes: usize,
    /// 记账“被挡一次”的管道数量
    pub blocked_pipes: usize,
    /// 生成的注入块
    pub injection_blocks: Vec<InjectionBlock>,
    /// 总 token 数
    pub total_tokens: usize,
    /// 本次结算是否因图版本变化而重读了状态（docs/01 条目 78）
    pub version_reloaded: bool,
    /// 本次新建的共激活管道数（docs/01 条目 35②，默认关闭）
    pub co_activated_pipes: usize,
}

impl SettleEngine {
    pub fn new(config: Arc<Config>) -> Self {
        Self {
            config,
            metrics: None,
            clock: Arc::new(dayu_domain::traits::SystemClock),
        }
    }

    /// 注入时钟（测试/回放用）
    pub fn with_clock(mut self, clock: Arc<dyn dayu_domain::traits::Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// 设置指标记录器
    pub fn with_metrics(mut self, metrics: Arc<dyn MetricsRecorder>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// 执行结算
    ///
    /// `query_text` 是触发本次流动的原始查询文本，只用于渲染措辞的
    /// 「关于 X」——`docs/01` 条目 77 的 X 是「用户当前在问的事」，
    /// 不是记忆内容的开头。`None` 表示调用方不提供（测试、基准、批量回放），
    /// 此时措辞退化为不带主题的短句，而不是拿内容开头冒充主题。
    pub async fn settle(
        &self,
        storage: &dyn StorageBackend,
        lit_balls: &[LitBall],
        sub: &SubGraph,
        queries: &[&[f32]],
        blocked_pipes: &[PipeId],
        query_text: Option<&str>,
    ) -> Result<SettleResult, SettleError> {
        if lit_balls.is_empty() {
            return Err(SettleError::NoLitBalls);
        }

        // 条目 78「版本冲突重算」
        //
        // 流动开始时读到的 `sub` 带着当时的图版本。结算开写事务前再读一次：
        // 不相等说明流动期间图被其他进程改过（并发结算 / 离线巩固），
        // 基于旧状态算出的强化增量会把新状态往回拽——
        // 所以重读本次涉及的球与管道，用最新状态重算。
        //
        // `graph_version == 0` 表示测试手工构造的子图，跳过校验。
        let reloaded;
        let mut version_reloaded = false;
        let sub = if sub.graph_version != 0 {
            let v_now = storage.graph_version().await?;
            if v_now != sub.graph_version {
                let ids: Vec<BallId> = lit_balls
                    .iter()
                    .map(|l| l.ball_id)
                    .collect();
                reloaded = storage
                    .load_subgraph(&ids, 1)
                    .await?;
                version_reloaded = true;
                &reloaded
            } else {
                sub
            }
        } else {
            sub
        };

        let path_relevance = self.calculate_path_relevance(lit_balls, sub, queries);
        let max_relevance = self.max_relevance_per_ball(&path_relevance);

        // 注入块是纯计算（只依赖 max_relevance 与 sub），先算出来：
        // 共激活建边要知道「谁进了注入 Top-K」，而它必须和强化同事务写入。
        let sorted = self.sort_for_injection(&max_relevance, sub);
        let injection_blocks = self.render_injection_blocks(&sorted, lit_balls, sub, query_text);

        let mut tx = storage
            .begin_transaction()
            .await?;
        let (reinforced_balls, impression_balls, min_reinforced_balls) = self
            .reinforce_balls(&mut *tx, &max_relevance, lit_balls, sub)
            .await?;
        let reinforced_pipes = self
            .reinforce_pipes(&mut *tx, &max_relevance, lit_balls, sub)
            .await?;
        let blocked_pipes = self
            .record_blocked_pipes(&mut *tx, blocked_pipes, sub)
            .await?;
        let co_activated_pipes = self
            .link_co_activated(storage, &mut *tx, lit_balls, &injection_blocks, sub)
            .await?;
        // 条目 25：所有被点亮的球计一次「被到达」，包括没被强化的
        self.record_lit_counts(&mut *tx, lit_balls)
            .await?;
        tx.commit().await?;

        let total_tokens: usize = injection_blocks
            .iter()
            .map(|b| b.token_count)
            .sum();

        // 记录结算指标
        if let Some(ref m) = self.metrics {
            // 补充损失比：按粗管基准损失率估算（精确值需在流动层累计）。
            // 仅用于观测指标，不参与任何决策——水的唯一职责是点亮（docs/03 §6.1）。
            let total_loss: f64 = lit_balls
                .iter()
                .map(|l| l.water * self.config.base_loss)
                .sum();
            let total_supplement: f64 = lit_balls
                .iter()
                .map(|l| l.supplement)
                .sum();
            if total_loss + total_supplement > 0.0 {
                let loss_ratio = total_loss / (total_loss + total_supplement);
                let supplement_ratio = total_supplement / (total_loss + total_supplement);
                m.record_gauge(METRIC_PATH_SUPPLEMENT_LOSS_RATIO, loss_ratio, &[("dominant", "loss")]);
                m.record_gauge(METRIC_PATH_SUPPLEMENT_LOSS_RATIO, supplement_ratio, &[("dominant", "supplement")]);
            }
            m.record_gauge(METRIC_INJECTION_TOKEN_USED, total_tokens as f64, &[]);
            m.record_gauge(METRIC_REINFORCED_BALL_COUNT, reinforced_balls as f64, &[]);
            m.record_gauge(METRIC_REINFORCED_PIPE_COUNT, reinforced_pipes as f64, &[]);
        }

        Ok(SettleResult {
            reinforced_balls,
            impression_balls,
            min_reinforced_balls,
            reinforced_pipes,
            blocked_pipes,
            injection_blocks,
            total_tokens,
            version_reloaded,
            co_activated_pipes,
        })
    }

    fn calculate_path_relevance(
        &self,
        lit_balls: &[LitBall],
        sub: &SubGraph,
        queries: &[&[f32]],
    ) -> Vec<PathRelevance> {
        let ball_map: HashMap<BallId, &Ball> = sub
            .balls
            .iter()
            .map(|b| (b.id, b))
            .collect();

        // 流动加权语境：原始查询占主导，路径只做轻微染色（docs/03 §7.1）。
        // 权重 = 各球在路径上获得的水量占比；水量越分散、染色越弱。
        let context = self.build_flow_context(lit_balls, &ball_map, queries);

        lit_balls
            .iter()
            .map(|lit| {
                // 相关性口径：`cos(流动加权语境, 球)`（docs/03 §7.1）。
                // 多源时语境的基座是**各源均值**（见 `build_flow_context`），
                // 这样第二个源召回的球不会被当成“与当前输入无关”过滤掉。
                let sim: Option<f64> = ball_map
                    .get(&lit.ball_id)
                    .and_then(|ball| dayu_domain::math::cosine_similarity(&context, &ball.embedding).map(f64::from));
                if sim.is_none() {
                    tracing::warn!(
                        ball_id = ?lit.ball_id,
                        ball_dim = ball_map.get(&lit.ball_id).map(|b| b.embedding.len()).unwrap_or(0),
                        query_dim = context.len(),
                        "维度不匹配，该球相关性无法计算（跳过结算）"
                    );
                }

                // 路径长度折扣
                let hop_discount =
                    (1.0 - self.config.discount_per_hop * lit.depth as f64).max(self.config.min_discount);

                // 路径相关性 = 语义相关性 × 路径长度折扣（docs/03 §7.1）。
                //
                // **不乘 water**：water 是“这次流动中到达的力度”，量纲随
                // total_water_budget / split_mode / 损失参数漂移；乘进来会让
                // `strengthen_eligibility_threshold` 失去语义——强线索（W₀×3）时，
                // 语义仅 0.25 相关的球 relevance 也能达 0.75 而被判为“强化球”。
                // 相关性只回答“这个球与当前输入有多相关”，不回答“被激活得多强”。
                PathRelevance {
                    ball_id: lit.ball_id,
                    semantic_sim: sim,
                    path_relevance: sim.unwrap_or(0.0) * hop_discount,
                }
            })
            .collect()
    }

    /// 加权语境 = `(1-α) × 原始查询 + α × 路径上各球嵌入的水量加权平均`
    ///
    /// `α = 0` 时退化为原始查询（对照基线）；`α` 上限 0.3，
    /// 保证原始查询始终占主导，路径只做轻微染色。
    fn build_flow_context(
        &self,
        lit_balls: &[LitBall],
        ball_map: &HashMap<BallId, &Ball>,
        queries: &[&[f32]],
    ) -> Vec<f32> {
        // 多源时用各源的均值作为“原始查询”——语境是“这一轮输入整体在说什么”，
        // 不是“第一个源说了什么”。相关性逐球取 max（见 `calculate_path_relevance`）。
        let query_embedding = mean_query(queries);
        let alpha = self
            .config
            .flow_context_blend_alpha
            .clamp(0.0, 0.3) as f32;
        if alpha == 0.0 {
            return query_embedding.to_vec();
        }
        let dim = query_embedding.len();
        let total_water: f64 = lit_balls
            .iter()
            .map(|l| l.water.max(0.0))
            .sum();
        if total_water <= 0.0 {
            return query_embedding.to_vec();
        }

        let mut blended = vec![0.0f32; dim];
        let mut weight_sum = 0.0f64;
        for lit in lit_balls {
            let Some(ball) = ball_map.get(&lit.ball_id) else {
                continue;
            };
            if ball.embedding.len() != dim {
                continue;
            }
            let w = lit.water.max(0.0) / total_water;
            for (acc, e) in blended
                .iter_mut()
                .zip(&ball.embedding)
            {
                *acc += (w as f32) * e;
            }
            weight_sum += w;
        }
        if weight_sum <= 0.0 {
            return query_embedding.to_vec();
        }

        let norm = weight_sum as f32;
        blended
            .iter()
            .zip(query_embedding)
            .map(|(b, q)| (1.0 - alpha) * q + alpha * (b / norm))
            .collect()
    }

    /// 多路径取最大值：按 `path_relevance` 选出最强的那条路径，
    /// 语义与折扣**都取自同一条路径**，避免“语义来自 A 路径、折扣来自 B 路径”的拼接。
    fn max_relevance_per_ball(&self, path_relevance: &[PathRelevance]) -> HashMap<BallId, PathRelevance> {
        let mut max_map: HashMap<BallId, PathRelevance> = HashMap::new();
        for r in path_relevance {
            max_map
                .entry(r.ball_id)
                .and_modify(|cur| {
                    if r.path_relevance > cur.path_relevance {
                        *cur = *r;
                    }
                })
                .or_insert(*r);
        }
        max_map
    }

    /// 按语义相似度划分记忆档位（docs/03 §7.1）。
    ///
    /// 强化球：拿到完整强化，参与注入
    /// 印象球：拿到最低强化值，参与注入（“有点印象”但不是完整记忆）
    /// 最低强化球：拿到最低强化值，**不参与注入**
    fn tier_of(&self, semantic_sim: f64) -> BallTier {
        if semantic_sim
            >= self
                .config
                .strengthen_eligibility_threshold
        {
            BallTier::Strengthened
        } else if semantic_sim >= self.config.impression_threshold {
            BallTier::Impression
        } else {
            BallTier::Minimum
        }
    }

    /// 条目 25：点亮计数 —— 所有被到达的球 +1（封顶），不刷新 `last_watered`
    ///
    /// 放在强化之后：被强化的球已经在 `increment_ball_size` 里改过 size，
    /// 这里只补计数，读的是本事务里的最新状态。
    async fn record_lit_counts(&self, tx: &mut dyn StorageTx, lit_balls: &[LitBall]) -> Result<usize, SettleError> {
        let cap = self.config.lit_count_cap;
        let mut counted = 0;
        for lit in lit_balls {
            tx.increment_lit_count(lit.ball_id, cap)
                .await?;
            counted += 1;
        }
        Ok(counted)
    }

    /// 条目 35②：共激活建边（默认关闭）
    ///
    /// 同一次激活里，两个球**都产生补充**且**都进了注入 Top-K**，说明它们
    /// 确实一起被想起了——在它们之间建一条极细的管道（`co_activation_initial`）。
    ///
    /// 语义是「它们一起被想起过」，单次共现不足以建立强关联，所以初始权重
    /// 极低、需要多次共激活才能变粗。默认关闭：会增加图密度，MVP 先不开。
    async fn link_co_activated(
        &self,
        storage: &dyn StorageBackend,
        tx: &mut dyn StorageTx,
        lit_balls: &[LitBall],
        blocks: &[InjectionBlock],
        sub: &SubGraph,
    ) -> Result<usize, SettleError> {
        if !self
            .config
            .create
            .enable_co_activation_pipe
        {
            return Ok(0);
        }
        let injected: HashSet<BallId> = blocks
            .iter()
            .flat_map(|b| b.ball_ids.iter().copied())
            .collect();
        let supplemented: HashSet<BallId> = lit_balls
            .iter()
            .filter(|l| l.supplement > 0.0)
            .map(|l| l.ball_id)
            .collect();
        let mut both: Vec<BallId> = injected
            .intersection(&supplemented)
            .copied()
            .collect();
        both.sort_unstable_by_key(|b| b.0);
        if both.len() < 2 {
            return Ok(0);
        }

        let mut existing: HashSet<(BallId, BallId)> = sub
            .pipes
            .iter()
            .map(|p| (p.a, p.b))
            .collect();
        let now = self.clock.now();
        let mut created = 0;
        for i in 0..both.len() {
            for j in (i + 1)..both.len() {
                let (a, b) = (both[i], both[j]);
                if !existing.insert((a, b)) {
                    continue;
                }
                let pipe = Pipe {
                    id: storage
                        .allocate_pipe_id()
                        .await?,
                    a,
                    b,
                    pipe_base_thickness: self
                        .config
                        .create
                        .co_activation_initial,
                    pipe_stability: self
                        .config
                        .create
                        .ball_stability_init,
                    last_blocked_at: None,
                    blocked_pass_count_stored: 0,
                    last_flowed: now,
                    source: PipeSource::CoActivation,
                    status: PipeStatus::Active,
                    revision: 0,
                };
                tx.upsert_pipe(&pipe).await?;
                created += 1;
            }
        }
        Ok(created)
    }

    async fn reinforce_balls(
        &self,
        tx: &mut dyn StorageTx,
        max_relevance: &HashMap<BallId, PathRelevance>,
        lit_balls: &[LitBall],
        sub: &SubGraph,
    ) -> Result<(usize, usize, usize), SettleError> {
        let now = self.clock.now();
        let gamma = self
            .config
            .size_saturation_gamma;
        let ball_map: HashMap<BallId, &Ball> = sub
            .balls
            .iter()
            .map(|b| (b.id, b))
            .collect();
        let mut strengthened = 0;
        let mut impression = 0;
        let mut minimum = 0;
        for lit in lit_balls {
            let Some(r) = max_relevance.get(&lit.ball_id) else {
                continue;
            };
            // 无法计算相关性（维度不匹配）：跳过，既不强也不弱——
            // 给最低强化值会让切模型后所有球凭空长一圈
            let Some(semantic_sim) = r.semantic_sim else {
                continue;
            };

            // 资格看语义相似度，幅度看路径相关性——两种信号各管一件事。
            // 若把资格也交给 `sim × 折扣`，深度 4/5 的球在
            // `strengthen_eligibility_threshold(0.7) > min_discount(0.5)` 时永远过不了线。
            let tier = self.tier_of(semantic_sim);
            let raw_delta = match tier {
                BallTier::Strengthened => {
                    self.config.base_reinforcement
                        * r.path_relevance
                        * (1.0
                            + lit.supplement
                                * self
                                    .config
                                    .supplement_reinforce_ratio)
                }
                // 印象球 / 最低强化球：统一最低值，不乘路径折扣
                // （它们本来就“没被真正想起”，只是路过时留下的微弱痕迹）。
                // 相对 base_reinforcement 取值，避免与达标球最小增量量级倒挂。
                BallTier::Impression | BallTier::Minimum => {
                    self.config.base_reinforcement * self.config.min_strengthen_value
                }
            };

            // 饱和增长：越接近上限，同样多的水留下的痕迹越少（docs/03 §2.4）。
            // 用“剩余空间比例^gamma”缩放，gamma=1 为线性递减，gamma→0 退化为无饱和。
            // 注意：**只有 size 乘 room**。条目 15——球饱和不等于强化次数饱和，
            // S 仍要按原始强化量增长，否则到顶的球会「停止变牢固」，
            // 之后一旦衰减下来就再也回不去。
            let size_delta = match ball_map.get(&lit.ball_id) {
                Some(ball) => {
                    let room = (1.0
                        - ball.size_effective(
                            now,
                            self.config
                                .ball_stability_decay_days,
                        ) / ball.ball_size_ceiling.max(1e-9))
                    .max(0.0);
                    raw_delta * room.powf(gamma)
                }
                None => raw_delta,
            };

            if raw_delta
                >= self
                    .config
                    .min_reinforcement_threshold
            {
                if tracing::enabled!(tracing::Level::DEBUG) {
                    tracing::debug!(
                        ball_id = lit.ball_id.0,
                        tier = tier.as_str(),
                        semantic_sim,
                        path_relevance = r.path_relevance,
                        depth = lit.depth,
                        delta = size_delta,
                        raw_delta,
                        "球结算"
                    );
                }
                // 只记水量：`room`、衰减、S 增长全部推到 commit 持锁后算
                // （`docs/01` 条目 4.1：有冲突重读涉及球重算增量）。
                // 两个并发结算各自累加自己的 `raw_delta`，不会互相覆盖。
                tx.add_ball_water(
                    lit.ball_id,
                    raw_delta,
                    matches!(tier, BallTier::Strengthened),
                    now,
                    &self.water_params(),
                )
                .await?;
                match tier {
                    BallTier::Strengthened => strengthened += 1,
                    BallTier::Impression => impression += 1,
                    BallTier::Minimum => minimum += 1,
                }
            } else if tracing::enabled!(tracing::Level::DEBUG) {
                tracing::debug!(
                    ball_id = lit.ball_id.0,
                    tier = tier.as_str(),
                    raw_delta,
                    threshold = self
                        .config
                        .min_reinforcement_threshold,
                    "增量低于阈值，跳过强化"
                );
            }
        }
        Ok((strengthened, impression, minimum))
    }

    async fn reinforce_pipes(
        &self,
        tx: &mut dyn StorageTx,
        max_relevance: &HashMap<BallId, PathRelevance>,
        lit_balls: &[LitBall],
        sub: &SubGraph,
    ) -> Result<usize, SettleError> {
        let now = self.clock.now();
        // 只强化**真正被水冲过**的管道：`via_pipe` 记录每个球是从哪条边到达的。
        // 仅凭“两端都被点亮”不够——两端可能分别经不同路径到达，
        // 它们之间这条边根本没走过，加粗它等于给“没走过的路”发通行证。
        let traversed: HashSet<PipeId> = lit_balls
            .iter()
            .filter_map(|l| l.via_pipe)
            .collect();
        let mut count = 0;
        for pipe in &sub.pipes {
            if !traversed.contains(&pipe.id) {
                continue;
            }
            let (Some(rel_a), Some(rel_b)) = (max_relevance.get(&pipe.a), max_relevance.get(&pipe.b)) else {
                continue;
            };
            if rel_a.semantic_sim.is_none() || rel_b.semantic_sim.is_none() {
                continue;
            }
            let avg_rel = (rel_a.path_relevance + rel_b.path_relevance) / 2.0;

            if avg_rel
                >= self
                    .config
                    .min_pipe_reinforce_threshold
            {
                let delta = self
                    .config
                    .pipe_strengthen_factor
                    * avg_rel;
                // 只记增量：物化（先折到“现在”再加粗）与 clamp 在 commit 持锁后做
                tx.add_pipe_weight(
                    pipe.id,
                    pipe.a,
                    pipe.b,
                    delta,
                    now,
                    self.config
                        .pipe_thickness_ceiling,
                )
                .await?;
                count += 1;
            }
        }
        Ok(count)
    }

    /// 把 `Config` 里的结算参数打包给存储层（存储层不依赖配置类型）
    fn water_params(&self) -> WaterParams {
        WaterParams::from(&*self.config)
    }

    /// 记一次“被挡”：`blocked_count += 1`，下次有效阻力降低（docs/03 §3.5）。
    ///
    /// 只记账，不改粗细——被挡不说明这条关联没用，只说明这次水不够。
    async fn record_blocked_pipes(
        &self,
        tx: &mut dyn StorageTx,
        blocked_pipes: &[PipeId],
        sub: &SubGraph,
    ) -> Result<usize, SettleError> {
        let now = self.clock.now();
        let mut seen = HashSet::new();
        let mut count = 0;
        for id in blocked_pipes {
            if !seen.insert(*id) {
                continue;
            }
            let Some(pipe) = sub
                .pipes
                .iter()
                .find(|p| p.id == *id)
            else {
                continue;
            };
            // 先衰减再叠加 + 封顶，在 commit 持锁后做（条目 3.15）
            tx.add_pipe_blocked(
                pipe.id,
                pipe.a,
                pipe.b,
                1,
                now,
                self.config.blocked_cap as u32,
                self.config.blocked_decay,
            )
            .await?;
            count += 1;
        }
        Ok(count)
    }

    /// 注入排序只用 `semantic_sim`，**不乘路径折扣**（docs/03 §7.4）：
    /// “想不想得起来”已经由强化档位回答过了，排序只需回答“跟当前问题多相关”。
    /// 只排强化球与印象球；最低强化球不参与注入。
    fn sort_for_injection(&self, max_relevance: &HashMap<BallId, PathRelevance>, sub: &SubGraph) -> Vec<(BallId, f64)> {
        let now = self.clock.now();
        let a = self.config.sort_exponent_a;
        let b = self.config.sort_exponent_b;
        let ball_map: HashMap<BallId, &Ball> = sub
            .balls
            .iter()
            .map(|b| (b.id, b))
            .collect();

        let mut sorted: Vec<(BallId, f64)> = max_relevance
            .iter()
            .filter_map(|(&id, r)| {
                let sim = r.semantic_sim?;
                if self.tier_of(sim) == BallTier::Minimum {
                    return None;
                }
                // score = sim^a × (size_eff/ceiling)^b
                // b=0 时退化为 sim^a，即“只看相关性”；大小已通过补充机制
                // 间接影响过流动结果，默认不再二次计权（docs/03 §7.4）。
                let size_ratio = ball_map
                    .get(&id)
                    .map(|ball| {
                        (ball.size_effective(
                            now,
                            self.config
                                .ball_stability_decay_days,
                        ) / ball.ball_size_ceiling.max(1e-9))
                        .clamp(0.0, 1.0)
                    })
                    .unwrap_or(0.0);
                let score = sim.max(0.0).powf(a) * size_ratio.powf(b);
                Some((id, score))
            })
            .collect();
        sorted.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                // 同相关性时按 id 升序：HashMap 迭代顺序不定，
                // 不 tie-break 会让相同输入产生不同注入顺序，破坏可复现性
                .then(a.0.cmp(&b.0))
        });
        sorted
    }

    /// rel → 置信度档位
    ///
    /// 四档阈值都来自 `Config`，调用点不止渲染一处（统计也要用），
    /// 所以抽成方法而不是内联分支。
    fn confidence_of(&self, rel: f64) -> InjectionConfidence {
        if rel >= self.config.render_clear_threshold {
            InjectionConfidence::Clear
        } else if rel >= self.config.render_deep_impression_threshold {
            InjectionConfidence::DeepImpression
        } else if rel >= self.config.render_impression_threshold {
            InjectionConfidence::Impression
        } else {
            InjectionConfidence::FaintImpression
        }
    }

    fn render_injection_blocks(
        &self,
        sorted: &[(BallId, f64)],
        lit_balls: &[LitBall],
        sub: &SubGraph,
        query_text: Option<&str>,
    ) -> Vec<InjectionBlock> {
        let ball_map: HashMap<BallId, &Ball> = sub
            .balls
            .iter()
            .map(|b| (b.id, b))
            .collect();
        // 跳数表：评测要区分「直接想起来」和「联想浮上来」
        let hop_of: HashMap<BallId, usize> = lit_balls
            .iter()
            .map(|l| (l.ball_id, l.depth))
            .collect();

        // 显式类型：`last_mut()` 在首次 push 之前被调用，推断不出元素类型
        let mut blocks: Vec<InjectionBlock> = Vec::new();
        let mut token_budget = match self.config.injection_mode {
            InjectionMode::Token => self.config.token_budget,
            InjectionMode::BallCount => usize::MAX,
        };
        let mut ball_count = 0usize;

        // 按档位分桶。`sorted` 是 rel 全局降序，而档位是 rel 的分段映射——
        // 降序序列里档位会来回跳（0.72 深印象 → 0.58 有印象 → 0.71 深印象），
        // 于是下面「相邻同档才合并」几乎不触发，前缀「我对…有印象」重复 N 遍。
        // 分桶后档内仍保持 rel 降序，档间按确定性从高到低——最确定的先说。
        let mut buckets: [Vec<(BallId, f64)>; 4] = Default::default();
        for &(id, rel) in sorted {
            buckets[confidence_rank(self.confidence_of(rel))].push((id, rel));
        }
        let ordered: Vec<(BallId, f64)> = buckets.into_iter().flatten().collect();

        for &(ball_id, rel) in &ordered {
            match self.config.injection_mode {
                InjectionMode::BallCount => {
                    if ball_count >= self.config.max_balls_per_inject {
                        break;
                    }
                }
                InjectionMode::Token => {
                    if token_budget == 0 {
                        break;
                    }
                }
            }

            let ball = match ball_map.get(&ball_id) {
                Some(b) => b,
                None => continue,
            };

            let confidence = self.confidence_of(rel);

            // 预筛：按 size 粗估 token（docs/03 §7.3），避免渲染全部内容再估算。
            // 实际计数仍用字符估算（更准），预筛只做“明显装不下”的快速淘汰。
            if let InjectionMode::Token = self.config.injection_mode {
                let est = (ball.ball_stored_size * self.config.tokens_per_size).ceil() as usize;
                if est > token_budget {
                    continue;
                }
            }

            let texts: Vec<String> = ball
                .content_list
                .iter()
                .filter(|c| c.status == ContentStatus::Active)
                .map(|c| c.text.clone())
                .collect();

            if texts.is_empty() {
                continue;
            }

            let combined = texts.join("\n");
            // 条目 77：四档措辞由系统侧生成。X 是「用户当前在问的事」——
            // 取 query 原文，不拿记忆内容开头冒充（那会和 Y 重复，
            // 且句首多是「用户说他…」这类无信息量的叙述开头）。
            // 没传 query 时不编造主题，退化为不带 X 的短句。
            let topic = query_text
                .map(|q| truncate_chars(q.trim(), TOPIC_MAX_CHARS))
                .filter(|q| !q.is_empty());

            // 同档位合并：`sorted` 按 rel 降序，rel 相邻的球往往落在同一档，
            // 而档位决定措辞。每个球单独渲染会让「关于「{query}」，我记得：」
            // 重复 N 遍——中位 16 个球时这层前缀吃掉近一半注入预算，
            // 却只重复同一个 query 原文。合并后一段前缀带多颗球。
            //
            // 只在**紧邻**的上一块同档时才合并：跨档位合并会让一颗
            // 模糊印象的球沾上「我记得」的确定语气。
            // 合并进的那块本身可能就是首块。`blocks` 为空（尚未建块）或
            // 只有一块（正在合并首块）时，这一段仍然是「第一段话」，
            // 应保留带 topic 的原措辞。
            let is_first = blocks.len() <= 1;
            if let Some(last) = blocks.last_mut() {
                if last.confidence == confidence {
                    let mut merged = last.text.clone();
                    merged.push('\n');
                    merged.push_str(&combined);
                    let rendered = render_block(confidence, topic.as_deref(), &merged, is_first);
                    let token_count = estimate_tokens(&rendered, self.config.chars_per_token);

                    // 预算按「合并后的整块」重算：增量 = 新块 − 旧块
                    let delta = token_count.saturating_sub(last.token_count);
                    if let InjectionMode::Token = self.config.injection_mode {
                        if delta > token_budget {
                            continue;
                        }
                        token_budget = token_budget.saturating_sub(delta);
                    }

                    last.text = merged;
                    last.rendered = rendered;
                    last.token_count = token_count;
                    last.ball_ids.push(ball_id);
                    last.hops.push(hop_of.get(&ball_id).copied().unwrap_or(0));
                    ball_count += 1;
                    continue;
                }
            }

            // 首块（blocks 仍空）才报 topic；后续块用衔接措辞。
            let rendered = render_block(confidence, topic.as_deref(), &combined, blocks.is_empty());
            // 预算按实际注入的文本算，不是按纯内容算
            let token_count = estimate_tokens(&rendered, self.config.chars_per_token);

            if let InjectionMode::Token = self.config.injection_mode {
                if token_count > token_budget {
                    continue;
                }
                token_budget = token_budget.saturating_sub(token_count);
            }

            blocks.push(InjectionBlock {
                text: combined,
                rendered,
                ball_ids: vec![ball_id],
                hops: vec![
                    hop_of
                        .get(&ball_id)
                        .copied()
                        .unwrap_or(0),
                ],
                confidence,
                token_count,
            });

            ball_count += 1;
        }

        blocks
    }
}

// ============================================================
// 工具函数
// ============================================================

/// rel → 置信度档位（四档措辞的选择依据）
fn confidence_rank(c: InjectionConfidence) -> usize {
    match c {
        InjectionConfidence::Clear => 0,
        InjectionConfidence::DeepImpression => 1,
        InjectionConfidence::Impression => 2,
        InjectionConfidence::FaintImpression => 3,
    }
}

/// 截断到 `n` 个字符（按 char 计，不按字节）
/// 渲染措辞里「关于 X」的 X 最长字符数
///
/// query 可能很长（「帮看看这个 Rust 项目里 unwrap 的问题怎么处理」），
/// 但 X 只需要回答「在说什么事」，超过一句就变成复述问题了。
const TOPIC_MAX_CHARS: usize = 24;

/// 按置信度档位渲染注入块
///
/// 四档措辞由系统侧生成，表达「这段记忆我有多确定」，而不是让模型
/// 自己从内容里猜。`topic` 是 query 原文的截断版。
///
/// `first` 为 false 时不再重复 topic——同一个 query 下四档各成一块，
/// 每块都带一遍「关于「{query}」，我记得」会让注入文本重复四遍同一句话，
/// 而后三块本来就是在回答同一个问题，重述主题没有任何信息量。
fn render_block(
    confidence: InjectionConfidence,
    topic: Option<&str>,
    combined: &str,
    first: bool,
) -> String {
    if !first {
        return match confidence {
            InjectionConfidence::Clear => format!("[记忆] 另外，我记得：{combined}"),
            InjectionConfidence::DeepImpression => {
                format!("另外，我对这些有比较深的印象……{combined}")
            }
            InjectionConfidence::Impression => format!("另外，我还有些印象……{combined}"),
            InjectionConfidence::FaintImpression => {
                format!("还有些模糊的印象……{combined}")
            }
        };
    }
    match (confidence, topic) {
        (InjectionConfidence::Clear, Some(t)) => {
            format!("[记忆] 关于「{t}」，我记得：{combined}")
        }
        (InjectionConfidence::DeepImpression, Some(t)) => {
            format!("我对「{t}」有比较深的印象……{combined}")
        }
        (InjectionConfidence::Impression, Some(t)) => {
            format!("我对「{t}」有印象……{combined}")
        }
        (InjectionConfidence::FaintImpression, Some(t)) => {
            format!("我对「{t}」有模糊的印象……{combined}")
        }
        (InjectionConfidence::Clear, None) => format!("[记忆] 我记得：{combined}"),
        (InjectionConfidence::DeepImpression, None) => {
            format!("我对此有比较深的印象……{combined}")
        }
        (InjectionConfidence::Impression, None) => format!("我对此有印象……{combined}"),
        (InjectionConfidence::FaintImpression, None) => {
            format!("我对此有模糊的印象……{combined}")
        }
    }
}

fn truncate_chars(text: &str, n: usize) -> String {
    let mut out: String = text.chars().take(n).collect();
    if text.chars().count() > n {
        out.push('…');
    }
    out
}

/// 多源查询的均值向量（未归一化——余弦相似度自己会归一化）
fn mean_query(queries: &[&[f32]]) -> Vec<f32> {
    let Some(dim) = queries.first().map(|q| q.len()) else {
        return Vec::new();
    };
    if dim == 0 {
        return Vec::new();
    }
    let mut sum = vec![0.0f32; dim];
    let mut count = 0.0f32;
    for q in queries {
        if q.len() != dim {
            continue;
        }
        for (acc, v) in sum.iter_mut().zip(q.iter()) {
            *acc += v;
        }
        count += 1.0;
    }
    if count > 0.0 {
        for v in &mut sum {
            *v /= count;
        }
    }
    sum
}

/// 粗略 token 估算：中文按字符数，其他字符每 `chars_per_token` 个计 1 token
fn estimate_tokens(text: &str, chars_per_token: usize) -> usize {
    let chinese_chars = text
        .chars()
        .filter(|c| *c >= '\u{4e00}' && *c <= '\u{9fff}')
        .count();
    let other_chars = text.chars().count() - chinese_chars;
    let per = chars_per_token.max(1);
    let other_tokens = if other_chars > 0 { (other_chars / per).max(1) } else { 0 };
    chinese_chars + other_tokens
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use dayu_storage::testing::{seed, temp_store};
    use dayu_testkit::*;
    use proptest::prelude::*;

    /// 条目 15：饱和后**只有 size 停止增长**，其余状态照常演化
    #[tokio::test]
    async fn saturated_ball_still_evolves_other_state() {
        let store = temp_store();
        let unit = vec![1.0f32; 512];
        let mut full = sample_ball(0, 10.0, unit.clone());
        full.ball_stored_size = full.ball_size_ceiling; // 已到顶
        // 刚注过水：保证 size_effective 仍在顶，测的是「饱和后不再增长」而不是衰减
        full.last_watered = chrono::Utc::now();
        let s_before = full.ball_stability;
        let watered_before = full.last_watered;

        seed(&store, vec![full, sample_ball(1, 1.0, unit.clone())], vec![sample_pipe(0, 0, 1, 0.5)]).await;

        let engine = SettleEngine::new(sample_config());
        let sub = store
            .load_subgraph(&[BallId(0), BallId(1)], 1)
            .await
            .unwrap();
        let lit = vec![
            LitBall {
                ball_id: BallId(0),
                water: 1.0,
                supplement: 0.5,
                depth: 0,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(1),
                water: 0.5,
                supplement: 0.2,
                depth: 1,
                via_pipe: Some(PipeId(0)),
            },
        ];
        engine
            .settle(&store, &lit, &sub, &[&unit], &[], None)
            .await
            .unwrap();

        let after = store
            .get_ball(BallId(0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.ball_stored_size, after.ball_size_ceiling, "饱和后 size 不该超过上限");
        assert!(after.last_watered >= watered_before, "「我刚想起过它」必须记录，否则会被误判为久未注水而归档");
        assert!(
            after.ball_stability > s_before,
            "强化次数仍在累积，S 应继续增长：{s_before} → {}",
            after.ball_stability
        );

        let pipes = store
            .list_pipes()
            .await
            .unwrap();
        assert!(pipes[0].pipe_base_thickness > 0.5, "球饱和不等于关联饱和，管道照常变粗");
    }

    /// 条目 25：点亮只计次数——不刷新 `last_watered`、不改 size 与 S
    #[tokio::test]
    async fn lit_count_does_not_touch_decay_clock() {
        let store = temp_store();
        // 维度与 query 不匹配 → 相关性无法计算 → 跳过强化，只留下「被到达」的痕迹
        let mut far = sample_ball(0, 5.0, vec![0.0f32; 512]);
        let watered_at = chrono::Utc::now() - chrono::Duration::days(30);
        far.last_watered = watered_at;
        let size_before = far.ball_stored_size;
        let s_before = far.ball_stability;
        seed(&store, vec![far], vec![]).await;

        let engine = SettleEngine::new(sample_config());
        let sub = store
            .load_subgraph(&[BallId(0)], 0)
            .await
            .unwrap();
        let lit = vec![LitBall {
            ball_id: BallId(0),
            water: 0.1,
            supplement: 0.0,
            depth: 0,
            via_pipe: None,
        }];
        let query = vec![1.0f32; 3];
        engine
            .settle(&store, &lit, &sub, &[&query], &[], None)
            .await
            .unwrap();

        let after = store
            .get_ball(BallId(0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.lit_count, 1, "被点亮就要计数");
        assert_eq!(after.last_watered, watered_at, "被路过不等于被强化，衰减计时不能刷新");
        assert_eq!(after.ball_stored_size, size_before, "未达标球不该变大");
        assert_eq!(after.ball_stability, s_before, "未达标球 S 不该变");
    }

    /// 条目 12：结算时先按 idle 衰减 S，再在衰减值上增长，并物化写回
    #[tokio::test]
    async fn settle_decays_stability_before_growth() {
        let store = temp_store();
        let unit = vec![1.0f32; 512];
        let mut b = sample_ball(0, 5.0, unit.clone());
        // S_max 默认 30，用 30 才能看出「衰减后仍在 S_max 之下增长」
        b.ball_stability = 30.0;
        b.last_watered = chrono::Utc::now() - chrono::Duration::days(365);
        seed(&store, vec![b], vec![]).await;

        let engine = SettleEngine::new(sample_config());
        let sub = store
            .load_subgraph(&[BallId(0)], 0)
            .await
            .unwrap();
        let lit = vec![LitBall {
            ball_id: BallId(0),
            water: 1.0,
            supplement: 0.0,
            depth: 0,
            via_pipe: None,
        }];
        engine
            .settle(&store, &lit, &sub, &[&unit], &[], None)
            .await
            .unwrap();

        let after = store
            .get_ball(BallId(0))
            .await
            .unwrap()
            .unwrap();
        let decayed = 30.0 * (-1.0f64).exp(); // ≈ 11.04
        assert!(after.ball_stability < 30.0, "衰减必须物化写回，实际 {}", after.ball_stability);
        assert!(after.ball_stability > decayed, "增长必须发生在衰减值之上：{} 应 > {decayed:.1}", after.ball_stability);
    }

    /// 条目 35②：共激活建边 —— 都产生补充且都进注入 Top-K 才建边
    #[tokio::test]
    async fn co_activation_links_injected_and_supplemented_balls() {
        let store = temp_store();
        let unit = vec![1.0f32; 512];
        seed(
            &store,
            vec![
                dayu_testkit::sample_ball_with_content(0, 5.0, unit.clone(), &["第一件事"]),
                dayu_testkit::sample_ball_with_content(1, 5.0, unit.clone(), &["第二件事"]),
            ],
            vec![],
        )
        .await;

        let mut config = sample_config();
        Arc::get_mut(&mut config)
            .expect("[TEST] config 独占")
            .create
            .enable_co_activation_pipe = true;
        let engine = SettleEngine::new(config);

        let sub = store
            .load_subgraph(&[BallId(0), BallId(1)], 1)
            .await
            .unwrap();
        let lit = vec![
            LitBall {
                ball_id: BallId(0),
                water: 1.0,
                supplement: 0.5,
                depth: 0,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(1),
                water: 1.0,
                supplement: 0.5,
                depth: 0,
                via_pipe: None,
            },
        ];
        let r = engine
            .settle(&store, &lit, &sub, &[&unit], &[], None)
            .await
            .unwrap();

        assert_eq!(r.co_activated_pipes, 1, "两个球都补充且都注入，应建一条边");
        let pipes = store
            .list_pipes()
            .await
            .unwrap();
        assert_eq!(pipes.len(), 1);
        assert_eq!(pipes[0].source, PipeSource::CoActivation);
        assert!(
            (pipes[0].pipe_base_thickness - 0.1).abs() < 1e-9,
            "初始粗细应为 co_activation_initial，实际 {}",
            pipes[0].pipe_base_thickness
        );
    }

    /// 条目 78「版本冲突重算」：流动期间图被改过，结算必须重读
    #[tokio::test]
    async fn settle_reloads_when_graph_version_changed() {
        let store = temp_store();
        let unit = vec![1.0f32; 512];
        let b0 = sample_ball(0, 1.0, unit.clone());
        let b1 = sample_ball(1, 1.0, unit.clone());
        let pipe = sample_pipe(0, 0, 1, 0.5);
        seed(&store, vec![b0.clone(), b1], vec![pipe]).await;

        // 流动时读到的快照
        let sub_at_flow = store
            .load_subgraph(&[BallId(0)], 1)
            .await
            .unwrap();
        assert_ne!(sub_at_flow.graph_version, 0, "生产子图必须带真实版本号");

        // 流动之后、结算之前，另一个进程把球 0 改大
        let mut grown = b0.clone();
        grown.ball_stored_size = 9.0;
        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&grown)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let engine = SettleEngine::new(sample_config());
        let lit = vec![LitBall {
            ball_id: BallId(0),
            water: 1.0,
            supplement: 0.0,
            depth: 0,
            via_pipe: None,
        }];
        let result = engine
            .settle(&store, &lit, &sub_at_flow, &[&unit], &[], None)
            .await
            .unwrap();

        assert!(result.version_reloaded, "图变了必须重读，否则会用旧 size 算强化量");
        let after = store
            .get_ball(BallId(0))
            .await
            .unwrap()
            .unwrap();
        assert!(after.ball_stored_size > 9.0, "必须基于新状态 9.0 累加，实际 {}", after.ball_stored_size);
    }

    #[tokio::test]
    async fn settle_engine_basic_reinforcement() {
        let store = temp_store();
        let (balls, pipes) = build_chain_graph(3);
        seed(&store, balls.clone(), pipes.clone()).await;

        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: pipes.clone(),
        };

        let lit_balls = vec![
            LitBall {
                ball_id: BallId(0),
                water: 1.0,
                supplement: 0.5,
                depth: 0,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(1),
                water: 0.5,
                supplement: 0.3,
                depth: 1,
                via_pipe: Some(PipeId(0)), // 经 pipe_0 从球 0 到达
            },
        ];

        let config = sample_config();
        let engine = SettleEngine::new(config);

        let query = vec![0.5; 512];
        let result = engine
            .settle(&store, &lit_balls, &sub, &[&query], &[], None)
            .await
            .unwrap();

        assert!(result.reinforced_balls > 0);
        assert!(result.reinforced_pipes > 0);
    }

    #[tokio::test]
    async fn settle_engine_empty_lit_balls() {
        let store = temp_store();
        let sub = SubGraph {
            graph_version: 0,
            balls: vec![],
            pipes: vec![],
        };
        let config = sample_config();
        let engine = SettleEngine::new(config);

        let result = engine
            .settle(&store, &[], &sub, &[&vec![0.5; 512][..]], &[], None)
            .await;
        assert!(result.is_err());
    }

    #[test]
    fn max_relevance_per_ball_takes_max() {
        let config = sample_config();
        let engine = SettleEngine::new(config);
        let path_rel = vec![
            PathRelevance {
                ball_id: BallId(1),
                semantic_sim: Some(0.9),
                path_relevance: 0.5,
            },
            PathRelevance {
                ball_id: BallId(1),
                semantic_sim: Some(0.85),
                path_relevance: 0.8,
            },
            PathRelevance {
                ball_id: BallId(2),
                semantic_sim: Some(0.4),
                path_relevance: 0.3,
            },
        ];
        let max_map = engine.max_relevance_per_ball(&path_rel);
        // 取 path_relevance 最大的一条路径，语义也取自同一条（不拼接）
        assert_eq!(max_map[&BallId(1)].path_relevance, 0.8);
        assert_eq!(max_map[&BallId(1)].semantic_sim, Some(0.85));
        assert_eq!(max_map[&BallId(2)].path_relevance, 0.3);
    }

    #[test]
    fn injection_blocks_respect_token_budget() {
        let config = Arc::new(Config {
            injection_mode: InjectionMode::Token,
            token_budget: 50,
            ..Config::default()
        });
        let engine = SettleEngine::new(config);

        let sorted = vec![(BallId(1), 0.9), (BallId(2), 0.7)];
        let lit_balls = vec![
            LitBall {
                ball_id: BallId(1),
                water: 1.0,
                supplement: 0.5,
                depth: 0,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(2),
                water: 0.5,
                supplement: 0.3,
                depth: 1,
                via_pipe: None,
            },
        ];

        let ball1 = sample_ball_with_content(1, 3.0, vec![0.1; 512], &["hello world"]);
        let ball2 = sample_ball_with_content(2, 2.0, vec![0.2; 512], &["foo bar baz qux"]);
        let sub = SubGraph {
            graph_version: 0,
            balls: vec![ball1, ball2],
            pipes: vec![],
        };

        let blocks = engine.render_injection_blocks(&sorted, &lit_balls, &sub, None);
        assert!(blocks.len() <= 2);
        let total: usize = blocks
            .iter()
            .map(|b| b.token_count)
            .sum();
        assert!(total <= 50);
    }

    #[test]
    fn same_confidence_balls_share_one_block() {
        // 三颗球 rel 全在 Clear 档。合并前是三个块、前缀重复三遍；
        // 合并后应该只剩一个块，且三颗球都在它的 ball_ids 里。
        let engine = SettleEngine::new(Arc::new(Config::default()));

        let sorted = vec![(BallId(1), 0.99), (BallId(2), 0.98), (BallId(3), 0.97)];
        let lit_balls: Vec<LitBall> = (1..=3)
            .map(|i| LitBall {
                ball_id: BallId(i),
                water: 1.0,
                supplement: 0.5,
                depth: 0,
                via_pipe: None,
            })
            .collect();
        let sub = SubGraph {
            graph_version: 0,
            balls: vec![
                sample_ball_with_content(1, 3.0, vec![0.1; 512], &["alpha"]),
                sample_ball_with_content(2, 3.0, vec![0.2; 512], &["beta"]),
                sample_ball_with_content(3, 3.0, vec![0.3; 512], &["gamma"]),
            ],
            pipes: vec![],
        };

        let blocks = engine.render_injection_blocks(&sorted, &lit_balls, &sub, Some("测试话题"));
        assert_eq!(blocks.len(), 1, "同档位应合并为一个块：{blocks:#?}");

        let b = &blocks[0];
        assert_eq!(b.ball_ids, vec![BallId(1), BallId(2), BallId(3)]);
        // 三颗球的内容都在
        for word in ["alpha", "beta", "gamma"] {
            assert!(b.text.contains(word), "缺 {word}：{}", b.text);
        }
        // 前缀只出一次
        assert_eq!(
            b.rendered.matches("测试话题").count(),
            1,
            "前缀不应重复：{}",
            b.rendered
        );
    }

    #[test]
    fn different_confidence_balls_stay_separate() {
        // rel 跨档位时不合并：一颗模糊印象的球不该沾上「我记得」的语气。
        let engine = SettleEngine::new(Arc::new(Config::default()));

        let sorted = vec![(BallId(1), 0.99), (BallId(2), 0.01)];
        let lit_balls = vec![
            LitBall {
                ball_id: BallId(1),
                water: 1.0,
                supplement: 0.5,
                depth: 0,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(2),
                water: 0.1,
                supplement: 0.1,
                depth: 1,
                via_pipe: None,
            },
        ];
        let sub = SubGraph {
            graph_version: 0,
            balls: vec![
                sample_ball_with_content(1, 3.0, vec![0.1; 512], &["alpha"]),
                sample_ball_with_content(2, 3.0, vec![0.2; 512], &["beta"]),
            ],
            pipes: vec![],
        };

        let blocks = engine.render_injection_blocks(&sorted, &lit_balls, &sub, Some("测试话题"));
        assert_eq!(blocks.len(), 2, "跨档位不应合并：{blocks:#?}");
        assert_ne!(blocks[0].confidence, blocks[1].confidence);
    }

    #[test]
    fn injection_blocks_respect_ball_count() {
        let config = Arc::new(Config {
            injection_mode: InjectionMode::BallCount,
            max_balls_per_inject: 1,
            ..Config::default()
        });
        let engine = SettleEngine::new(config);

        let sorted = vec![(BallId(1), 0.9), (BallId(2), 0.7)];
        let lit_balls = vec![
            LitBall {
                ball_id: BallId(1),
                water: 1.0,
                supplement: 0.5,
                depth: 0,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(2),
                water: 0.5,
                supplement: 0.3,
                depth: 1,
                via_pipe: None,
            },
        ];

        let ball1 = sample_ball_with_content(1, 3.0, vec![0.1; 512], &["hello"]);
        let ball2 = sample_ball_with_content(2, 2.0, vec![0.2; 512], &["world"]);
        let sub = SubGraph {
            graph_version: 0,
            balls: vec![ball1, ball2],
            pipes: vec![],
        };

        let blocks = engine.render_injection_blocks(&sorted, &lit_balls, &sub, None);
        assert_eq!(blocks.len(), 1);
    }

    #[test]
    fn estimate_tokens_chinese() {
        let text = "你好世界";
        let tokens = estimate_tokens(text, 4);
        assert_eq!(tokens, 4);
    }

    #[test]
    fn estimate_tokens_english() {
        let text = "hello world";
        let tokens = estimate_tokens(text, 4);
        assert_eq!(tokens, 2);
    }

    #[tokio::test]
    async fn settle_engine_records_metrics() {
        let store = temp_store();
        let (balls, pipes) = build_chain_graph(3);
        seed(&store, balls.clone(), pipes.clone()).await;

        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: pipes.clone(),
        };

        let lit_balls = vec![
            LitBall {
                ball_id: BallId(0),
                water: 1.0,
                supplement: 0.5,
                depth: 0,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(1),
                water: 0.5,
                supplement: 0.3,
                depth: 1,
                via_pipe: None,
            },
        ];

        let config = sample_config();
        let recorder = Arc::new(dayu_observability::MockMetricsRecorder::new());
        let engine = SettleEngine::new(config).with_metrics(recorder.clone());

        let query = vec![0.5; 512];
        let _result = engine
            .settle(&store, &lit_balls, &sub, &[&query], &[], None)
            .await
            .unwrap();

        // 断言至少记录了 4 种不同指标
        let distinct = recorder.distinct_metric_count();
        assert!(distinct >= 4, "should record at least 4 distinct metrics, got {}", distinct);

        // 断言 path_supplement_loss_ratio 被记录（带 dominant 标签）
        let ratios = recorder.filter_by_name(dayu_observability::METRIC_PATH_SUPPLEMENT_LOSS_RATIO);
        assert!(!ratios.is_empty(), "path_supplement_loss_ratio should be recorded");

        // 断言 injection_token_used 被记录
        let tokens = recorder.filter_by_name(dayu_observability::METRIC_INJECTION_TOKEN_USED);
        assert!(!tokens.is_empty(), "injection_token_used should be recorded");

        // 断言 reinforced_ball_count 被记录
        let balls = recorder.filter_by_name(dayu_observability::METRIC_REINFORCED_BALL_COUNT);
        assert!(!balls.is_empty(), "reinforced_ball_count should be recorded");
    }

    #[tokio::test]
    async fn unrelated_ball_is_not_reinforced() {
        // query 与 B 正交 → 加权语境下 cos(ctx,B) ≈ 0.243 < impression_threshold(0.3) → 不强化
        let mut a = vec![0.0f32; 512];
        a[0] = 1.0;
        let mut b = vec![0.0f32; 512];
        b[1] = 1.0;

        let store = temp_store();
        let balls = vec![sample_ball(0, 1.0, a.clone()), sample_ball(1, 1.0, b.clone())];
        let pipes = vec![sample_pipe(1, 0, 1, 0.5)];
        seed(&store, balls.clone(), pipes.clone()).await;
        let sub = SubGraph {
            graph_version: 0,
            balls,
            pipes,
        };

        let lit_balls = vec![LitBall {
            ball_id: BallId(1),
            water: 1.0,
            supplement: 0.0,
            depth: 1,
            via_pipe: None,
        }];
        let engine = SettleEngine::new(sample_config());

        // 旧口径 cos(query,B)=1 会强化；新口径必须拒绝
        let r = engine
            .settle(&store, &lit_balls, &sub, &[a.as_slice()], &[], None)
            .await
            .unwrap();
        assert_eq!(r.reinforced_balls, 0, "语义不相关的球不应被强化");
        assert_eq!(r.reinforced_pipes, 0, "语义不相关的路径不应加粗管道");
    }

    #[tokio::test]
    async fn settle_skips_dimension_mismatched_balls() {
        // 切模型场景：query 维度与球的向量维度不一致时，跳过而非报错
        let store = temp_store();
        let (balls, pipes) = build_chain_graph(2); // 384 维球
        seed(&store, balls.clone(), pipes.clone()).await;
        let sub = SubGraph {
            graph_version: 0,
            balls,
            pipes,
        };

        let lit_balls = vec![LitBall {
            ball_id: BallId(0),
            water: 1.0,
            supplement: 0.5,
            depth: 0,
            via_pipe: None,
        }];
        let engine = SettleEngine::new(sample_config());

        // 维度匹配：relevance > 0，球被强化
        let matched = engine
            .settle(&store, &lit_balls, &sub, &[&vec![0.5; 512][..]], &[], None)
            .await
            .unwrap();
        assert!(matched.reinforced_balls > 0, "维度匹配时应强化球");

        // 维度不匹配（256 vs 512）：不 panic，relevance 计 0 → 无强化
        let mismatched = engine
            .settle(&store, &lit_balls, &sub, &[&vec![0.5; 256]], &[], None)
            .await
            .expect("维度不匹配不应报错");
        assert_eq!(mismatched.reinforced_balls, 0, "维度不匹配的球不应被强化");
        assert_eq!(mismatched.reinforced_pipes, 0, "维度不匹配时管道不应被强化");
    }

    /// 第三层：结算增量必须精确等于手算值，不是“> 0”。
    ///
    /// delta = base_reinforcement × relevance × (1 + supplement × supplement_reinforce_ratio)
    /// relevance = sqrt(cos(S,B) × cos(query,B)) × hop_discount
    /// —— 不含 water：相关性只由记忆内容决定（docs/26 第二层）。
    #[tokio::test]
    async fn settle_increment_matches_hand_calculated_value() {
        let store = temp_store();
        let ball = sample_ball(0, 1.0, vec![1.0, 0.0, 0.0, 0.0]);
        let sub = SubGraph {
            graph_version: 0,
            balls: vec![ball.clone()],
            pipes: vec![],
        };
        seed(&store, vec![ball], vec![]).await;

        let lit = vec![LitBall {
            ball_id: BallId(0),
            water: 1.0,
            supplement: 0.2,
            depth: 0,
            via_pipe: None,
        }];

        let cfg = sample_config();
        SettleEngine::new(cfg.clone())
            .settle(&store, &lit, &sub, &[&[1.0, 0.0, 0.0, 0.0]], &[], None)
            .await
            .unwrap();

        // sim = 1（球与自身、与 query 均同向），hop_discount = 1（depth 0）
        // 饱和增长：size 1.0 / ceiling 10.0 → 剩余空间 0.9
        // delta = 0.1 × 1.0 × (1 + 0.2 × 0.5) × 0.9
        let room = 1.0 - 1.0 / 10.0;
        let after = store
            .get_ball(BallId(0))
            .await
            .unwrap()
            .unwrap();
        let expected = 1.0 + cfg.base_reinforcement * 1.0 * (1.0 + 0.2 * cfg.supplement_reinforce_ratio) * room;
        assert!(
            (after.ball_stored_size - expected).abs() < 1e-9,
            "球大小应为 {expected}，实际 {}",
            after.ball_stored_size
        );
    }

    /// 第二层理念断言：相关性只由记忆内容决定，**与水量无关**（docs/26）。
    ///
    /// 反例：relevance 曾乘 `lit.water`，导致强线索（W₀×3）下语义仅 0.25
    /// 相关的球也被判为“强化球”，`strengthen_threshold_X` 退化成魔数。
    #[tokio::test]
    async fn relevance_is_independent_of_water_amount() {
        async fn increment_with_water(water: f64) -> f64 {
            let store = temp_store();
            let ball = sample_ball(0, 1.0, vec![1.0, 0.0, 0.0, 0.0]);
            let sub = SubGraph {
                graph_version: 0,
                balls: vec![ball.clone()],
                pipes: vec![],
            };
            seed(&store, vec![ball], vec![]).await;

            let lit = vec![LitBall {
                ball_id: BallId(0),
                water,
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            }];

            SettleEngine::new(sample_config())
                .settle(&store, &lit, &sub, &[&[1.0, 0.0, 0.0, 0.0]], &[], None)
                .await
                .unwrap();

            store
                .get_ball(BallId(0))
                .await
                .unwrap()
                .unwrap()
                .ball_stored_size
                - 1.0
        }

        let tiny = increment_with_water(0.01).await;
        let huge = increment_with_water(100.0).await;

        assert!(tiny > 0.0, "水再少，语义完全相关的球也应被强化: {tiny}");
        assert!((tiny - huge).abs() < 1e-12, "水量不应影响强化量: tiny={tiny}, huge={huge}");
    }

    /// 第二层理念断言：注水再大，偏离水源的球也不会因“水多”被判为强化球。
    #[tokio::test]
    async fn large_water_does_not_promote_unrelated_ball() {
        let mut a = vec![0.0f32; 512];
        a[0] = 1.0;
        let mut b = vec![0.0f32; 512];
        b[1] = 1.0;

        let store = temp_store();
        let balls = vec![sample_ball(0, 1.0, a.clone()), sample_ball(1, 1.0, b.clone())];
        let pipes = vec![sample_pipe(1, 0, 1, 0.5)];
        seed(&store, balls.clone(), pipes.clone()).await;
        let sub = SubGraph {
            graph_version: 0,
            balls,
            pipes,
        };

        // 水量再大也不能把“语义不相关”变成“相关”
        let lit = vec![LitBall {
            ball_id: BallId(1),
            water: 100.0,
            supplement: 0.0,
            depth: 1,
            via_pipe: None,
        }];

        // 加权语境会把球 1 自身染进来，但只占 α=0.2：
        // cos(ctx, B) = 0.2/sqrt(0.8²+0.2²) ≈ 0.243 < impression_threshold(0.3)
        let r = SettleEngine::new(sample_config())
            .settle(&store, &lit, &sub, &[a.as_slice()], &[], None)
            .await
            .unwrap();

        assert_eq!(r.reinforced_balls, 0, "水量大不能把“语义不相关”变成“相关”");
        assert_eq!(r.impression_balls, 0, "相关性不足 0.3 的球连印象球都不是");
    }

    /// 第三层：注入排序稳定——相同相关性时按 id 升序，不受 HashMap 迭代顺序影响。
    #[tokio::test]
    async fn injection_order_is_stable_for_equal_relevance() {
        let store = temp_store();
        let balls = vec![
            sample_ball_with_content(0, 1.0, vec![1.0, 0.0], &["a"]),
            sample_ball_with_content(1, 1.0, vec![1.0, 0.0], &["b"]),
            sample_ball_with_content(2, 1.0, vec![1.0, 0.0], &["c"]),
        ];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        let lit: Vec<LitBall> = (0..3)
            .map(|i| LitBall {
                ball_id: BallId(i),
                water: 1.0,
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            })
            .collect();

        let result = SettleEngine::new(sample_config())
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], None)
            .await
            .unwrap();

        let ids: Vec<u64> = result
            .injection_blocks
            .iter()
            .flat_map(|b| b.ball_ids.iter().map(|id| id.0))
            .collect();
        assert_eq!(ids, vec![0, 1, 2], "相同相关性下应按 id 升序稳定排序，实际 {ids:?}");
    }

    /// 方案 A 死区回归：`depth = max_flow_depth` 且语义几乎完全匹配的球
    /// **必须**被强化——资格看 `semantic_sim`，不看 `sim × 折扣`。
    ///
    /// 反例：资格若用 `sim × 折扣`，depth 5 折扣 0.5 < 阈值 0.6，
    /// 无论语义多相关都过不了线，只能拿最低强化值。
    #[tokio::test]
    async fn deep_ball_with_high_semantic_sim_is_still_strengthened() {
        let store = temp_store();
        let origin = vec![1.0f32, 0.0];
        let ball_vec = vec![1.0f32, 0.1];
        let query = vec![1.0f32, 0.05];

        let balls = vec![sample_ball(0, 1.0, origin.clone()), sample_ball(1, 1.0, ball_vec.clone())];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        let lit = vec![LitBall {
            ball_id: BallId(1),
            water: 0.1,
            supplement: 0.0,
            depth: 5,
            via_pipe: None,
        }];

        let cfg = sample_config();
        let r = SettleEngine::new(cfg.clone())
            .settle(&store, &lit, &sub, &[query.as_slice()], &[], None)
            .await
            .unwrap();

        assert_eq!(r.reinforced_balls, 1, "语义达标的深球必须被强化");
        assert_eq!(r.min_reinforced_balls, 0);

        // 与实现同口径：加权语境 = (1-α)×query + α×球1嵌入归一化
        // （lit 中只有球 1，其水量占比为 1）
        let sim = {
            let alpha = cfg.flow_context_blend_alpha as f32;
            let n = ball_vec
                .iter()
                .map(|x| x * x)
                .sum::<f32>()
                .sqrt();
            let ctx: Vec<f32> = query
                .iter()
                .zip(&ball_vec)
                .map(|(q, b)| (1.0 - alpha) * q + alpha * (b / n))
                .collect();
            dayu_domain::math::cosine_similarity(&ctx, &ball_vec).unwrap() as f64
        };
        // 饱和增长：size 1.0 / ceiling 10.0 → 剩余空间 0.9
        let room = 1.0 - 1.0 / 10.0;
        let expected = 1.0 + cfg.base_reinforcement * sim * cfg.min_discount * room;
        let after = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert!(
            (after.ball_stored_size - expected).abs() < 1e-6,
            "增量应为 sim × 折扣 = {}，实际 {}",
            expected - 1.0,
            after.ball_stored_size - 1.0
        );
    }

    /// 量级不变量：达标球的最小增量必须大于最低强化值。
    ///
    /// 否则“语义刚好达标但路径最远”的球拿到的强化，比“语义不达标只是路过”的球还少。
    #[test]
    fn minimum_reinforcement_is_below_any_strengthened_ball() {
        let cfg = sample_config();
        let weakest_strengthened = cfg.base_reinforcement * cfg.strengthen_eligibility_threshold * cfg.min_discount;
        let minimum = cfg.base_reinforcement * cfg.min_strengthen_value;

        assert!(minimum < weakest_strengthened, "最低强化值 {minimum} 不应大于达标球的最小增量 {weakest_strengthened}");
    }

    /// 第二层理念断言：同等相关性下不区分激活强弱——注入顺序不受水量影响。
    ///
    /// 水量差异反映的是路径通畅度，不是回答价值（docs/26 第二层）。
    #[tokio::test]
    async fn injection_order_ignores_water_strength() {
        let store = temp_store();
        let balls = vec![
            sample_ball_with_content(0, 1.0, vec![1.0, 0.0], &["a"]),
            sample_ball_with_content(1, 1.0, vec![1.0, 0.0], &["b"]),
            sample_ball_with_content(2, 1.0, vec![1.0, 0.0], &["c"]),
        ];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        // 语义完全相同（同一 embedding、同一深度、各自为水源），
        // 只有水量相差 250 倍：id 1 被强激活，id 0 只是勉强点亮
        let waters = [0.02, 5.0, 1.0];
        let lit: Vec<LitBall> = (0..3)
            .map(|i| LitBall {
                ball_id: BallId(i),
                water: waters[i as usize],
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            })
            .collect();

        let result = SettleEngine::new(sample_config())
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], None)
            .await
            .unwrap();

        let ids: Vec<u64> = result
            .injection_blocks
            .iter()
            .flat_map(|b| b.ball_ids.iter().map(|id| id.0))
            .collect();
        assert_eq!(ids, vec![0, 1, 2], "同等相关性下水量不应影响顺序，实际 {ids:?}");
    }

    /// 三档划分（docs/03 §7.1）：语义相似度决定强化幅度与是否参与注入。
    #[tokio::test]
    async fn tiers_split_by_semantic_similarity() {
        let store = temp_store();
        let balls = vec![
            sample_ball_with_content(0, 1.0, vec![1.0, 0.0], &["强化"]),
            sample_ball_with_content(1, 1.0, vec![0.5, 0.866], &["印象"]),
            sample_ball_with_content(2, 1.0, vec![0.1, 0.995], &["路过"]),
        ];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        let lit: Vec<LitBall> = (0..3)
            .map(|i| LitBall {
                ball_id: BallId(i),
                water: 1.0,
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            })
            .collect();

        // α=0：语境退化为原始查询，sim 就是 cos(query, ball)
        let mut cfg = (*sample_config()).clone();
        cfg.flow_context_blend_alpha = 0.0;

        let r = SettleEngine::new(Arc::new(cfg))
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], None)
            .await
            .unwrap();

        assert_eq!(r.reinforced_balls, 1, "cos=1.0 应为强化球");
        assert_eq!(r.impression_balls, 1, "cos=0.5 应为印象球");
        assert_eq!(r.min_reinforced_balls, 1, "cos=0.1 应为最低强化球");

        let injected: Vec<u64> = r
            .injection_blocks
            .iter()
            .flat_map(|b| b.ball_ids.iter().map(|id| id.0))
            .collect();
        assert_eq!(injected, vec![0, 1], "最低强化球不参与注入，实际 {injected:?}");
    }

    /// 排序只看语义相似度，不乘路径折扣（docs/03 §7.4）：
    /// 深球相关性更低就该排后面，哪怕它的 path_relevance 因为折扣被拉平。
    #[tokio::test]
    async fn injection_order_uses_semantic_similarity_only() {
        let store = temp_store();
        let balls = vec![
            sample_ball_with_content(0, 1.0, vec![1.0, 0.0], &["浅且相关"]),
            sample_ball_with_content(1, 1.0, vec![0.6, 0.8], &["深但一般"]),
        ];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        let lit = vec![
            LitBall {
                ball_id: BallId(0),
                water: 1.0,
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(1),
                water: 1.0,
                supplement: 0.0,
                depth: 5,
                via_pipe: None,
            },
        ];

        let mut cfg = (*sample_config()).clone();
        cfg.flow_context_blend_alpha = 0.0;

        let r = SettleEngine::new(Arc::new(cfg))
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], None)
            .await
            .unwrap();

        let order: Vec<u64> = r
            .injection_blocks
            .iter()
            .flat_map(|b| b.ball_ids.iter().map(|id| id.0))
            .collect();
        assert_eq!(order, vec![0, 1], "按 sim 排序（1.0 > 0.6），实际 {order:?}");
    }

    /// 加权语境 α=0 时必须与原始查询完全一致（对照基线可用）。
    #[tokio::test]
    async fn zero_alpha_context_equals_raw_query() {
        let store = temp_store();
        let balls = vec![sample_ball(0, 1.0, vec![0.6, 0.8])];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        let lit = vec![LitBall {
            ball_id: BallId(0),
            water: 1.0,
            supplement: 0.0,
            depth: 0,
            via_pipe: None,
        }];
        let mut cfg = (*sample_config()).clone();
        cfg.flow_context_blend_alpha = 0.0;

        let engine = SettleEngine::new(Arc::new(cfg));
        let ctx = engine.build_flow_context(&lit, &HashMap::from([(BallId(0), &sub.balls[0])]), &[&[1.0, 0.0]]);
        assert_eq!(ctx, vec![1.0, 0.0], "α=0 时语境必须等于原始查询");
    }

    /// 饱和增长：越接近上限，同样的水留下的痕迹越少（docs/03 §2.4）。
    #[tokio::test]
    async fn saturation_reduces_increment_near_ceiling() {
        async fn increment_with_size(size: f64) -> f64 {
            let store = temp_store();
            let ball = sample_ball(0, size, vec![1.0, 0.0]);
            let sub = SubGraph {
                graph_version: 0,
                balls: vec![ball.clone()],
                pipes: vec![],
            };
            seed(&store, vec![ball], vec![]).await;
            let lit = vec![LitBall {
                ball_id: BallId(0),
                water: 1.0,
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            }];
            let mut cfg = (*sample_config()).clone();
            cfg.flow_context_blend_alpha = 0.0;
            SettleEngine::new(Arc::new(cfg))
                .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], None)
                .await
                .unwrap();
            store
                .get_ball(BallId(0))
                .await
                .unwrap()
                .unwrap()
                .ball_stored_size
                - size
        }

        let empty = increment_with_size(0.1).await;
        let nearly_full = increment_with_size(9.0).await;
        assert!(empty > nearly_full, "空球增量应大于近满球: {empty} vs {nearly_full}");
        assert!(nearly_full > 0.0, "近满球仍应有增量，不能硬截断: {nearly_full}");
    }

    /// 精确“走过”判据：三角形三条边、三个球全部点亮，
    /// 但只有 pipe_0 / pipe_1 被水冲过 → pipe_2 不得加粗。
    #[tokio::test]
    async fn pipe_not_traversed_is_not_reinforced() {
        let store = temp_store();
        let balls = vec![
            sample_ball(0, 1.0, vec![1.0, 0.0]),
            sample_ball(1, 1.0, vec![0.9, 0.1]),
            sample_ball(2, 1.0, vec![0.8, 0.2]),
        ];
        let pipes = vec![
            sample_pipe(0, 0, 1, 0.5),
            sample_pipe(1, 0, 2, 0.5),
            sample_pipe(2, 1, 2, 0.5), // 两端都亮，但没有水从它流过
        ];
        seed(&store, balls.clone(), pipes.clone()).await;
        let sub = SubGraph {
            graph_version: 0,
            balls,
            pipes,
        };

        let lit = vec![
            LitBall {
                ball_id: BallId(0),
                water: 1.0,
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(1),
                water: 0.5,
                supplement: 0.0,
                depth: 1,
                via_pipe: Some(PipeId(0)),
            },
            LitBall {
                ball_id: BallId(2),
                water: 0.5,
                supplement: 0.0,
                depth: 1,
                via_pipe: Some(PipeId(1)),
            },
        ];

        let mut cfg = (*sample_config()).clone();
        cfg.flow_context_blend_alpha = 0.0;

        let r = SettleEngine::new(Arc::new(cfg))
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], None)
            .await
            .unwrap();

        assert_eq!(r.reinforced_pipes, 2, "只有走过的 pipe_0 / pipe_1 应被强化，pipe_2 两端都亮但没走过");
    }

    /// 稳定度增长：被强化后 S 变大（衰减更慢），且不超过上限（docs/03 §4.6）。
    #[tokio::test]
    async fn stability_grows_with_reinforcement_and_caps() {
        async fn reinforce_n(times: usize) -> f64 {
            let store = temp_store();
            let ball = sample_ball(0, 1.0, vec![1.0, 0.0]);
            seed(&store, vec![ball], vec![]).await;

            let lit = vec![LitBall {
                ball_id: BallId(0),
                water: 1.0,
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            }];
            let mut cfg = (*sample_config()).clone();
            cfg.flow_context_blend_alpha = 0.0;
            let engine = SettleEngine::new(Arc::new(cfg));

            for _ in 0..times {
                // 每次结算前重读：S 增长基于存储里的当前值，不是过期快照
                let fresh = SubGraph {
                    graph_version: 0,
                    balls: store
                        .get_balls(&[BallId(0)])
                        .await
                        .unwrap(),
                    pipes: vec![],
                };
                engine
                    .settle(&store, &lit, &fresh, &[&[1.0, 0.0]], &[], None)
                    .await
                    .unwrap();
            }
            store
                .get_ball(BallId(0))
                .await
                .unwrap()
                .unwrap()
                .ball_stability
        }

        let once = reinforce_n(1).await;
        let many = reinforce_n(200).await;

        assert!(once > 7.0, "强化一次后 S 应变大，实际 {once}");
        assert!(many > once, "多次强化应继续增长: {once} -> {many}");
        assert!(many <= 30.0 + 1e-9, "S 不得超过 S_max=30，实际 {many}");
    }

    /// 最低强化球（只是路过）几乎不增长 S——它本来就“没被真正想起”。
    #[tokio::test]
    async fn minimum_tier_barely_grows_stability() {
        let store = temp_store();
        // 球 1 与 query 正交 → 最低强化球
        let balls = vec![sample_ball(0, 1.0, vec![1.0, 0.0]), sample_ball(1, 1.0, vec![0.0, 1.0])];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        let lit = vec![
            LitBall {
                ball_id: BallId(0),
                water: 1.0,
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(1),
                water: 1.0,
                supplement: 0.0,
                depth: 1,
                via_pipe: None,
            },
        ];
        let mut cfg = (*sample_config()).clone();
        cfg.flow_context_blend_alpha = 0.0;

        SettleEngine::new(Arc::new(cfg))
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], None)
            .await
            .unwrap();

        let passed_by = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap()
            .ball_stability;
        assert!(passed_by < 7.01, "路过球的 S 增长应可忽略，实际 {passed_by}");
    }

    proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(500))]

        /// 不变量（docs/26 第一层）：S 只增不减、永不超过 S_max、永不倒退
        #[test]
        fn stability_growth_is_monotone_and_capped(
            s0 in 0.0f64..30.0,
            delta in 0.0f64..5.0,
        ) {
            let cfg = Config::default();
            let p = WaterParams::from(&cfg);
            let s1 = grow_stability(s0, delta, &p);
            prop_assert!(s1 >= s0 - 1e-12, "S 倒退了：{} → {}（delta={}）", s0, s1, delta);
            prop_assert!(s1 <= cfg.ball_stability_max + 1e-12,
                "S 超过上限：{} > {}（s0={} delta={}）", s1, cfg.ball_stability_max, s0, delta);
            // 再强化一次仍然单调
            let s2 = grow_stability(s1, delta, &p);
            prop_assert!(s2 >= s1 - 1e-12, "第二次强化 S 倒退：{} → {}", s1, s2);
        }

        /// 不变量：零增量的路过球不改变 S（“没想起来”不留痕迹）
        #[test]
        fn zero_delta_never_grows_stability(s0 in 0.0f64..30.0) {
            let cfg = Config::default();
            let p = WaterParams::from(&cfg);
            prop_assert_eq!(grow_stability(s0, 0.0, &p), s0);
            prop_assert_eq!(grow_stability(s0, -1.0, &p), s0);
        }
    }

    // ============================================================
    // 概念确认条目：注入渲染
    // ============================================================

    /// 条目 76「不切割完整球」
    ///
    /// 一个球的内容要么完整注入、要么完全不注入。预算只装得下 100 token
    /// 而球有 250 token 时，**整个球不注入**——模型看到的不能是半条记忆。
    /// 关掉 `tokens_per_size` 预筛，专门验证实际字符估算那条路径。
    #[tokio::test]
    async fn injection_never_splits_a_ball() {
        let store = temp_store();
        let long_text = "长".repeat(1000); // 1000 字 ÷ 4 = 250 token
        let short_text = "短".repeat(40); // 40 字 ÷ 4 = 10 token

        let balls = vec![
            sample_ball_with_content(0, 1.0, vec![1.0, 0.0], &[long_text.as_str()]),
            sample_ball_with_content(1, 1.0, vec![0.9, 0.1], &[short_text.as_str()]),
        ];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        let lit: Vec<LitBall> = (0..2)
            .map(|i| LitBall {
                ball_id: BallId(i),
                water: 1.0,
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            })
            .collect();

        let mut cfg = (*sample_config()).clone();
        cfg.flow_context_blend_alpha = 0.0;
        cfg.injection_mode = InjectionMode::Token;
        cfg.token_budget = 100;
        cfg.tokens_per_size = 0.0; // 关掉预筛，只留实际 token 判断

        let r = SettleEngine::new(Arc::new(cfg))
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], None)
            .await
            .unwrap();

        let injected: Vec<u64> = r
            .injection_blocks
            .iter()
            .flat_map(|b| b.ball_ids.iter().map(|id| id.0))
            .collect();
        assert_eq!(injected, vec![1], "长球整条不注入，不能只截前 100 token: {injected:?}");
        assert!(
            r.injection_blocks
                .iter()
                .all(|b| !b.text.starts_with("长长长")),
            "不该出现被截断的长球"
        );
    }

    /// 条目 77「渲染档位」
    ///
    /// 注入块按 semantic_similarity 分档，四档对应不同置信度：
    /// ≥0.7 清晰、0.6–0.7 深印象、0.5–0.6 有印象。低于 0.5 是最低强化球，不参与注入。
    #[tokio::test]
    async fn render_confidence_tiers_follow_similarity() {
        let store = temp_store();
        let balls = vec![
            sample_ball_with_content(0, 1.0, vec![1.0, 0.0], &["清晰"]),
            sample_ball_with_content(1, 1.0, vec![0.65, 0.7602], &["较深印象"]),
            sample_ball_with_content(2, 1.0, vec![0.55, 0.8352], &["有印象"]),
        ];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        let lit: Vec<LitBall> = (0..3)
            .map(|i| LitBall {
                ball_id: BallId(i),
                water: 1.0,
                supplement: 0.0,
                depth: 0,
                via_pipe: None,
            })
            .collect();

        let mut cfg = (*sample_config()).clone();
        cfg.flow_context_blend_alpha = 0.0;

        let r = SettleEngine::new(Arc::new(cfg))
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], Some("这个项目怎么用 Rust 写服务端"))
            .await
            .unwrap();

        let by_id: HashMap<u64, InjectionConfidence> = r
            .injection_blocks
            .iter()
            .flat_map(|b| {
                b.ball_ids
                    .iter()
                    .map(move |id| (id.0, b.confidence))
            })
            .collect();
        assert_eq!(by_id.get(&0), Some(&InjectionConfidence::Clear), "cos=1.0 应为清晰档");
        assert_eq!(by_id.get(&1), Some(&InjectionConfidence::DeepImpression), "cos=0.65 应为深印象档");
        assert_eq!(by_id.get(&2), Some(&InjectionConfidence::Impression), "cos=0.55 应为有印象档");

        // 条目 77：四档措辞由系统侧生成，每档的开头必须不同——
        // 否则模型看不出这条记忆有多可靠。
        //
        // topic 只在首块（清晰档）出现一次：同一个 query 下四档各成一块，
        // 每块都重述「关于「X」」是纯重复。后三块用衔接措辞。
        let rendered: HashMap<u64, &str> = r
            .injection_blocks
            .iter()
            .flat_map(|b| {
                b.ball_ids
                    .iter()
                    .map(move |id| (id.0, b.rendered.as_str()))
            })
            .collect();
        // X 是 query 原文，不是记忆内容开头
        assert!(
            rendered[&0].starts_with("[记忆] 关于「这个项目怎么用 Rust 写服务端」，我记得："),
            "清晰档措辞：{}",
            rendered[&0]
        );
        assert!(
            rendered[&1].starts_with("另外，我对这些有比较深的印象"),
            "深印象档措辞：{}",
            rendered[&1]
        );
        assert!(
            rendered[&2].starts_with("另外，我还有些印象"),
            "印象档措辞：{}",
            rendered[&2]
        );
        // topic 只在首块出现一次
        let topic_hits: usize = r
            .injection_blocks
            .iter()
            .map(|b| b.rendered.matches("这个项目怎么用 Rust 写服务端").count())
            .sum();
        assert_eq!(topic_hits, 1, "topic 不应在多个块里重复");
        // 内容本体必须原样保留在渲染文本里
        assert!(rendered[&0].ends_with("清晰"));
    }

    /// 条目 77：没有 query 文本时不编造主题
    ///
    /// 拿首条内容的开头当 X 会和 Y 重复（X 就是 Y 的前缀），
    /// 且句首多是「用户说他…」这类无信息量的叙述开头。
    /// 宁可不带 X，也不假装知道用户在问什么。
    #[tokio::test]
    async fn render_without_query_text_omits_topic() {
        let store = temp_store();
        let balls = vec![sample_ball_with_content(0, 1.0, vec![1.0, 0.0], &["用户说他今天在杭州开会"])];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        let lit = vec![LitBall {
            ball_id: BallId(0),
            water: 1.0,
            supplement: 0.0,
            depth: 0,
            via_pipe: None,
        }];
        let mut cfg = (*sample_config()).clone();
        cfg.flow_context_blend_alpha = 0.0;

        let r = SettleEngine::new(Arc::new(cfg))
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], None)
            .await
            .unwrap();

        let text = &r.injection_blocks[0].rendered;
        assert_eq!(text, "[记忆] 我记得：用户说他今天在杭州开会");
        assert!(!text.contains("关于"), "没有 query 就不该出现「关于 X」");
    }

    /// 条目 77：X 过长时截断，不把整句问题复述一遍
    #[tokio::test]
    async fn render_truncates_long_topic() {
        let store = temp_store();
        let balls = vec![sample_ball_with_content(0, 1.0, vec![1.0, 0.0], &["内容"])];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;
        let lit = vec![LitBall {
            ball_id: BallId(0),
            water: 1.0,
            supplement: 0.0,
            depth: 0,
            via_pipe: None,
        }];
        let mut cfg = (*sample_config()).clone();
        cfg.flow_context_blend_alpha = 0.0;

        let long = "帮我看看这个 Rust 项目里所有 unwrap 该怎么换成 expect 并加上下文信息";
        let r = SettleEngine::new(Arc::new(cfg))
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], Some(long))
            .await
            .unwrap();

        let text = &r.injection_blocks[0].rendered;
        let topic = text
            .split('「')
            .nth(1)
            .and_then(|s| s.split('」').next())
            .expect("渲染文本里应有「X」");
        assert_eq!(topic.chars().count(), TOPIC_MAX_CHARS + 1, "24 字 + 省略号");
        assert!(topic.ends_with('…'));
    }

    /// 条目 67「折扣触底」
    ///
    /// `max(min_discount, 1 - per_hop × 跳数)`：深度 5 折扣 0.5，深度 10 还是 0.5。
    /// 两个同余弦、同大小的球，只差深度 5 和 10，强化增量必须完全相等。
    #[tokio::test]
    async fn path_discount_bottoms_out_at_min_discount() {
        let store = temp_store();
        let balls = vec![
            sample_ball_with_content(0, 1.0, vec![1.0, 0.0], &["深 5"]),
            sample_ball_with_content(1, 1.0, vec![1.0, 0.0], &["深 10"]),
        ];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: vec![],
        };
        seed(&store, balls, vec![]).await;

        let lit = vec![
            LitBall {
                ball_id: BallId(0),
                water: 1.0,
                supplement: 0.0,
                depth: 5,
                via_pipe: None,
            },
            LitBall {
                ball_id: BallId(1),
                water: 1.0,
                supplement: 0.0,
                depth: 10,
                via_pipe: None,
            },
        ];

        let mut cfg = (*sample_config()).clone();
        cfg.flow_context_blend_alpha = 0.0;
        assert!(
            (cfg.discount_per_hop * 5.0 + cfg.min_discount - 1.0).abs() < 1e-9,
            "前置条件：5 跳刚好触底（per_hop=0.1, min=0.5）"
        );
        let min_discount = cfg.min_discount;

        SettleEngine::new(Arc::new(cfg))
            .settle(&store, &lit, &sub, &[&[1.0, 0.0]], &[], None)
            .await
            .unwrap();

        let a = store
            .get_ball(BallId(0))
            .await
            .unwrap()
            .unwrap();
        let b = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert!(
            (a.ball_stored_size - b.ball_stored_size).abs() < 1e-12,
            "深度 5 与 10 折扣都是 {:.2}，增量应相等：{} vs {}",
            min_discount,
            a.ball_stored_size,
            b.ball_stored_size
        );
    }
}
