//! 流动引擎
//!
//! 管理一次流动的完整生命周期：
//! 1. 选择起始球（嵌入相似度 Top-K）
//! 2. 注水（初始水量 = 基础水量，固定预算，不随调用方变化）
//! 3. 逐跳传播（BFS，水量衰减）
//! 4. 补充（球自身贡献水量）
//! 5. 安全阀（深度/点亮数上限）

use dayu_domain::error::*;
use dayu_domain::multivec::{combined_calibrated, maxsim_norm};
use dayu_domain::traits::*;
use dayu_domain::types::*;
use dayu_observability::{
    METRIC_BLOCKED_PIPE_COUNT, METRIC_FLOW_LOSS_BY_PIPE_WEIGHT, METRIC_FLOW_SUPPLEMENT_BY_PIPE_WEIGHT,
    METRIC_FLOW_DEPTH_REACHED, METRIC_FLOW_TRIGGER_RATE, METRIC_LIT_BALL_COUNT, MetricsRecorder,
};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::loss::LossModel;

/// 起始球候选超采倍数（仅在开启同义去重时生效）
///
/// 去重会丢弃近似副本，若只按 `start_top_n` 取候选，副本一多就会只剩 1 个起始球。
/// 4 倍足够覆盖「同一句话被记录多次」的常见情况，检索成本仍是常数级。
const START_CANDIDATE_OVERSAMPLE: usize = 4;

/// 把 `(BallId, 分)` 序列转成查表
fn base_scores(v: &[(BallId, f64)]) -> HashMap<BallId, f64> {
    v.iter().copied().collect()
}

/// 合并两条通道的分数：逐球取最大，按降序输出
///
/// 逐球取 max 而不是相加：两条通道是「证据」，不是「加分项」。
/// 相加会让两个中等证据胜过一个强证据，实测会把 A 类从 87.5% 拉到 75%
/// （`docs/37` §四发现 3）。
fn merge_max(a: HashMap<BallId, f64>, b: HashMap<BallId, f64>) -> Vec<(BallId, f64)> {
    let mut out: HashMap<BallId, f64> = a;
    for (id, s) in b {
        out.entry(id)
            .and_modify(|v| {
                if s > *v {
                    *v = s;
                }
            })
            .or_insert(s);
    }
    let mut v: Vec<(BallId, f64)> = out.into_iter().collect();
    // 分数相同按 BallId 升序：`HashMap` 迭代顺序随机，
    // 不加 tiebreaker 会让「同一输入两次召回」结果不同（contract 测试要求）。
    v.sort_by(|x, y| {
        y.1.partial_cmp(&x.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| x.0.cmp(&y.0))
    });
    v
}

/// 按扩散区域重叠度对源做连通分组
///
/// 重叠度 = |A∩B| / |A∪B|；重叠关系有传递性（A↔B、B↔C → 三者同组）。
/// 不扩散的源（可达集只有自己或为空）不构成独立区域，与任何源视为同组。
fn group_by_overlap(reach: &[std::collections::HashSet<BallId>], threshold: f64) -> Vec<Vec<usize>> {
    let n = reach.len();
    if n <= 1 {
        return vec![(0..n).collect()];
    }
    let mut parent: Vec<usize> = (0..n).collect();
    for i in 0..n {
        for j in (i + 1)..n {
            let overlap = if reach[i].len() <= 1 || reach[j].len() <= 1 {
                1.0
            } else {
                let inter = reach[i]
                    .intersection(&reach[j])
                    .count() as f64;
                let union = reach[i]
                    .union(&reach[j])
                    .count() as f64;
                if union > 0.0 { inter / union } else { 0.0 }
            };
            if overlap >= threshold {
                let ri = find_root(&mut parent, i);
                let rj = find_root(&mut parent, j);
                if ri != rj {
                    parent[ri] = rj;
                }
            }
        }
    }
    let mut groups: std::collections::BTreeMap<usize, Vec<usize>> = std::collections::BTreeMap::new();
    for i in 0..n {
        let r = find_root(&mut parent, i);
        groups
            .entry(r)
            .or_default()
            .push(i);
    }
    groups.into_values().collect()
}

/// 并查集查找（路径压缩）：用于起始球分组
fn find_root(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

/// 流动引擎
///
/// 管道粗细 w_eff 同时决定阻力和损耗——粗管好过且损耗小，细管难通过且损耗大。
/// 逐跳计算顺序：先扣损、再判断阻力。损失确定发生，不管通过与否。
pub struct FlowEngine {
    config: Arc<Config>,
    loss_model: Arc<dyn LossModel>,
    metrics: Option<Arc<dyn MetricsRecorder>>,
    clock: Arc<dyn dayu_domain::traits::Clock>,
    /// 多向量后端（`docs/35` §5.2）：`None` 时退化纯余弦
    multivec: Option<Arc<dyn MultiVectorBackend>>,
    /// 词面索引（`docs/35` §3.5）：`None` 时不走 BM25
    ///
    /// `RwLock` 而不是 `Mutex`：检索是读多写少（每次 recall 读一次、
    /// 每次建球写一次），读锁可并发。
    lexical: Option<Arc<std::sync::RwLock<dayu_lexical::LexicalStore>>>,
}

/// 一次流动的完整结果
///
/// `Deref<Target = [LitBall]>` 让既有调用方（`.iter()` / `.len()` / 索引）
/// 无需改动即可继续工作；需要“被挡管道”时再取 `.blocked_pipes`。
#[derive(Debug)]
pub struct FlowOutcome {
    /// 被点亮的球（按到达顺序）
    pub lit_balls: Vec<LitBall>,
    /// 被水冲过但没通过的管道（结算时 `blocked_count += 1`）
    pub blocked_pipes: Vec<PipeId>,
    /// 起始球选择耗时（毫秒）
    ///
    /// 与 `recall` span 的 `flow_ms` 分开记：「从哪开始」和「水怎么扩散」
    /// 是两回事。大库上 `flow_ms` 慢时，不拆开就不知道是索引检索慢
    /// 还是扩散本身慢，优化会打偏。
    pub starts_ms: u64,
}

impl std::ops::Deref for FlowOutcome {
    type Target = [LitBall];
    fn deref(&self) -> &Self::Target {
        &self.lit_balls
    }
}

impl FlowEngine {
    /// 创建流动引擎（使用默认 PipeWeightLossModel）
    pub fn new(config: Arc<Config>) -> Self {
        Self {
            config,
            loss_model: Arc::new(crate::loss::PipeWeightLossModel),
            metrics: None,
            clock: Arc::new(dayu_domain::traits::SystemClock),
            multivec: None,
            lexical: None,
        }
    }

    /// 注入时钟（测试/回放用）
    pub fn with_clock(mut self, clock: Arc<dyn dayu_domain::traits::Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// 创建流动引擎（指定损失模型，用于对照实验）
    pub fn with_loss_model(config: Arc<Config>, loss_model: Arc<dyn LossModel>) -> Self {
        Self {
            config,
            loss_model,
            metrics: None,
            clock: Arc::new(dayu_domain::traits::SystemClock),
            multivec: None,
            lexical: None,
        }
    }

    /// 注入多向量后端（`docs/35` §5.2）
    ///
    /// 只有注入且 `config.multivec.enabled` 时，`flow_with_query`
    /// 才会走 MaxSim 重排。不注入则完全退化纯余弦，行为与之前一致。
    pub fn with_multivec(mut self, backend: Arc<dyn MultiVectorBackend>) -> Self {
        self.multivec = Some(backend);
        self
    }

    /// 运行时注入多向量后端（`DayuCore` 构造后再设置）
    ///
    /// 与 [`with_multivec`](Self::with_multivec) 的区别：这个是 `&mut self`，
    /// 用于「引擎已经建好、后置注入」的场景，避免重建整个引擎丢失
    /// `metrics` / `clock` / `loss_model`。
    pub fn set_multivec(&mut self, backend: Arc<dyn MultiVectorBackend>) {
        self.multivec = Some(backend);
    }

    /// 运行时注入词面索引（`docs/35` §3.5）
    pub fn set_lexical(&mut self, index: Arc<std::sync::RwLock<dayu_lexical::LexicalStore>>) {
        self.lexical = Some(index);
    }

    /// 设置指标记录器
    pub fn with_metrics(mut self, metrics: Arc<dyn MetricsRecorder>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// 执行一次流动（单输入源）
    ///
    /// 返回点亮球列表（按到达顺序），供结算引擎使用。
    pub async fn flow(&self, storage: &dyn StorageBackend, embedding: &[f32]) -> Result<FlowOutcome, FlowError> {
        self.flow_multi(storage, &[embedding])
            .await
    }

    /// 执行一次流动，附带查询原文（`docs/35` §5.2）
    ///
    /// 与 [`flow`](Self::flow) 的唯一区别：起始球选择时可用 `query_text`
    /// 走 MaxSim 重排。`flow` 保持原签名，因为 51 处调用点里绝大多数
    /// （测试、离线任务）没有原文。
    ///
    /// # 为什么 query 是 `Option`
    ///
    /// 多向量通道需要「原文」而非「嵌入」——ColBERT 是 token 级的，
    /// 从 1024 维池化向量无法还原 token 序列。所以调用方有原文时传，
    /// 没有（如只存了嵌入的回放场景）就退化为纯余弦。
    pub async fn flow_with_query(
        &self,
        storage: &dyn StorageBackend,
        embedding: &[f32],
        query_text: Option<&str>,
    ) -> Result<FlowOutcome, FlowError> {
        self.flow_multi_with_query(storage, &[embedding], query_text)
            .await
    }

    /// 多输入源流动：用户消息、工具结果、模型自身输出可能各自产生查询嵌入
    ///
    /// 三步（docs/02 多输入源汇合）：
    /// 1. 各源独立选起始球，合并加载子图
    /// 2. 按“扩散区域是否重叠”对源做连通分组——重叠度 = |A∩B|/|A∪B|，
    ///    低于阈值的源各自独立流动，高于阈值的并成一组
    /// 3. 总水量 `W₀ × min(1 + source_bonus×(n−1), source_cap)`，按各源最高余弦占比
    ///    分到组内，组内再按球余弦分到各起始球；同一球被多源命中时受
    ///    `multi_source_merge_cap` 约束
    ///
    /// 单源（`sources.len() == 1`）时放大系数恒为 1，退化为“命中几个球都不改变总注水量”。
    pub async fn flow_multi(
        &self,
        storage: &dyn StorageBackend,
        sources: &[&[f32]],
    ) -> Result<FlowOutcome, FlowError> {
        self.flow_multi_with_query(storage, sources, None)
            .await
    }

    /// 多源流动 + 查询原文
    ///
    /// `query_text` 只用于**第一个源**的起始球重排：多源场景下每个源有各自的
    /// 原文，而当前调用方（`recall_multi`）只传嵌入。多源 + 多原文的重排
    /// 等真正有需求时再加。
    pub async fn flow_multi_with_query(
        &self,
        storage: &dyn StorageBackend,
        sources: &[&[f32]],
        query_text: Option<&str>,
    ) -> Result<FlowOutcome, FlowError> {
        if sources.is_empty() {
            return Err(FlowError::NoStartingBalls);
        }

        // 1. 各源独立选起始球；空源剔除（空源不参与分组，否则会被误判为“不扩散”）
        let t_starts = std::time::Instant::now();
        let mut per_source: Vec<Vec<(BallId, f64)>> = Vec::with_capacity(sources.len());
        for (i, emb) in sources.iter().enumerate() {
            let text = if i == 0 { query_text } else { None };
            per_source.push(self.select_starts(storage, emb, text).await?);
        }
        let starts_ms = t_starts.elapsed().as_millis() as u64;
        let kept: Vec<usize> = (0..sources.len())
            .filter(|i| !per_source[*i].is_empty())
            .collect();
        if kept.is_empty() {
            return Err(FlowError::NoStartingBalls);
        }
        let queries: Vec<&[f32]> = kept
            .iter()
            .map(|&i| sources[i])
            .collect();
        let per_source: Vec<Vec<(BallId, f64)>> = kept
            .iter()
            .map(|&i| per_source[i].clone())
            .collect();

        // 2. 合并加载子图
        let mut all_ids: Vec<BallId> = per_source
            .iter()
            .flatten()
            .map(|(id, _)| *id)
            .collect();
        all_ids.sort();
        all_ids.dedup();
        let sub = storage
            .load_subgraph(&all_ids, self.config.max_flow_depth)
            .await?;

        // 3. 按扩散区域重叠度分组
        let mut adjacency: HashMap<BallId, Vec<BallId>> = HashMap::new();
        for pipe in &sub.pipes {
            adjacency
                .entry(pipe.a)
                .or_default()
                .push(pipe.b);
            adjacency
                .entry(pipe.b)
                .or_default()
                .push(pipe.a);
        }
        let reach: Vec<std::collections::HashSet<BallId>> = per_source
            .iter()
            .map(|starts| {
                starts
                    .iter()
                    .flat_map(|(id, _)| self.reachable_set(&adjacency, *id))
                    .collect()
            })
            .collect();
        let groups = group_by_overlap(
            &reach,
            self.config
                .multi_source_overlap_threshold,
        );

        // 4. 总水量与各源子预算
        let n = queries.len();
        let strong_cue = per_source.iter().any(|s| {
            s.iter()
                .any(|(_, c)| *c >= self.config.strong_cue_threshold)
        });
        let cue_multiplier = if strong_cue {
            self.config
                .strong_cue_multiplier
        } else {
            1.0
        };
        let amplify =
            if n > 1 { (1.0 + self.config.source_bonus * (n as f64 - 1.0)).min(self.config.source_cap) } else { 1.0 };
        // 条目 1.1：W₀ 是每次激活的固定预算，唯一放大来源是强线索（1.6）与多源（1.7），
        // 两者都由可观测信号触发，不接受调用方传入的任意系数。
        let total_water = self.config.total_water_budget * cue_multiplier * amplify;

        let max_cos: Vec<f64> = per_source
            .iter()
            .map(|s| {
                s.iter()
                    .map(|(_, c)| c.max(0.0))
                    .fold(0.0, f64::max)
            })
            .collect();
        let cos_sum: f64 = max_cos.iter().sum();

        // 条目 8「除零防御」+ 条目 3「无球超阈值」
        //
        // `cos_sum = 0` 意味着所有源的最高余弦都是 0——它们与输入毫无关系。
        // 这与「无球超阈值」是同一件事，本轮不注水、正常状态非故障。
        // 曾经的「平均分兑底」把它变成了「注水并扩散」：cos=0 的球被点亮，
        // 水沿管道流到下游，下游球可能与查询有非零余弦而被结算强化——
        // 等于用一次毫无依据的注水往图里沉淀噪声，而且一码两义。
        if cos_sum <= 0.0 {
            if let Some(ref m) = self.metrics {
                m.record_counter(METRIC_FLOW_TRIGGER_RATE, 1, &[("status", "skipped_zero_cosine")]);
            }
            return Err(FlowError::NoStartingBalls);
        }

        let source_budget: Vec<f64> = max_cos
            .iter()
            .map(|c| total_water * c / cos_sum)
            .collect();

        // 5. 每组一次流动
        let mut lit_balls: Vec<LitBall> = Vec::new();
        let mut blocked_pipes: Vec<PipeId> = Vec::new();
        for group in &groups {
            let seeds = self.build_seeds(group, &per_source, &source_budget);
            let (mut lit, mut blocked) = self.propagate(&sub, &seeds, &queries);
            lit_balls.append(&mut lit);
            blocked_pipes.append(&mut blocked);
        }

        // 6. 合并去重：组间可达集不重叠，但实际点亮集仍可能相交（水没走到的地方）
        lit_balls.sort_by_key(|l| (l.ball_id, l.depth));
        let mut deduped: Vec<LitBall> = Vec::with_capacity(lit_balls.len());
        for l in lit_balls {
            match deduped.last_mut() {
                Some(last) if last.ball_id == l.ball_id => {
                    if l.water > last.water {
                        *last = l;
                    }
                }
                _ => deduped.push(l),
            }
        }
        deduped.truncate(self.config.max_lit_ball_count);
        Ok(FlowOutcome {
            lit_balls: deduped,
            blocked_pipes,
            starts_ms,
        })
    }

    /// 组内起始球种子：各源子预算按球余弦分，同球多源命中累加并受 `merge_cap` 约束
    fn build_seeds(
        &self,
        group: &[usize],
        per_source: &[Vec<(BallId, f64)>],
        source_budget: &[f64],
    ) -> Vec<(BallId, f64)> {
        let mut merged: HashMap<BallId, (f64, f64)> = HashMap::new();
        for &si in group {
            let starts = &per_source[si];
            let budget = source_budget[si];
            let sim_sum: f64 = starts
                .iter()
                .map(|(_, c)| c.max(0.0))
                .sum();
            for &(id, cos) in starts {
                let w = if sim_sum > 0.0 { budget * cos.max(0.0) / sim_sum } else { budget / starts.len() as f64 };
                let e = merged
                    .entry(id)
                    .or_insert((0.0, 0.0));
                e.0 += w;
                e.1 = e.1.max(w);
            }
        }
        let mut seeds: Vec<(BallId, f64)> = merged
            .into_iter()
            .map(|(id, (sum, max_single))| {
                (
                    id,
                    sum.min(
                        max_single
                            * self
                                .config
                                .multi_source_merge_cap,
                    ),
                )
            })
            .collect();
        seeds.sort_by_key(|(id, _)| *id);
        seeds
    }

    /// 纯图可达集合（不含水量判断）：从 `start` 出发、`max_flow_depth` 跳内能到达的球
    fn reachable_set(
        &self,
        adjacency: &HashMap<BallId, Vec<BallId>>,
        start: BallId,
    ) -> std::collections::HashSet<BallId> {
        let mut seen = std::collections::HashSet::new();
        let mut queue = VecDeque::new();
        queue.push_back((start, 0usize));
        while let Some((cur, d)) = queue.pop_front() {
            if !seen.insert(cur) {
                continue;
            }
            if d >= self.config.max_flow_depth {
                continue;
            }
            if let Some(ns) = adjacency.get(&cur) {
                for &nb in ns {
                    queue.push_back((nb, d + 1));
                }
            }
        }
        seen
    }

    /// 选择起始球：嵌入相似度 Top-K
    ///
    /// 两道阈值：
    /// - 绝对：`cos ≥ start_ball_threshold`（挡住完全不相关的球）
    /// - 相对：`cos ≥ 最佳命中 × start_ball_relative_threshold`（挡住“勉强相关”的球）
    ///
    /// 相对阈值是必需的：球数上万时，总会有几个球余弦超过 0.3，
    /// 只靠绝对阈值会让起始球数量随图规模增长，最终淹没整图。
    /// 起始球选择的只读探针（`docs/37` 评测用）
    ///
    /// 返回重排后的完整候选序列（已去重、已截断到 `start_top_n`）。
    /// 与 `flow` 的区别：不做扩散和结算，直接暴露「重排把谁排到了前面」。
    ///
    /// 为什么需要它：`recall` 的返回值是注入块，块内顺序由结算决定，
    /// 起始球的排序效应会被扩散掩盖。评测通道价值必须看这一层。
    pub async fn probe_starts(
        &self,
        storage: &dyn StorageBackend,
        embedding: &[f32],
        query_text: Option<&str>,
    ) -> Result<Vec<(BallId, f64)>, FlowError> {
        self.select_starts(storage, embedding, query_text)
            .await
    }

    async fn select_starts(
        &self,
        storage: &dyn StorageBackend,
        embedding: &[f32],
        query_text: Option<&str>,
    ) -> Result<Vec<(BallId, f64)>, FlowError> {
        // L1 分段：只看这一层时，需要知道检索/重排/去重各占多少。
        // 只在 debug 级别输出，默认不产生日志行。
        let t0 = std::time::Instant::now();
        // 多取候选：去重会丢掉一部分，只取 `start_top_n` 个候选会让去重后
        // 只剩 1 个起始球（候选全是同一句话的副本）。先超采再去重截断。
        let fetch_n = if self
            .config
            .start_dedupe_threshold
            > 0.0
        {
            self.config
                .start_top_n
                .saturating_mul(START_CANDIDATE_OVERSAMPLE)
        } else {
            self.config.start_top_n
        };
        let candidates = storage
            .search_by_embedding(embedding, fetch_n)
            .await?;
        let search_ms = t0.elapsed().as_millis() as u64;

        let best = candidates
            .iter()
            .map(|(_, sim)| *sim as f64)
            .fold(f64::NEG_INFINITY, f64::max);

        // 相对下界。开启 `start_ball_fill_to_top_n` 时，下界不能高于
        // 「候选池里第 start_top_n 名的分数」——否则相对阈值会把起点饿死，
        // 配了 6 个却只拿到 1-2 个（大库里 top-24 分数分布很陡）。
        // 绝对阈值仍由下面的 filter 卡住，补进来的不会是纯噪声。
        let relative_floor = if !best.is_finite() {
            f64::INFINITY
        } else {
            let by_ratio = best
                * self
                    .config
                    .start_ball_relative_threshold;
            if self.config.start_ball_fill_to_top_n {
                // 候选池已按分数降序（`search_by_embedding` 保证）。
                // 取第 `start_top_n` 名；池子不够长时退到最后一个——
                // 否则「池子只有 2 个但配了 6 个」会原地不动，起点仍被饿死。
                let pool: Vec<f64> = candidates
                    .iter()
                    .map(|(_, sim)| *sim as f64)
                    .filter(|s| *s >= self.config.start_ball_threshold)
                    .collect();
                let idx = self
                    .config
                    .start_top_n
                    .saturating_sub(1)
                    .min(pool.len().saturating_sub(1));
                match pool.get(idx) {
                    Some(n) => by_ratio.min(*n),
                    None => by_ratio,
                }
            } else {
                by_ratio
            }
        };

        let filtered: Vec<_> = candidates
            .into_iter()
            .filter(|(_, sim)| {
                let s = *sim as f64;
                s >= self.config.start_ball_threshold && s >= relative_floor
            })
            .map(|(id, sim)| (id, sim as f64))
            .collect();

        // 两条增强通道并行重排，取逐球最大分
        //
        // 串行叠加会互相伤害：BM25 先把某个错误球拉到 1.0，
        // MaxSim 再在 1.0 的基础上做 `cos + β·max(0, ...)` 已无空间，
        // 正确球反而追不上。并行取 max 让两条通道各自独立发言，
        // 谁给出更强的证据就用谁的（`docs/37` §四发现 3）。
        let base = filtered;
        let t_rerank = std::time::Instant::now();
        let by_mv = self
            .rerank_by_maxsim(storage, query_text, base.clone())
            .await?;
        let by_lex = self.rerank_by_lexical(query_text, base);
        let filtered = merge_max(base_scores(&by_mv), base_scores(&by_lex));

        // 同义去重：`start_top_n` 的预算会被「同一句话的不同写法」吃光。
        // 候选已按余弦降序，贪心保留——与已选球余弦 ≥ 阈值的候选直接跳过。
        // 只比球向量，不看内容：阈值必须高于语义反转（实测 0.828），否则会把
        // 「我喜欢」和「我不喜欢」当成重复。同义改写的合并交给离线任务。
        let t_dedupe = std::time::Instant::now();
        let mut selected = self
            .dedupe_starts(filtered, storage)
            .await?;
        selected.truncate(self.config.start_top_n);

        if tracing::enabled!(tracing::Level::DEBUG) {
            tracing::debug!(
                candidates = selected.len(),
                threshold = self.config.start_ball_threshold,
                dedupe_threshold = self.config.start_dedupe_threshold,
                relative_floor,
                best,
                // 分段：search 是索引检索，rerank 是两路重排，dedupe 是同义去重
                search_ms,
                rerank_ms = t_rerank.elapsed().as_millis() as u64,
                dedupe_ms = t_dedupe.elapsed().as_millis() as u64,
                total_ms = t0.elapsed().as_millis() as u64,
                balls = ?selected
                    .iter()
                    .map(|(id, sim)| format!("{}@{:.3}", id.0, sim))
                    .collect::<Vec<_>>(),
                "起始球选择"
            );
        }

        Ok(selected)
    }

    /// 起始球同义去重
    ///
    /// `threshold <= 0` 时不去重。否则按余弦降序贪心：候选与任一已选球的
    /// MaxSim 重排（`docs/35` §5.2）
    ///
    /// 把余弦候选的分数从 `cos` 换成 `combined(cos, maxsim_norm, beta)`。
    /// 没有多向量后端、未开启、编码失败、或候选为空时原样返回——
    /// 任何一步失败都退化纯余弦，不让新通道成为新的故障点。
    ///
    /// 只对前 `top_k` 个算：MaxSim 是 `O(n_tokens × m_tokens × dim)`，
    /// 比一次点积贵 2–3 个数量级；候选已按余弦降序，`top_k` 之外的
    /// 球即使 MaxSim 满分也未必能进 `start_top_n`。
    async fn rerank_by_maxsim(
        &self,
        storage: &dyn StorageBackend,
        query_text: Option<&str>,
        candidates: Vec<(BallId, f64)>,
    ) -> Result<Vec<(BallId, f64)>, FlowError> {
        let (Some(text), Some(backend)) = (query_text, self.multivec.as_ref()) else {
            return Ok(candidates);
        };
        if !self.config.multivec.enabled || candidates.is_empty() {
            return Ok(candidates);
        }

        let q_mv = match backend.encode_tokens(text).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "query 多向量编码失败，退化为纯余弦");
                return Ok(candidates);
            }
        };
        let Some(q_mat) = q_mv.view() else {
            return Ok(candidates);
        };

        let pool: Vec<(BallId, f64)> = candidates
            .iter()
            .filter(|(_, cos)| *cos >= self.config.multivec.gate_min_cos)
            .take(self.config.multivec.top_k)
            .copied()
            .collect();
        if pool.is_empty() {
            return Ok(candidates);
        }

        let ids: Vec<BallId> = pool.iter().map(|(id, _)| *id).collect();
        let mvs = storage.get_multivectors(&ids).await?;

        let mut scored: HashMap<BallId, f64> = candidates.iter().copied().collect();
        for ((id, cos), mv) in pool.iter().zip(mvs.iter()) {
            let Some(doc_mv) = mv else { continue };
            let Some(doc_mat) = doc_mv.view() else { continue };
            let Some(ms) = maxsim_norm(q_mat, doc_mat) else {
                continue;
            };
            scored.insert(
                *id,
                combined_calibrated(
                    *cos,
                    f64::from(ms),
                    self.config.multivec.beta,
                    self.config.multivec.bias,
                ),
            );
        }

        let mut out: Vec<(BallId, f64)> = scored.into_iter().collect();
        out.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        Ok(out)
    }

    /// 词面重排（`docs/35` §3.5）
    ///
    /// 与 MaxSim 同构：`combined = cos + beta * max(0, bm25_norm - cos)`。
    /// 未开启、无索引、查询为空、索引为空时原样返回。
    ///
    /// # 为什么叠在 MaxSim 之后而不是并列
    ///
    /// 两条通道各自回答「为什么这个球相关」：MaxSim 是词级语义证据，
    /// BM25 是词面精确证据。串行叠加让第二个通道在第一个的基础上
    /// 继续加分，而不会互相覆盖——先加的那个不会因为后加的分数低而
    /// 被拉回去（`combined` 的条件性质保证了这点）。
    fn rerank_by_lexical(
        &self,
        query_text: Option<&str>,
        candidates: Vec<(BallId, f64)>,
    ) -> Vec<(BallId, f64)> {
        let (Some(text), Some(index)) = (query_text, self.lexical.as_ref()) else {
            return candidates;
        };
        let cfg = &self.config.lexical;
        if !cfg.enabled || candidates.is_empty() || text.trim().is_empty() {
            return candidates;
        }

        // 读锁只在这一段内持有：`search` 是纯同步计算，没有 await
        let hits = {
            let guard = match index.read() {
                Ok(g) => g,
                Err(e) => {
                    tracing::warn!(error = %e, "词面索引读锁中毒，跳过 BM25");
                    return candidates;
                }
            };
            match guard.search(text, cfg.top_k) {
                Ok(h) => h,
                Err(e) => {
                    tracing::warn!(error = %e, "词面检索失败，跳过 BM25");
                    return candidates;
                }
            }
        };
        if hits.is_empty() {
            return candidates;
        }
        tracing::debug!(query = %text, hits = hits.len(), "BM25 命中");

        let bm25: HashMap<BallId, f64> = hits.into_iter().collect();

        // 池内相对归一化（`docs/35` §3.5，`docs/37` §四发现 2）
        //
        // 绝对 BM25 分与余弦不可比：单个强匹配词的归一化分只有 0.3–0.4，
        // 而余弦常在 0.7–0.9。但直接把池内最强命中映射到 1.0 也不行——
        // 那会压过任何余弦（实测 A 类从 87.5% 掉到 75%，见 `docs/37` §四）。
        //
        // 所以映射到 `[FLOOR, CEIL]`，`CEIL` 取 0.70：略高于余弦的
        // p90（实测 0.66），使「强词面命中」能追平优秀余弦但不会
        // 无条件封顶。
        const FLOOR: f64 = 0.45;
        const CEIL: f64 = 0.70;
        let max_s = bm25.values().copied().fold(f64::NEG_INFINITY, f64::max);
        let min_s = bm25.values().copied().fold(f64::INFINITY, f64::min);
        let span = max_s - min_s;
        let rel = |s: f64| -> f64 {
            if span <= 1e-9 {
                CEIL
            } else {
                FLOOR + (CEIL - FLOOR) * (s - min_s) / span
            }
        };

        let mut out: Vec<(BallId, f64)> = candidates
            .into_iter()
            .map(|(id, cos)| match bm25.get(&id) {
                Some(&s) => (id, combined_calibrated(cos, rel(s), cfg.beta, cfg.bias)),
                None => (id, cos),
            })
            .collect();
        out.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        tracing::debug!(
            min_bm25 = min_s,
            max_bm25 = max_s,
            top1 = ?out.first().map(|(id, s)| (id.0, *s)),
            "BM25 重排完成"
        );
        out
    }

    /// 余弦 ≥ `threshold` 就丢弃。复杂度 O(已选数 × 候选数)，候选已由检索截断。
    async fn dedupe_starts(
        &self,
        candidates: Vec<(BallId, f64)>,
        storage: &dyn StorageBackend,
    ) -> Result<Vec<(BallId, f64)>, FlowError> {
        let threshold = self
            .config
            .start_dedupe_threshold;
        if threshold <= 0.0 || candidates.len() < 2 {
            return Ok(candidates);
        }

        // 一次性取出候选向量，避免逐条查库
        let ids: Vec<BallId> = candidates
            .iter()
            .map(|(id, _)| *id)
            .collect();
        let vectors: Vec<(BallId, Vec<f32>)> = storage
            .get_balls(&ids)
            .await?
            .into_iter()
            .map(|b| (b.id, b.embedding))
            .collect();

        let mut selected: Vec<(BallId, f64)> = Vec::with_capacity(candidates.len());
        let mut selected_vecs: Vec<Vec<f32>> = Vec::with_capacity(candidates.len());
        let mut dropped = 0usize;

        for (id, sim) in candidates {
            let Some((_, vec)) = vectors
                .iter()
                .find(|(vid, _)| *vid == id)
            else {
                // 向量取不到（球刚被删）就保留，不在这一步做一致性判断
                selected.push((id, sim));
                continue;
            };
            let too_similar = selected_vecs
                .iter()
                .any(|kept| dayu_domain::math::cosine_similarity(vec, kept).is_some_and(|c| c as f64 >= threshold));
            if too_similar {
                dropped += 1;
                continue;
            }
            selected.push((id, sim));
            selected_vecs.push(vec.clone());
        }

        if dropped > 0 {
            tracing::debug!(dropped, kept = selected.len(), threshold, "起始球同义去重");
        }

        Ok(selected)
    }

    /// 把可分配水量分到各条出边。
    ///
    /// `Weighted`：按 `1 + w` 加权——粗管多分、细管少分但**保底非零**。
    /// 若按 `w` 直接分，`w = 0` 的管道分到 0，等于用分配规则把路封死，
    /// 与“阻力不是开关、强线索可突破”直接冲突。
    /// `Equal`：平均分，仅用于对照实验。
    fn split_water(&self, water_available: f64, neighbors: &[(BallId, &Pipe)]) -> Vec<f64> {
        let n = neighbors.len();
        if n == 0 {
            return Vec::new();
        }
        match self.config.split_mode {
            SplitMode::Equal => vec![water_available / n as f64; n],
            SplitMode::Weighted => {
                // 按**有效粗细**（含时间衰减）加权：久未流动的粗管会逐渐变细
                let now = self.clock.now();
                let weights: Vec<f64> = neighbors
                    .iter()
                    .map(|(_, p)| 1.0 + p.effective_thickness(now))
                    .collect();
                let total: f64 = weights.iter().sum();
                weights
                    .iter()
                    .map(|w| water_available * w / total)
                    .collect()
            }
        }
    }

    /// 注水 + BFS 传播（修正后：先扣损、再判断阻力）
    ///
    /// 补充资格只看 `cos(原始查询, 本球)`：球与当前问题相关才释放水。
    /// 不再引入“水源球”——路径上的球本来就由管道语义相连，
    /// 再用起点球做几何平均会双重限制、且让“离起点远”变成“不相关”。
    fn propagate(&self, sub: &SubGraph, seeds: &[(BallId, f64)], queries: &[&[f32]]) -> (Vec<LitBall>, Vec<PipeId>) {
        let ball_map: HashMap<BallId, &Ball> = sub
            .balls
            .iter()
            .map(|b| (b.id, b))
            .collect();

        // 本次流动的统一时间基准：衰减、分配、阻力共用同一时刻，避免中途漂移
        let now = self.clock.now();
        // 相关性：取该球与**任一输入源**的最大余弦——与任何一个输入相关都算相关。
        // 维度不匹配（切模型）的源被跳过；全部不匹配时视为 0 → 不补充。
        let relatedness = |ball: &Ball| -> f64 {
            queries
                .iter()
                .filter_map(|q| dayu_domain::math::cosine_similarity(q, &ball.embedding))
                .map(|c| f64::from(c.max(0.0)))
                .fold(0.0, f64::max)
        };

        // 构建邻接表
        let mut adjacency: HashMap<BallId, Vec<(BallId, &Pipe)>> = HashMap::new();
        for pipe in &sub.pipes {
            adjacency
                .entry(pipe.a)
                .or_default()
                .push((pipe.b, pipe));
            adjacency
                .entry(pipe.b)
                .or_default()
                .push((pipe.a, pipe));
        }

        let mut lit_balls: Vec<LitBall> = Vec::new();
        let mut blocked_pipes: Vec<PipeId> = Vec::new();
        let mut visited: HashMap<BallId, usize> = HashMap::new();
        // (当前球, 水量, 深度, 水流源头球)
        let mut queue: VecDeque<(BallId, f64, usize, Option<PipeId>)> = VecDeque::new();

        // 初始注水：水量已由 `flow_multi` 按“总预算 × 源份额 × 球余弦”算好，
        // 这里只负责入队。预算如何分配、多源如何放大与封顶，全部在上层，
        // 传播阶段只做“给多少水、能流多远”。
        for &(start_id, water) in seeds {
            if !ball_map.contains_key(&start_id) {
                continue;
            }
            queue.push_back((start_id, water, 0, None));
        }

        // BFS
        while let Some((current_id, water, depth, via_pipe)) = queue.pop_front() {
            if depth > self.config.max_flow_depth {
                continue;
            }
            if lit_balls.len() >= self.config.max_lit_ball_count {
                break;
            }

            // 一个球只点亮一次。第二次到达时水已经分好、无法回收，只能全损
            // （docs/01 条目 54「第二次到达只损失」）。
            // 多源之间的水量合并在 `build_seeds` 阶段已经做完（受 merge_cap 约束），
            // 这里不能再累加：否则单源菱形图里被两条路径到达的球会凭空多拿 50% 水，
            // 而它只是一次「多跳联想」，不该因此比直连的球更强。
            if visited.contains_key(&current_id) {
                continue;
            }
            visited.insert(current_id, depth);

            let ball = match ball_map.get(&current_id) {
                Some(b) => b,
                None => continue,
            };

            // 条目 22/34：归档球休眠——深度 0（强线索直接命中）仍可被点亮并唤醒，
            // 但作为**中间节点**不参与扩散，否则「休眠」形同虚设。
            // `Contested` 不受限：它只是有争议，仍然参与联想。
            if depth > 0 && !matches!(ball.status, BallStatus::Active | BallStatus::Contested) {
                continue;
            }

            // 补充：只有与「当前输入」相关的球才释放水量（docs/03 §4.3）
            // 大小已含时间衰减，不再额外乘新鲜度
            let rel = relatedness(ball);
            let theta = self.config.supplement_threshold;
            let supplement = if rel > theta {
                // 两段式：阈值以上按超出比例释放（θ 处为 0、rel=1 处满额）。
                // 线性乘积会把 0.31 的勉强相关球也放大成可观补充，
                // 违背“补充是强相关才有的额外推力”这个语义。
                let headroom = ((rel - theta) / (1.0 - theta).max(1e-9)).clamp(0.0, 1.0);
                ball.size_effective(
                    now,
                    self.config
                        .ball_stability_decay_days,
                ) * headroom
                    * self.config.supplement_ratio
            } else {
                0.0
            };

            lit_balls.push(LitBall {
                ball_id: current_id,
                water,
                supplement,
                depth,
                via_pipe,
            });

            if depth < self.config.max_flow_depth
                && let Some(neighbors) = adjacency.get(&current_id)
            {
                // 只向**未访问**的出边分配水量：已点亮的球不再分水（水不会逆流回刚来的地方）。
                // 否则中间球每条来路会分走一半水量，每经过一个中间球水量就腾空一半。
                let pending: Vec<(BallId, &Pipe)> = neighbors
                    .iter()
                    .filter(|(nb, _)| !visited.contains_key(nb))
                    .copied()
                    .collect();

                // 分配守恒：补充先计入可分配总量（分配阶段不产生、不消灭水），
                // 再按 split_mode 分到各条待访出边；每条管道用自己那份独立判断。
                let water_available = (water + supplement).min(water * self.config.max_supplement_ratio);
                let shares = self.split_water(water_available, &pending);

                for (&(neighbor_id, pipe), &share) in pending.iter().zip(&shares) {
                    let w_eff = pipe.effective_thickness(now);

                    // 1. 先算损失（不管是否通过，损失都发生）
                    let loss = self
                        .loss_model
                        .loss(w_eff, &self.config);
                    let water_after_loss = share * (1.0 - loss.get());

                    // 记录指标：按管道粗细的损失率
                    if let Some(ref m) = self.metrics {
                        m.record_histogram(
                            METRIC_FLOW_LOSS_BY_PIPE_WEIGHT,
                            loss.get(),
                            &[("w_eff_bucket", &format!("{:.1}", (w_eff * 10.0).floor() / 10.0))],
                        );
                        m.record_histogram(
                            METRIC_FLOW_SUPPLEMENT_BY_PIPE_WEIGHT,
                            supplement,
                            &[("w_eff_bucket", &format!("{:.1}", (w_eff * 10.0).floor() / 10.0))],
                        );
                    }

                    // 2. 再判断阻力
                    //    被挡过的管道门槛会降低（最多降 50%）——“试多了，路就通了”。
                    //    这是与“强线索一次给足水”互补的另一条路：不靠水量，靠次数。
                    let blocked = pipe.blocked_effective(now, self.config.blocked_decay);
                    let resistance = (1.0 / (1.0 + w_eff))
                        * (1.0 - self.config.blocked_discount * blocked.min(self.config.blocked_cap));

                    if water_after_loss > resistance && water_after_loss >= self.config.min_water_threshold {
                        queue.push_back((neighbor_id, water_after_loss, depth + 1, Some(pipe.id)));
                    } else {
                        // 不通过：这份水损失掉，不回收给其他出边（“想不起来就是白费力气”）
                        blocked_pipes.push(pipe.id);
                    }
                }
            }
        }

        // 记录流动结果指标
        if let Some(ref m) = self.metrics {
            m.record_counter(METRIC_FLOW_TRIGGER_RATE, 1, &[("status", "success")]);
            m.record_gauge(METRIC_LIT_BALL_COUNT, lit_balls.len() as f64, &[]);
            m.record_gauge(METRIC_BLOCKED_PIPE_COUNT, blocked_pipes.len() as f64, &[]);
            m.record_gauge(
                METRIC_FLOW_DEPTH_REACHED,
                lit_balls.iter().map(|l| l.depth).max().unwrap_or(0) as f64,
                &[],
            );
        }

        (lit_balls, blocked_pipes)
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settle::SettleEngine;
    use dayu_storage::testing::{seed, temp_store};
    use dayu_testkit::*;

    /// 本模块绝大多数测试验证的是注水分配 / 损失 / 衰减 / 阻力，
    /// 不希望被“高余弦 → 水量 ×3”的强线索逻辑干扰，
    /// 因此默认关闭强线索（余弦上限为 1，阈值 1.1 等价于关闭）。
    /// 强线索本身由 `strong_cue_multiplies_total_water` 专门验证。
    fn sample_config() -> std::sync::Arc<Config> {
        let mut c = (*dayu_testkit::sample_config()).clone();
        c.strong_cue_threshold = 1.1;
        std::sync::Arc::new(c)
    }

    /// 用指定水量倍数构造引擎
    ///
    /// 条目 1.1：W₀ 是固定预算，不再接受调用方传入的显著度系数。
    /// 旧测试用 `flow(..., N)` 放大水量，现改为直接放大配置里的预算。
    fn engine_with_water(mult: f64) -> FlowEngine {
        let mut c = (*sample_config()).clone();
        c.total_water_budget *= mult;
        FlowEngine::new(std::sync::Arc::new(c))
    }

    #[tokio::test]
    async fn flow_engine_chain_propagation() {
        let store = temp_store();
        let (balls, pipes) = build_chain_graph(5);
        seed(&store, balls, pipes).await;

        let config = sample_config();
        let engine = FlowEngine::new(config);

        let query = vec![0.5; 512];
        let lit = engine
            .flow(&store, &query)
            .await
            .unwrap();

        assert!(!lit.is_empty());
        // 至少有一个深度0的起始球（不指定具体哪个，因为相似度排序可能不确定）
        assert!(lit.iter().any(|l| l.depth == 0), "should have at least one depth-0 start ball");
    }

    /// 回归：生产默认参数下水必须能走过第一跳。
    ///
    /// 2026-11-12 发现过一次事故：`total_water_budget = 1.0` 配
    /// `link_weight = 0.5` 时，单球水量 `1.0/3 × (1-0.6) = 0.13` 远低于
    /// 阻力 `1/1.5 = 0.667`，联想机制完全失效却没有任何测试报警——
    /// 因为所有引擎测试都用 `sample_config()`（budget=1.0）配粗管道。
    ///
    /// 这条测试钉住的是**默认配置本身**：`Config::default()` 的水量
    /// 配 `dayu-mem-serve` 的默认管道粗细（0.8），必须至少点亮一跳。
    /// 以后谁调小 budget 或 link_weight，这里会立刻红。
    #[tokio::test]
    async fn default_config_water_reaches_second_hop() {
        let store = temp_store();
        let balls = dayu_testkit::sample_balls(5);
        // dayu-mem-serve 的 --link-weight 默认值
        let pipes = dayu_testkit::sample_chain_pipes(5, 0.8);
        seed(&store, balls, pipes).await;

        let engine = FlowEngine::new(std::sync::Arc::new(Config::default()));
        let query = vec![0.5; 512];
        let lit = engine
            .flow(&store, &query)
            .await
            .unwrap();

        let max_depth = lit
            .iter()
            .map(|l| l.depth)
            .max()
            .unwrap_or(0);
        assert!(max_depth >= 1, "默认参数下水过不了第一跳，联想机制失效（lit={}，max_depth={max_depth}）", lit.len());
    }

    #[tokio::test]
    async fn flow_engine_empty_store_returns_error() {
        let store = temp_store();
        let config = sample_config();
        let engine = FlowEngine::new(config);

        let result = engine
            .flow(&store, &vec![0.5; 512])
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn flow_engine_respects_max_depth() {
        let store = temp_store();
        let (balls, pipes) = build_chain_graph(10);
        seed(&store, balls, pipes).await;

        let config = Config {
            max_flow_depth: 2,
            ..Config::default()
        };
        let engine = FlowEngine::new(Arc::new(config));

        let query = vec![0.5; 512];
        let lit = engine
            .flow(&store, &query)
            .await
            .unwrap();

        for l in lit.iter() {
            assert!(l.depth <= 2, "depth {} exceeds max", l.depth);
        }
    }

    #[tokio::test]
    async fn flow_engine_water_decays_with_depth() {
        // 单一起始球的粗管链：验证水量随深度单调递减。
        //
        // 注：这里用 significance = 1.0 而非更大值——排除回边后传播能力已恢复正常，
        // 参数回到语义量“这个片段有多显著”，不再需要放大来补偿分配浪费。
        // 预期值是按 `(1 + w)` 分配 + 先扣损后判阻力手工算出的，不是从实现反填。
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        let mut balls = vec![sample_ball(0, 1.0, query.clone())];
        for i in 1..5 {
            // 正交向量：不会被选为起始球，relatedness = 0 → 无补充，纯靠初始水量
            balls.push(sample_ball(i, 1.0, vec![0.0, 1.0, 0.0, 0.0]));
        }
        let pipes: Vec<_> = (0..4)
            .map(|i| sample_pipe(i, i, i + 1, 0.9))
            .collect();
        seed(&store, balls, pipes).await;

        let engine = FlowEngine::new(sample_config());
        let lit = engine
            .flow(&store, &query)
            .await
            .unwrap();

        // 逐跳：1.2 → 0.941 → 0.738 → 0.578（下一跳 0.453 < resistance 0.526，停）
        let depths: Vec<usize> = lit
            .iter()
            .map(|l| l.depth)
            .collect();
        assert_eq!(depths, vec![0, 1, 2, 3], "应点亮 depth 0..3，实际 {depths:?}");

        let waters: Vec<f64> = lit
            .iter()
            .map(|l| l.water)
            .collect();
        for pair in waters.windows(2) {
            assert!(pair[1] < pair[0], "水量应随深度递减: {waters:?}");
        }
        assert!((waters[0] - 1.0).abs() < 1e-9, "起始球到水量应为基础注水量: {waters:?}");
        // 下一跳水量证明补充已计入可分配总量：1.0 + 0.2 后再扣损
        assert!((waters[1] - 1.2 * 0.784).abs() < 1e-9, "第二跳应为 (1.0 + 补充 0.2) × 0.784，实际 {}", waters[1]);
    }

    #[tokio::test]
    async fn flow_engine_loss_reduces_water() {
        // 用正交 one-hot 向量构造链：仅 ball_0 命中起始阈值，其余靠传播到达
        // （uniform 向量彼此 cos=1，会让所有球都成为起始球，掩盖传播行为）
        let onehot = |i: usize| {
            let mut v = vec![0.0f32; 512];
            v[i] = 1.0;
            v
        };

        let store = temp_store();
        let balls =
            vec![sample_ball(0, 1.0, onehot(0)), sample_ball(1, 1.0, onehot(1)), sample_ball(2, 1.0, onehot(2))];
        let pipes = vec![sample_pipe(1, 0, 1, 0.5), sample_pipe(2, 1, 2, 0.5)];
        seed(&store, balls, pipes).await;

        let config = sample_config();
        let expected_base = config.total_water_budget * 1.0;
        let engine = FlowEngine::new(config);

        let lit = engine
            .flow(&store, &onehot(0))
            .await
            .unwrap();

        // 验证流动发生：至少有两个不同深度的点亮球
        let depths: Vec<usize> = lit
            .iter()
            .map(|l| l.depth)
            .collect();
        let max_depth = depths
            .iter()
            .max()
            .copied()
            .unwrap_or(0);
        assert!(max_depth > 0, "flow should reach depth > 0, got max_depth={}", max_depth);

        // 验证损失发生：深度0的水量应为基础水量
        let d0: Vec<_> = lit
            .iter()
            .filter(|l| l.depth == 0)
            .collect();
        assert!(!d0.is_empty(), "should have depth-0 balls");
        assert!(
            (d0[0].water - expected_base).abs() < 1e-9,
            "depth-0 water should be base_water={}, got {}",
            expected_base,
            d0[0].water
        );
    }

    #[tokio::test]
    async fn constant_loss_model_flow() {
        let store = temp_store();
        let (balls, pipes) = build_chain_graph(3);
        seed(&store, balls, pipes).await;

        let config = sample_config();
        let loss_model = Arc::new(crate::loss::ConstantLossModel);
        let engine = FlowEngine::with_loss_model(config, loss_model);

        let query = vec![0.5; 512];
        let lit = engine
            .flow(&store, &query)
            .await
            .unwrap();
        assert!(!lit.is_empty(), "constant loss model should still propagate");
    }

    #[tokio::test]
    async fn flow_engine_records_metrics() {
        let store = temp_store();
        let (balls, pipes) = build_chain_graph(5);
        seed(&store, balls, pipes).await;

        let config = sample_config();
        let recorder = Arc::new(dayu_observability::MockMetricsRecorder::new());
        let engine = FlowEngine::new(config).with_metrics(recorder.clone());

        let query = vec![0.5; 512];
        let _lit = engine
            .flow(&store, &query)
            .await
            .unwrap();

        // 断言至少记录了 3 种不同指标
        let distinct = recorder.distinct_metric_count();
        assert!(distinct >= 3, "should record at least 3 distinct metrics, got {}", distinct);

        // 断言 flow_trigger_rate 被记录
        let triggers = recorder.filter_by_name(dayu_observability::METRIC_FLOW_TRIGGER_RATE);
        assert!(!triggers.is_empty(), "flow_trigger_rate should be recorded");

        // 断言 flow_loss_by_pipe_weight 被记录
        let losses = recorder.filter_by_name(dayu_observability::METRIC_FLOW_LOSS_BY_PIPE_WEIGHT);
        assert!(!losses.is_empty(), "flow_loss_by_pipe_weight should be recorded");

        // 断言 lit_ball_count 被记录
        let counts = recorder.filter_by_name(dayu_observability::METRIC_LIT_BALL_COUNT);
        assert!(!counts.is_empty(), "lit_ball_count should be recorded");
    }

    #[tokio::test]
    async fn flow_engine_respects_max_lit_balls() {
        // 安全阀：球数超限时必须截断，否则大图会爆内存
        let store = temp_store();
        let (balls, pipes) = build_chain_graph(20);
        seed(&store, balls, pipes).await;

        let config = Config {
            max_lit_ball_count: 2,
            ..Config::default()
        };
        let engine = FlowEngine::new(Arc::new(config));

        let lit = engine
            .flow(&store, &vec![0.5; 512])
            .await
            .unwrap();

        assert!(!lit.is_empty(), "至少应点亮一个球");
        assert!(lit.len() <= 2, "max_lit_ball_count=2 应截断，实际点亮 {}", lit.len());
    }

    /// 补充相关性 = sqrt(cos(水源球, 本球) × cos(query, 本球))
    /// 与水源正交的球即便被水流到达，也不释放补充
    #[tokio::test]
    async fn supplement_is_zero_when_ball_orthogonal_to_origin() {
        let store = temp_store();
        let mut a = vec![0.0f32; 512];
        a[0] = 1.0;
        let mut b = vec![0.0f32; 512];
        b[1] = 1.0;

        seed(&store, vec![sample_ball(0, 1.0, a.clone()), sample_ball(1, 1.0, b)], vec![sample_pipe(1, 0, 1, 0.9)])
            .await;

        // 只让 A 当起始球，保证 B 是被水流带到的
        let config = Config {
            start_top_n: 1,
            ..Config::default()
        };
        let engine = FlowEngine::new(Arc::new(config));

        let lit = engine
            .flow(&store, &a)
            .await
            .unwrap();

        let b_lit = lit
            .iter()
            .find(|l| l.ball_id == BallId(1))
            .expect("水流应到达 B（阻力允许）");
        assert_eq!(b_lit.supplement, 0.0, "与水源正交的球不应释放补充");
    }

    #[tokio::test]
    async fn supplement_positive_when_ball_aligned_with_origin() {
        let store = temp_store();
        let mut a = vec![0.0f32; 512];
        a[0] = 1.0;
        let mut b = vec![0.0f32; 512];
        b[0] = 0.9;
        b[1] = 0.1;

        seed(&store, vec![sample_ball(0, 1.0, a.clone()), sample_ball(1, 1.0, b)], vec![sample_pipe(1, 0, 1, 0.9)])
            .await;

        let config = Config {
            start_top_n: 1,
            ..Config::default()
        };
        let engine = FlowEngine::new(Arc::new(config));

        let lit = engine
            .flow(&store, &a)
            .await
            .unwrap();
        let b_lit = lit
            .iter()
            .find(|l| l.ball_id == BallId(1))
            .expect("水流应到达 B");

        assert!(b_lit.supplement > 0.0, "与水源同向的球应释放补充，实际 {}", b_lit.supplement);
    }

    #[tokio::test]
    async fn flow_engine_handles_self_loop_and_isolated_ball() {
        // 图结构异常：自环不应导致死循环；孤立球（无管道）不应导致错误
        let store = temp_store();
        let balls = sample_balls(4);
        let pipes = vec![
            sample_pipe(1, 0, 1, 0.5),
            sample_pipe(2, 1, 1, 0.9), // 自环
            sample_pipe(3, 1, 2, 0.5),
        ];
        seed(&store, balls, pipes).await;

        let engine = FlowEngine::new(sample_config());

        let lit = tokio::time::timeout(std::time::Duration::from_secs(5), engine.flow(&store, &vec![0.5; 512]))
            .await
            .expect("自环图导致流动超时（疑似死循环）")
            .expect("自环/孤立球不应导致流动失败");

        assert!(!lit.is_empty());

        // 同一球不应被重复点亮
        let total = lit.len();
        let unique: std::collections::HashSet<_> = lit
            .iter()
            .map(|l| l.ball_id)
            .collect();
        assert_eq!(unique.len(), total, "同一球被重复点亮: {lit:?}");
    }

    // ============================================================
    // 第二层：理念断言
    // ============================================================

    /// “阻力不是开关”：同一条极细管道，常规水量过不去，强线索放大后能过。
    ///
    /// 如果这条测试失败（强线索也过不去），说明分配/阻力规则把路封死了，
    /// 比数值错误更严重——它直接证伪“疏而不堵”。
    #[tokio::test]
    async fn thin_pipe_is_resistance_not_switch() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        let near = sample_ball(0, 1.0, query.clone());
        // 正交向量：不会被选为起始球，relatedness = 0 → 无补充
        let far = sample_ball(1, 1.0, vec![0.0, 1.0, 0.0, 0.0]);
        seed(&store, vec![near, far], vec![sample_pipe(0, 0, 1, 0.02)]).await;

        let engine = FlowEngine::new(sample_config());

        // w=0.02 → resistance≈0.980，loss≈0.357；water=1.0 → 0.643 < 0.980 挡住
        let weak = engine
            .flow(&store, &query)
            .await
            .unwrap();
        assert_eq!(weak.len(), 1, "常规水量应被细管挡住，只点亮起始球");

        // 水量放大 3 倍 → 1.930 > 0.980 通过
        let strong = engine_with_water(3.0)
            .flow(&store, &query)
            .await
            .unwrap();
        assert!(
            strong
                .iter()
                .any(|l| l.ball_id == BallId(1)),
            "强线索必须能突破同一条细管：阻力不是开关"
        );
    }

    /// “流动只点亮、结算才强化”：流动前后存储字节不变，结算后才变。
    #[tokio::test]
    async fn flow_only_lights_settle_reinforces() {
        let store = temp_store();
        let (balls, pipes) = build_chain_graph(4);
        seed(&store, balls, pipes).await;
        let query = vec![1.0; 512];
        let cfg = sample_config();
        let engine = FlowEngine::new(cfg.clone());

        let sub_before = store
            .load_subgraph(&[BallId(0)], 5)
            .await
            .unwrap();
        let sizes_before = sorted_sizes(&sub_before);
        let weights_before = sorted_weights(&sub_before);

        let lit = engine
            .flow(&store, &query)
            .await
            .unwrap();

        let sub_after = store
            .load_subgraph(&[BallId(0)], 5)
            .await
            .unwrap();
        let sizes_after = sorted_sizes(&sub_after);
        let weights_after = sorted_weights(&sub_after);

        assert_eq!(sizes_before, sizes_after, "流动阶段不得写球大小");
        assert_eq!(weights_before, weights_after, "流动阶段不得写管道粗细");

        let settle = SettleEngine::new(cfg);
        settle
            .settle(&store, &lit, &sub_after, &[query.as_slice()], &[], None)
            .await
            .unwrap();

        let sub_settled = store
            .load_subgraph(&[BallId(0)], 5)
            .await
            .unwrap();
        let sizes_settled = sorted_sizes(&sub_settled);
        assert_ne!(sizes_before, sizes_settled, "结算后球大小必须变化");
    }

    /// 按 id 排序后取 (id, 值)，避免依赖子图加载顺序
    fn sorted_sizes(sub: &SubGraph) -> Vec<(u64, f64)> {
        let mut v: Vec<(u64, f64)> = sub
            .balls
            .iter()
            .map(|b| (b.id.0, b.ball_stored_size))
            .collect();
        v.sort_by_key(|(id, _)| *id);
        v
    }

    fn sorted_weights(sub: &SubGraph) -> Vec<(u64, f64)> {
        let mut v: Vec<(u64, f64)> = sub
            .pipes
            .iter()
            .map(|p| (p.id.0, p.pipe_base_thickness))
            .collect();
        v.sort_by_key(|(id, _)| *id);
        v
    }

    // ============================================================
    // 第四层：对照实验
    // ============================================================

    /// 赌注四：管道决定损耗必须产生行为差异。
    ///
    /// 若两种模型点亮集合完全相同，说明“管道决定损耗”在当前参数下没有实际效果
    /// ——它可能被其他机制掩盖了，这个修正是装饰。
    #[tokio::test]
    async fn pipe_weight_loss_changes_lit_set_vs_constant() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        // 星型：ball0 是唯一起始球，两条出边一细一极细
        // 分配后细管拿到约 1.36 的水——恰好落在“Constant 能过、PipeWeight 过不了”的区间
        let balls = vec![
            sample_ball(0, 1.0, query.clone()),
            sample_ball(1, 1.0, vec![0.0, 1.0, 0.0, 0.0]),
            sample_ball(2, 1.0, vec![0.0, 0.0, 1.0, 0.0]),
        ];
        let pipes = vec![sample_pipe(0, 0, 1, 0.02), sample_pipe(1, 0, 2, 0.001)];
        seed(&store, balls, pipes).await;

        let mut cfg = (*sample_config()).clone();
        cfg.total_water_budget *= 2.5;
        let cfg = std::sync::Arc::new(cfg);
        let by_pipe = FlowEngine::new(cfg.clone());
        let by_constant = FlowEngine::with_loss_model(cfg.clone(), Arc::new(crate::loss::ConstantLossModel));

        let lit_pipe = by_pipe
            .flow(&store, &query)
            .await
            .unwrap();
        let lit_const = by_constant
            .flow(&store, &query)
            .await
            .unwrap();

        let ids = |l: &[LitBall]| {
            l.iter()
                .map(|x| x.ball_id.0)
                .collect::<Vec<_>>()
        };
        assert_ne!(ids(&lit_pipe), ids(&lit_const), "两种损失模型的点亮集合必须不同，否则“管道决定损耗”是装饰");
        assert!(lit_pipe.len() < lit_const.len(), "细管下 PipeWeight 损耗应大于 Constant，扩散应更短");
    }

    // ============================================================
    // 起始球注水分配
    // ============================================================

    /// 注水守恒：总注水量 W₀ 固定，按余弦占比分到各起始球（docs/03 §5.2）。
    ///
    /// 若每个起始球各拿一份 W₀，命中 k 个球的输入就自动获得 k 倍水量——
    /// 等于让“多义输入”凭空获得更强扩散力，这不是设计意图。
    #[tokio::test]
    async fn starting_water_is_split_by_cosine_across_starts() {
        let store = temp_store();
        let query = vec![1.0, 0.0];
        // 三个孤立球，与 query 余弦分别为 1.0 / 0.8 / 0.6
        let balls = vec![
            sample_ball(0, 1.0, vec![1.0, 0.0]),
            sample_ball(1, 1.0, vec![0.8, 0.6]),
            sample_ball(2, 1.0, vec![0.6, 0.8]),
        ];
        seed(&store, balls, vec![]).await;

        let mut config = (*sample_config()).clone();
        config.start_ball_relative_threshold = 0.0; // 本测试只验注水分配，放开相对阈值
        config.start_dedupe_threshold = 0.0; // 三个球在 2 维空间里互相近似，本测试不验去重
        let total_water = config.total_water_budget;
        let engine = FlowEngine::new(std::sync::Arc::new(config));
        let lit = engine
            .flow(&store, &query)
            .await
            .unwrap();
        assert_eq!(lit.len(), 3, "三个孤立球都应被点亮: {lit:?}");
        let sum: f64 = lit
            .iter()
            .map(|l| l.water)
            .sum();
        assert!((sum - total_water).abs() < 1e-6, "总注水量应恒为 W₀={total_water}，实得 {sum}");

        let water_of = |id: BallId| {
            lit.iter()
                .find(|l| l.ball_id == id)
                .unwrap()
                .water
        };
        let cos_sum = 1.0 + 0.8 + 0.6;
        for (id, sim) in [(0u64, 1.0), (1, 0.8), (2, 0.6)] {
            let want = total_water * sim / cos_sum;
            let got = water_of(BallId(id));
            assert!((got - want).abs() < 1e-6, "球 {id}: got {got}, want {want}");
        }
    }

    /// 反证：命中多个起始球不等于拿到多份水——总注水量与起始球数量无关。
    #[tokio::test]
    async fn starting_water_total_is_independent_of_start_count() {
        async fn total_water_for(n: u64) -> f64 {
            let store = temp_store();
            let query = vec![1.0, 0.0];
            let balls: Vec<_> = (0..n)
                .map(|i| sample_ball(i, 1.0, vec![1.0, 0.1 * i as f32]))
                .collect();
            seed(&store, balls, vec![]).await;
            let engine = FlowEngine::new(sample_config());
            engine
                .flow(&store, &query)
                .await
                .unwrap()
                .iter()
                .map(|l| l.water)
                .sum()
        }

        for n in 1..=3 {
            let sum = total_water_for(n).await;
            assert!((sum - 1.0).abs() < 1e-6, "起始球 {n} 个时总注水量 {sum}，应为 1.0");
        }
    }

    // ============================================================
    // 多出边水量分配
    // ============================================================

    fn test_pipes(weights: &[f64]) -> Vec<Pipe> {
        weights
            .iter()
            .enumerate()
            .map(|(i, &w)| sample_pipe(i as u64, 0, i as u64 + 1, w))
            .collect()
    }

    /// 原则一：分配守恒——各出边分到的水量之和等于可分配总量
    #[test]
    fn split_water_is_conservative() {
        let engine = FlowEngine::new(sample_config());
        let pipes = test_pipes(&[0.9, 0.5, 0.1, 0.001]);
        let refs: Vec<(BallId, &Pipe)> = pipes
            .iter()
            .map(|p| (p.b, p))
            .collect();

        let shares = engine.split_water(1.5, &refs);
        let sum: f64 = shares.iter().sum();

        assert_eq!(shares.len(), 4);
        assert!((sum - 1.5).abs() < 1e-9, "分配不守恒: sum={sum}");
        assert!(shares.iter().all(|s| *s >= 0.0), "出现负水量: {shares:?}");
    }

    /// 原则二：加权比例等于 `1 + w` 的比例，不是 `w` 的比例
    #[test]
    fn split_water_uses_one_plus_weight() {
        let engine = FlowEngine::new(sample_config());
        let pipes = test_pipes(&[0.9, 0.5, 0.1]);
        let refs: Vec<(BallId, &Pipe)> = pipes
            .iter()
            .map(|p| (p.b, p))
            .collect();

        let shares = engine.split_water(4.4, &refs);

        // 权重 1.9 : 1.5 : 1.1，总和 4.5 → 4.4 总量下的精确份额
        let expected = [4.4 * 1.9 / 4.5, 4.4 * 1.5 / 4.5, 4.4 * 1.1 / 4.5];
        for (got, want) in shares.iter().zip(expected) {
            assert!((got - want).abs() < 1e-9, "got {got}, want {want}");
        }

        // 反证：既不是按 w 分，也不是平均分
        let by_w = [4.4 * 0.9 / 1.5, 4.4 * 0.5 / 1.5, 4.4 * 0.1 / 1.5];
        assert!((shares[0] - by_w[0]).abs() > 1e-3, "退化成按 w 分配");
        assert!((shares[0] - shares[2]).abs() > 1e-3, "退化成平均分配");
    }

    /// 原则三：细管保底非零——`w = 0` 的管道仍分到正水量
    #[test]
    fn split_water_gives_zero_weight_pipe_nonzero_share() {
        let engine = FlowEngine::new(sample_config());
        let pipes = test_pipes(&[0.9, 0.0]);
        let refs: Vec<(BallId, &Pipe)> = pipes
            .iter()
            .map(|p| (p.b, p))
            .collect();

        let shares = engine.split_water(2.0, &refs);

        assert!(shares[1] > 0.0, "w=0 的管道分到了零水，等于把路封死: {shares:?}");
        assert!(shares[0] > shares[1], "粗管应分到更多水: {shares:?}");
    }

    /// 原则六：`equal` 模式平均分配
    #[test]
    fn split_water_equal_mode_divides_evenly() {
        let mut config = (*sample_config()).clone();
        config.split_mode = SplitMode::Equal;
        let engine = FlowEngine::new(Arc::new(config));

        let pipes = test_pipes(&[0.9, 0.1, 0.001]);
        let refs: Vec<(BallId, &Pipe)> = pipes
            .iter()
            .map(|p| (p.b, p))
            .collect();

        let shares = engine.split_water(3.0, &refs);
        assert_eq!(shares, vec![1.0, 1.0, 1.0]);
    }

    /// 原则四：先分配后判断，失败管道的水**不回收**给成功管道。
    ///
    /// 三条出边：粗管、中管能过，细管过不去。
    /// 若实现是“失败后重新分配”，粗管拿到的水会大于分配时那份——本测试会失败。
    #[tokio::test]
    async fn failed_edges_do_not_return_water_to_successful_ones() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        let balls = vec![
            sample_ball(0, 1.0, query.clone()),
            sample_ball(1, 1.0, vec![0.0, 1.0, 0.0, 0.0]),
            sample_ball(2, 1.0, vec![0.0, 0.0, 1.0, 0.0]),
            sample_ball(3, 1.0, vec![0.0, 0.0, 0.0, 1.0]),
        ];
        let pipes = vec![sample_pipe(0, 0, 1, 0.9), sample_pipe(1, 0, 2, 0.5), sample_pipe(2, 0, 3, 0.02)];
        seed(&store, balls, pipes).await;

        let mut cfg = (*sample_config()).clone();
        cfg.total_water_budget *= 3.0;
        let engine = FlowEngine::new(std::sync::Arc::new(cfg));
        let lit = engine
            .flow(&store, &query)
            .await
            .unwrap();

        let ids: Vec<u64> = lit
            .iter()
            .map(|l| l.ball_id.0)
            .collect();
        assert!(ids.contains(&1), "粗管应通过: {ids:?}");
        assert!(ids.contains(&2), "中管应通过: {ids:?}");
        assert!(!ids.contains(&3), "细管应被挡住: {ids:?}");

        // 可分配总量 = water 3.0 + 起始球自身补充 0.2 = 3.2
        // 粗管份额 = 3.2 × 1.9/4.42，扣损 21.6% 后到达 ball1
        let expected = 3.2 * 1.9 / 4.42 * (1.0 - 0.216);
        let actual = lit
            .iter()
            .find(|l| l.ball_id == BallId(1))
            .unwrap()
            .water;
        assert!(
            (actual - expected).abs() < 1e-6,
            "粗管拿到的水量 {actual} 应等于分配份额扣损后的 {expected}——失败管道的水不得回流"
        );
    }

    /// 原则五：所有出边都过不去时，水全部耗尽，无任何下游被点亮
    #[tokio::test]
    async fn all_edges_blocked_lights_no_downstream() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        let balls = vec![
            sample_ball(0, 1.0, query.clone()),
            sample_ball(1, 1.0, vec![0.0, 1.0, 0.0, 0.0]),
            sample_ball(2, 1.0, vec![0.0, 0.0, 1.0, 0.0]),
        ];
        let pipes = vec![sample_pipe(0, 0, 1, 0.001), sample_pipe(1, 0, 2, 0.001)];
        seed(&store, balls, pipes).await;

        let lit = FlowEngine::new(sample_config())
            .flow(&store, &query)
            .await
            .unwrap();

        assert_eq!(lit.len(), 1, "全部出边被挡时只能点亮起始球: {lit:?}");
        assert_eq!(lit[0].ball_id, BallId(0));
    }

    /// 回边（指向已访问球）不参与分配：来路不消耗前进边的水量。
    ///
    /// 若实现把回边也算进分配，中间球的水量会被腰斩，每经过一个中间球损失一半——
    /// 5 球链在默认参数下将永远出不了第 1 跳。
    #[tokio::test]
    async fn visited_neighbor_does_not_consume_water() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        let balls = vec![
            sample_ball(0, 1.0, query.clone()),
            sample_ball(1, 1.0, vec![0.0, 1.0, 0.0, 0.0]),
            sample_ball(2, 1.0, vec![0.0, 0.0, 1.0, 0.0]),
        ];
        let pipes = vec![sample_pipe(0, 0, 1, 0.5), sample_pipe(1, 1, 2, 0.5)];
        seed(&store, balls, pipes).await;

        let lit = engine_with_water(3.0)
            .flow(&store, &query)
            .await
            .unwrap();

        // ball1 的出边：回边（ball0，已访问）+ 前进边（ball2）
        // 前进边拿全额：(3.0 + 0.2) × 0.72 × 0.72
        let expected = 3.2 * 0.72 * 0.72;
        let actual = lit
            .iter()
            .find(|l| l.ball_id == BallId(2))
            .expect("ball2 应被点亮")
            .water;

        assert!((actual - expected).abs() < 1e-6, "前进边水量 {actual} 应等于 {expected}——回边不得分走一半");
    }

    /// 死路：球的所有出边都已访问时，水全部损失，不得回流。
    ///
    /// 三角环 0—1—2—0：ball2 的两条出边（0 和 1）都已被访问，
    /// 它必须成为死路——不能因为“没路可走”就把水分回去或重复点亮。
    #[tokio::test]
    async fn ball_with_all_neighbors_visited_is_dead_end() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        let balls = vec![
            sample_ball(0, 1.0, query.clone()),
            sample_ball(1, 1.0, vec![0.0, 1.0, 0.0, 0.0]),
            sample_ball(2, 1.0, vec![0.0, 0.0, 1.0, 0.0]),
        ];
        let pipes = vec![sample_pipe(0, 0, 1, 1.0), sample_pipe(1, 1, 2, 1.0), sample_pipe(2, 2, 0, 1.0)];
        seed(&store, balls, pipes).await;

        let lit = engine_with_water(2.0)
            .flow(&store, &query)
            .await
            .unwrap();

        // 三个球各点亮一次，不因环路重复
        let ids: Vec<u64> = lit
            .iter()
            .map(|l| l.ball_id.0)
            .collect();
        assert_eq!(ids, vec![0, 1, 2], "环图应各点亮一次: {ids:?}");

        // 单源多路径汇聚：ball2 先由 ball0 直达，后由 ball1 经两跳到达。
        // 第二条到达时水已经分好、无法回收，只能全损（docs/01 条目 54）——
        // ball2 保持首次到达的水量。多源之间的合并在 build_seeds 阶段完成，
        // 传播阶段不累加，否则多跳联想会让球凭空变强。
        let w2 = lit
            .iter()
            .find(|l| l.ball_id == BallId(2))
            .unwrap()
            .water;
        assert!((w2 - 0.88).abs() < 1e-9, "ball2 水量 {w2} 应为首次到达值 0.88，不应因第二次到达而累加");
    }

    /// 原则三（端到端）：分配后细管分到的最少份额，在总水量足够大时仍能通过阻力。
    ///
    /// 这是“分配不封死细管”的理念测试——若细管永远过不去，
    /// “阻力不是开关、强线索可突破”就被分配规则架空了。
    #[tokio::test]
    async fn thinnest_edge_still_breakable_with_enough_water() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        let balls = vec![
            sample_ball(0, 1.0, query.clone()),
            sample_ball(1, 1.0, vec![0.0, 1.0, 0.0, 0.0]),
            sample_ball(2, 1.0, vec![0.0, 0.0, 1.0, 0.0]),
            sample_ball(3, 1.0, vec![0.0, 0.0, 0.0, 1.0]),
        ];
        let pipes = vec![
            sample_pipe(0, 0, 1, 0.9),
            sample_pipe(1, 0, 2, 0.5),
            sample_pipe(2, 0, 3, 0.001), // 几乎为零的管道，分配份额最小
        ];
        seed(&store, balls, pipes).await;

        // 中等水量：细管份额 1.18 → 扣损 0.757 < resistance 0.999，过不去
        let mid = engine_with_water(5.0)
            .flow(&store, &query)
            .await
            .unwrap();
        assert!(
            !mid.iter()
                .any(|l| l.ball_id == BallId(3)),
            "中等水量下最细管道应被挡住: {:?}",
            mid.iter()
                .map(|l| l.ball_id)
                .collect::<Vec<_>>()
        );

        // 强线索：细管份额 4.59 → 扣损 2.94 > 0.999，必须通过
        let strong = engine_with_water(20.0)
            .flow(&store, &query)
            .await
            .unwrap();
        assert!(
            strong
                .iter()
                .any(|l| l.ball_id == BallId(3)),
            "强线索下最细管道必须能突破，否则分配规则把路封死了"
        );
    }

    /// 原则六（端到端）：`Weighted` 与 `Equal` 必须产生不同的点亮集合。
    ///
    /// 若两者完全一致，说明分配模式在当前参数下不产生实质影响——
    /// 该结果允许存在，但必须被记录，不能默认“加了这个开关就等于有了效果”。
    #[tokio::test]
    async fn weighted_and_equal_split_produce_different_lit_sets() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        let balls = vec![
            sample_ball(0, 1.0, query.clone()),
            sample_ball(1, 1.0, vec![0.0, 1.0, 0.0, 0.0]),
            sample_ball(2, 1.0, vec![0.0, 0.0, 1.0, 0.0]),
            sample_ball(3, 1.0, vec![0.0, 0.0, 0.0, 1.0]),
        ];
        let pipes = vec![sample_pipe(0, 0, 1, 0.9), sample_pipe(1, 0, 2, 0.5), sample_pipe(2, 0, 3, 0.02)];
        seed(&store, balls, pipes).await;

        let mut weighted_cfg = (*sample_config()).clone();
        weighted_cfg.total_water_budget *= 5.0;
        let mut equal_cfg = (*sample_config()).clone();
        equal_cfg.total_water_budget *= 5.0;
        equal_cfg.split_mode = SplitMode::Equal;

        let weighted = FlowEngine::new(Arc::new(weighted_cfg))
            .flow(&store, &query)
            .await
            .unwrap();
        let equal = FlowEngine::new(Arc::new(equal_cfg))
            .flow(&store, &query)
            .await
            .unwrap();

        let ids = |l: &[LitBall]| {
            l.iter()
                .map(|x| x.ball_id.0)
                .collect::<Vec<_>>()
        };
        assert_ne!(ids(&weighted), ids(&equal), "两种分配模式的点亮集合必须不同，否则 split_mode 是装饰");
        // 平均分配下细管分到 1/3（1.73），加权下只分到 1.02/4.42（1.20）
        assert!(
            equal.len() > weighted.len(),
            "平均分配让细管分到更多水，应点亮更多球: weighted={:?} equal={:?}",
            ids(&weighted),
            ids(&equal)
        );
    }

    /// 第二层“补充条件”第三组：同一拓扑、同一相关性，只改球大小。
    ///
    /// 小球 → 补充 < 当跳损失 → 水量衰减；
    /// 大球 → 补充 > 当跳损失 → 水量增长。
    #[tokio::test]
    async fn supplement_beats_loss_only_for_large_ball() {
        async fn flow_with_size(size: f64) -> Vec<(u64, f64)> {
            let store = temp_store();
            let query = vec![1.0, 0.0, 0.0];
            // 球 0 cos=0.9、球 2 cos=0.8（高于补充阈值 0.45）、球 3 cos=0
            let balls = vec![
                sample_ball(0, 1.0, vec![0.9, 0.436, 0.0]),
                sample_ball(2, size, vec![0.8, 0.6, 0.0]),
                sample_ball(3, 1.0, vec![0.0, 0.0, 1.0]),
            ];
            let pipes = vec![sample_pipe(0, 0, 2, 0.5), sample_pipe(1, 2, 3, 0.5)];
            seed(&store, balls, pipes).await;

            // 只让球 0 成为起始球：球 2 够格补充但被 Top-1 挤掉，
            // 它的补充量大小直接决定水流能否继续到球 3
            let mut cfg = (*sample_config()).clone();
            cfg.start_top_n = 1;

            FlowEngine::new(Arc::new(cfg))
                .flow(&store, &query)
                .await
                .unwrap()
                .iter()
                .map(|l| (l.ball_id.0, l.water))
                .collect()
        }

        let small = flow_with_size(0.1).await;
        let large = flow_with_size(8.0).await;

        let w = |v: &[(u64, f64)], id: u64| {
            v.iter()
                .find(|(i, _)| *i == id)
                .map(|(_, w)| *w)
        };

        // 小球：补充 0.011 < 当跳损失 0.24，扣损后 0.63 跌破 resistance 0.667 → 流动停止
        assert!(w(&small, 3).is_none(), "小球补充不足以抵消损失，水流应停止在 ball2: {small:?}");
        assert!(w(&small, 2).unwrap() > w(&small, 3).unwrap_or(0.0), "小球场景 ball2 自身仍应被点亮: {small:?}");

        // 大球：补充 0.842 > 当跳损失 0.24，扣损后 1.23 > resistance → 继续扩散
        assert!(w(&large, 3).unwrap_or(-1.0) > w(&large, 2).unwrap_or(0.0), "大球补充超过损失，水量应增长: {large:?}");
    }

    /// 第三层：起始球选择的精确集合。
    ///
    /// 四个球与 query 的余弦分别为 0.9 / 0.7 / 0.5 / 0.2：
    /// 0.2 低于 start_ball_threshold(0.3) 必须被排除，
    /// 其余按 Top-3 全部入选。
    #[tokio::test]
    async fn start_ball_selection_matches_expected_set() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        let mk = |id: u64, cos: f64| {
            let sin = (1.0 - cos * cos).sqrt() as f32;
            sample_ball(id, 1.0, vec![cos as f32, sin, 0.0, 0.0])
        };
        seed(&store, vec![mk(0, 0.9), mk(1, 0.7), mk(2, 0.5), mk(3, 0.2)], vec![]).await;

        let mut config = (*sample_config()).clone();
        config.start_ball_relative_threshold = 0.0; // 本测试只验绝对阈值与 Top-K
        config.start_dedupe_threshold = 0.0; // 本测试不验去重（候选间余弦可达 0.97）
        let lit = FlowEngine::new(std::sync::Arc::new(config))
            .flow(&store, &query)
            .await
            .unwrap();

        let mut ids: Vec<u64> = lit
            .iter()
            .map(|l| l.ball_id.0)
            .collect();
        ids.sort();
        assert_eq!(ids, vec![0, 1, 2], "起始球集合应为余弦 0.9/0.7/0.5 的三个，实际 {ids:?}");
        assert!(lit.iter().all(|l| l.depth == 0), "无管道时只应点亮起始球");
    }

    // ============================================================
    // 起始球同义去重
    // ============================================================

    /// 两个几乎逐字相同的球（副本）不应同时占据起始球名额。
    /// 实测副本余弦 0.969，默认阈值 0.95 应挡住第二个。
    #[tokio::test]
    async fn near_duplicate_start_balls_are_deduped() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        // 两个球与 query 余弦都是 0.95，彼此余弦 0.998（近似副本）
        let mk = |id: u64, tilt: f32| sample_ball(id, 1.0, vec![0.95, tilt, 0.0, 0.0]);
        seed(&store, vec![mk(0, 0.3122), mk(1, 0.3100)], vec![]).await;

        let mut config = (*sample_config()).clone();
        config.start_ball_relative_threshold = 0.0;
        config.start_top_n = 5;
        config.start_dedupe_threshold = 0.95;
        let lit = FlowEngine::new(std::sync::Arc::new(config))
            .flow(&store, &query)
            .await
            .unwrap();

        let starts: Vec<u64> = lit
            .iter()
            .filter(|l| l.depth == 0)
            .map(|l| l.ball_id.0)
            .collect();
        assert_eq!(starts.len(), 1, "近似副本只应保留一个起始球，实际 {starts:?}");
    }

    // ============================================================
    // 起始球保底补足
    // ============================================================

    /// 造六个余弦递减的球：0.90 / 0.70 / 0.65 / 0.60 / 0.55 / 0.50。
    ///
    /// 最高分 0.90 × 相对阈值 0.85 = 0.765，所以只有第一个能过相对阈值。
    async fn seed_steep_candidates(store: &dayu_storage::testing::TestStore) {
        let mk = |id: u64, cos: f64| {
            let sin = (1.0 - cos * cos).sqrt() as f32;
            sample_ball(id, 1.0, vec![cos as f32, sin, 0.0, 0.0])
        };
        seed(
            store,
            vec![
                mk(0, 0.90),
                mk(1, 0.70),
                mk(2, 0.65),
                mk(3, 0.60),
                mk(4, 0.55),
                mk(5, 0.50),
            ],
            vec![],
        )
        .await;
    }

    /// 默认关：相对阈值把起点饿死，只剩最高分那个。
    ///
    /// 这就是大库上的真实困境——`start_top_n` 配了 6，实际只拿到 1 个。
    #[tokio::test]
    async fn fill_to_top_n_off_keeps_relative_threshold() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        seed_steep_candidates(&store).await;

        let mut config = (*sample_config()).clone();
        config.start_top_n = 6;
        config.start_ball_relative_threshold = 0.85;
        config.start_ball_fill_to_top_n = false;
        config.start_dedupe_threshold = 0.0; // 本测试不验去重
        let lit = FlowEngine::new(std::sync::Arc::new(config))
            .flow(&store, &query)
            .await
            .unwrap();

        let starts: Vec<u64> = lit
            .iter()
            .filter(|l| l.depth == 0)
            .map(|l| l.ball_id.0)
            .collect();
        assert_eq!(starts, vec![0], "相对阈值应只留下余弦 0.90 那个，实际 {starts:?}");
    }

    /// 开启补足：把相对下界压到「候选池第 start_top_n 名的分数」，起点拿到 6 个。
    ///
    /// 补进来的球仍受绝对阈值 `start_ball_threshold`（默认 0.3）约束——
    /// 这里六个球都 ≥ 0.5，所以全部合法。
    #[tokio::test]
    async fn fill_to_top_n_on_fills_up_to_top_n() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        seed_steep_candidates(&store).await;

        let mut config = (*sample_config()).clone();
        config.start_top_n = 6;
        config.start_ball_relative_threshold = 0.85;
        config.start_ball_fill_to_top_n = true;
        config.start_dedupe_threshold = 0.0;
        let lit = FlowEngine::new(std::sync::Arc::new(config))
            .flow(&store, &query)
            .await
            .unwrap();

        let mut starts: Vec<u64> = lit
            .iter()
            .filter(|l| l.depth == 0)
            .map(|l| l.ball_id.0)
            .collect();
        starts.sort();
        assert_eq!(starts, vec![0, 1, 2, 3, 4, 5], "补足后应拿到全部 6 个，实际 {starts:?}");
    }

    /// 补足不能突破绝对阈值：候选池里余弦 0.2 的球即使补位也进不来。
    #[tokio::test]
    async fn fill_to_top_n_respects_absolute_threshold() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        let mk = |id: u64, cos: f64| {
            let sin = (1.0 - cos * cos).sqrt() as f32;
            sample_ball(id, 1.0, vec![cos as f32, sin, 0.0, 0.0])
        };
        // 只有两个球在绝对阈值 0.3 之上
        seed(&store, vec![mk(0, 0.90), mk(1, 0.70), mk(2, 0.20)], vec![]).await;

        let mut config = (*sample_config()).clone();
        config.start_top_n = 6;
        config.start_ball_threshold = 0.3;
        config.start_ball_relative_threshold = 0.85;
        config.start_ball_fill_to_top_n = true;
        config.start_dedupe_threshold = 0.0;
        let lit = FlowEngine::new(std::sync::Arc::new(config))
            .flow(&store, &query)
            .await
            .unwrap();

        let mut starts: Vec<u64> = lit
            .iter()
            .filter(|l| l.depth == 0)
            .map(|l| l.ball_id.0)
            .collect();
        starts.sort();
        assert_eq!(starts, vec![0, 1], "余弦 0.20 低于绝对阈值，不应被补进来，实际 {starts:?}");
    }

    /// 语义不同（余弦低于阈值）的球必须都保留 —— 去重不能误伤多样性。
    #[tokio::test]
    async fn semantically_distinct_start_balls_are_kept() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        // 与 query 余弦 0.95 / 0.92，彼此余弦约 0.75（不同记忆）
        seed(
            &store,
            vec![sample_ball(0, 1.0, vec![0.95, 0.3122, 0.0, 0.0]), sample_ball(1, 1.0, vec![0.92, -0.39, 0.0, 0.0])],
            vec![],
        )
        .await;

        let mut config = (*sample_config()).clone();
        config.start_ball_relative_threshold = 0.0;
        config.start_top_n = 5;
        config.start_dedupe_threshold = 0.95;
        let lit = FlowEngine::new(std::sync::Arc::new(config))
            .flow(&store, &query)
            .await
            .unwrap();

        let mut starts: Vec<u64> = lit
            .iter()
            .filter(|l| l.depth == 0)
            .map(|l| l.ball_id.0)
            .collect();
        starts.sort();
        assert_eq!(starts, vec![0, 1], "语义不同的球都应保留，实际 {starts:?}");
    }

    /// `start_dedupe_threshold = 0` 时关闭去重。
    #[tokio::test]
    async fn dedupe_disabled_when_threshold_zero() {
        let store = temp_store();
        let query = vec![1.0, 0.0, 0.0, 0.0];
        seed(
            &store,
            vec![sample_ball(0, 1.0, vec![0.95, 0.3122, 0.0, 0.0]), sample_ball(1, 1.0, vec![0.95, 0.3122, 0.0, 0.0])],
            vec![],
        )
        .await;

        let mut config = (*sample_config()).clone();
        config.start_ball_relative_threshold = 0.0;
        config.start_top_n = 5;
        config.start_dedupe_threshold = 0.0;
        let lit = FlowEngine::new(std::sync::Arc::new(config))
            .flow(&store, &query)
            .await
            .unwrap();

        let starts = lit
            .iter()
            .filter(|l| l.depth == 0)
            .count();
        assert_eq!(starts, 2, "关闭去重后两个球都应成为起始球");
    }

    /// 强线索：查询与起始球余弦 ≥ 阈值时，总注水量放大 `strong_cue_multiplier` 倍。
    ///
    /// 判据是“这句话和某颗球像不像”（指代），不是“这句话重不重要”。
    #[tokio::test]
    async fn strong_cue_multiplies_total_water() {
        async fn start_water(threshold: f64) -> f64 {
            let store = temp_store();
            let ball = sample_ball(0, 1.0, vec![0.5; 512]);
            seed(&store, vec![ball], vec![]).await;

            let mut cfg = (*dayu_testkit::sample_config()).clone();
            cfg.strong_cue_threshold = threshold;

            let lit = FlowEngine::new(Arc::new(cfg))
                .flow(&store, &vec![0.5; 512])
                .await
                .unwrap();
            // 起始球（depth 0）拿到的水量之和 = 总注水量
            lit.iter()
                .filter(|l| l.depth == 0)
                .map(|l| l.water)
                .sum()
        }

        let off = start_water(1.1).await;
        let on = start_water(0.8).await;
        assert!((off - 1.0).abs() < 1e-9, "未触发强线索时应为 W₀=1，实际 {off}");
        assert!((on - 3.0).abs() < 1e-9, "触发强线索时应为 W₀×3=3，实际 {on}");
    }

    // ============================================================
    // 多源汇合
    // ============================================================

    /// 扩散区域重叠的源并成一组，共享放大后的总预算
    #[tokio::test]
    async fn overlapping_sources_share_one_water_budget() {
        let store = temp_store();
        // 两个源各自命中一个孤立球：都不扩散 → 视为同一片水域
        let qa = vec![1.0, 0.0];
        let qb = vec![0.0, 1.0];
        let balls = vec![sample_ball(0, 1.0, qa.clone()), sample_ball(1, 1.0, qb.clone())];
        seed(&store, balls, vec![]).await;

        let lit = FlowEngine::new(sample_config())
            .flow_multi(&store, &[&qa, &qb])
            .await
            .unwrap();

        // 两源 → 放大系数 min(1 + 0.2×1, 2.0) = 1.2，同组共享
        let sum: f64 = lit
            .iter()
            .filter(|l| l.depth == 0)
            .map(|l| l.water)
            .sum();
        assert!((sum - 1.2).abs() < 1e-6, "重叠的源应共享一份放大后预算 1.2，实际 {sum}");
    }

    /// 扩散区域不相交的源各自独立流动，预算按源份额分开
    #[tokio::test]
    async fn disjoint_sources_get_independent_water_budgets() {
        let store = temp_store();
        let qa = vec![1.0, 0.0, 0.0, 0.0];
        let qb = vec![0.0, 0.0, 1.0, 0.0];
        let balls = vec![
            sample_ball(0, 1.0, qa.clone()),
            sample_ball(1, 1.0, vec![0.0, 1.0, 0.0, 0.0]),
            sample_ball(2, 1.0, qb.clone()),
            sample_ball(3, 1.0, vec![0.0, 0.0, 0.0, 1.0]),
        ];
        let pipes = vec![sample_pipe(0, 0, 1, 0.9), sample_pipe(1, 2, 3, 0.9)];
        seed(&store, balls, pipes).await;

        let lit = FlowEngine::new(sample_config())
            .flow_multi(&store, &[&qa, &qb])
            .await
            .unwrap();

        // 两个不相交区域 → 两组，总预算 1.2 按源份额各 0.6
        let sum: f64 = lit
            .iter()
            .filter(|l| l.depth == 0)
            .map(|l| l.water)
            .sum();
        assert!((sum - 1.2).abs() < 1e-6, "不相交的源总注水应为 1.2（各 0.6），实际 {sum}");
        assert!(
            lit.iter()
                .any(|l| l.ball_id == BallId(1)),
            "区域 A 应扩散"
        );
        assert!(
            lit.iter()
                .any(|l| l.ball_id == BallId(3)),
            "区域 B 应扩散"
        );
    }

    /// `source_bonus = 0` 时多源严格守恒：总注水等于单源 W₀
    #[tokio::test]
    async fn zero_source_bonus_keeps_total_water_conserved() {
        let store = temp_store();
        let qa = vec![1.0, 0.0];
        let qb = vec![0.0, 1.0];
        seed(&store, vec![sample_ball(0, 1.0, qa.clone()), sample_ball(1, 1.0, qb.clone())], vec![]).await;

        let mut cfg = (*sample_config()).clone();
        cfg.source_bonus = 0.0;

        let lit = FlowEngine::new(Arc::new(cfg))
            .flow_multi(&store, &[&qa, &qb])
            .await
            .unwrap();

        let sum: f64 = lit
            .iter()
            .filter(|l| l.depth == 0)
            .map(|l| l.water)
            .sum();
        assert!((sum - 1.0).abs() < 1e-6, "source_bonus=0 时应严格守恒为 1.0，实际 {sum}");
    }

    /// 强线索只放大总水量，不改变分配比例：两个等高余弦起始球仍各拿一半。
    #[tokio::test]
    async fn strong_cue_preserves_split_ratio() {
        let store = temp_store();
        let balls = vec![sample_ball(0, 1.0, vec![0.5; 512]), sample_ball(1, 1.0, vec![0.5; 512])];
        seed(&store, balls, vec![]).await;

        let mut cfg = (*dayu_testkit::sample_config()).clone();
        cfg.strong_cue_threshold = 0.8;
        cfg.start_dedupe_threshold = 0.0; // 两球向量相同，本测试只验注水分配

        let lit = FlowEngine::new(Arc::new(cfg))
            .flow(&store, &vec![0.5; 512])
            .await
            .unwrap();
        let starts: Vec<f64> = lit
            .iter()
            .filter(|l| l.depth == 0)
            .map(|l| l.water)
            .collect();
        assert_eq!(starts.len(), 2);
        assert!((starts[0] - 1.5).abs() < 1e-9, "总水 3、两球等权应各 1.5: {starts:?}");
        assert!((starts[1] - 1.5).abs() < 1e-9, "总水 3、两球等权应各 1.5: {starts:?}");
    }

    /// 被挡记账：细管第一次过不去 → 结算后 `blocked_count = 1`；
    /// 连续被挡 5 次后，同样的水量应该能通过（阻力最多降 50%）。
    #[tokio::test]
    async fn blocked_pipe_is_counted_and_softens_resistance() {
        let balls = vec![sample_ball(0, 1.0, vec![0.5; 512]), sample_ball(1, 1.0, vec![0.5; 512])];
        let pipes = vec![sample_pipe(0, 0, 1, 0.02)]; // resistance ≈ 0.98
        let store = temp_store();
        seed(&store, balls.clone(), pipes.clone()).await;

        let mut cfg = (*dayu_testkit::sample_config()).clone();
        cfg.strong_cue_threshold = 1.1; // 关闭强线索，只测阻力
        cfg.start_top_n = 1; // 只让球 0 成为起始球，球 1 必须过管道才能到达
        cfg.supplement_threshold = 0.99; // 关闭补充，只测阻力
        let engine = FlowEngine::new(Arc::new(cfg.clone()));
        let settle = SettleEngine::new(Arc::new(cfg));

        let query = vec![0.5; 512];
        let sub = SubGraph {
            graph_version: 0,
            balls: balls.clone(),
            pipes: pipes.clone(),
        };

        // 第 1 次：细管挡住
        let first = engine
            .flow(&store, &query)
            .await
            .unwrap();
        assert_eq!(first.lit_balls.len(), 1, "细管应挡住下游: {:?}", first.lit_balls);
        assert_eq!(first.blocked_pipes, vec![PipeId(0)], "应记录被挡管道");

        settle
            .settle(&store, &first.lit_balls, &sub, &[query.as_slice()], &first.blocked_pipes, None)
            .await
            .unwrap();
        let after_one = store
            .load_subgraph(&[BallId(0)], 1)
            .await
            .unwrap();
        assert_eq!(after_one.pipes[0].blocked_pass_count_stored, 1, "结算后应记一次被挡");

        // 再挡 4 次（共 5 次）→ 阻力降到 0.98 × (1 - 0.1×5) = 0.49
        for _ in 0..4 {
            let sub_now = store
                .load_subgraph(&[BallId(0)], 1)
                .await
                .unwrap();
            let out = engine
                .flow(&store, &query)
                .await
                .unwrap();
            settle
                .settle(&store, &out.lit_balls, &sub_now, &[query.as_slice()], &out.blocked_pipes, None)
                .await
                .unwrap();
        }

        let last = engine
            .flow(&store, &query)
            .await
            .unwrap();
        assert_eq!(last.lit_balls.len(), 2, "被挡 5 次后阻力降 50%，同样水量应能通过: {:?}", last.lit_balls);
    }

    // ============================================================
    // 概念确认条目：分配顺序与到达语义
    // ============================================================

    /// 直线图 1—2—3—…，边权全部相同，球大小全为 0（不释放补充）
    fn line_graph(n: u64, weight: f64) -> SubGraph {
        SubGraph {
            graph_version: 0,
            balls: (1..=n)
                .map(|i| sample_ball(i, 0.0, vec![1.0, 0.0]))
                .collect(),
            pipes: (1..n)
                .map(|i| sample_pipe(100 + i, i, i + 1, weight))
                .collect(),
        }
    }

    /// 菱形图 1—2—4、1—3—4：球 4 会被两条路径先后到达
    fn diamond_graph(weight: f64) -> SubGraph {
        SubGraph {
            graph_version: 0,
            balls: (1..=4)
                .map(|i| sample_ball(i, 0.0, vec![1.0, 0.0]))
                .collect(),
            pipes: vec![
                sample_pipe(10, 1, 2, weight),
                sample_pipe(11, 1, 3, weight),
                sample_pipe(12, 2, 4, weight),
                sample_pipe(13, 3, 4, weight),
            ],
        }
    }

    /// 无损失、无阻挡折扣的配置，用于隔离分配顺序这一个变量
    fn lossless_config() -> Arc<Config> {
        let mut c = (*sample_config()).clone();
        c.base_loss = 0.0;
        c.loss_pipe_factor = 0.0;
        c.blocked_discount = 0.0;
        Arc::new(c)
    }

    fn water_of(lit: &[LitBall], id: u64) -> Option<f64> {
        lit.iter()
            .find(|l| l.ball_id == BallId(id))
            .map(|l| l.water)
    }

    /// 条目 51「先分配后判断」
    ///
    /// 两条 `w=0` 的出边、总水量 2.0。按 `1+w` 分配后每条得 1.0，阻力 `1/(1+0)=1.0`，
    /// `1.0 > 1.0` 不成立 → 两条都过不去。
    /// 若实现是「先判断后分配」（拿总量 2.0 去比阻力），`2.0 > 1.0` 成立 → 两条都通过。
    /// 两种顺序只在这里产生可观测差异，所以这条测试直接锁定顺序。
    #[tokio::test]
    async fn water_is_split_before_resistance_check() {
        let engine = FlowEngine::new(lossless_config());
        let sub = SubGraph {
            graph_version: 0,
            balls: vec![
                sample_ball(1, 0.0, vec![1.0, 0.0]),
                sample_ball(2, 0.0, vec![1.0, 0.0]),
                sample_ball(3, 0.0, vec![1.0, 0.0]),
            ],
            pipes: vec![sample_pipe(10, 1, 2, 0.0), sample_pipe(11, 1, 3, 0.0)],
        };

        let (lit, blocked) = engine.propagate(&sub, &[(BallId(1), 2.0)], &[&[1.0f32, 0.0][..]]);

        assert_eq!(lit.len(), 1, "只有起始球被点亮: {lit:?}");
        assert_eq!(blocked.len(), 2, "两条细管各分到 1.0，都不够过阻力 1.0；若只有 0 条被挡，说明是「先判断后分配」");
    }

    /// 条目 53「同一次激活每球只注一次」
    #[tokio::test]
    async fn each_ball_is_lit_at_most_once() {
        let engine = FlowEngine::new(lossless_config());
        let sub = diamond_graph(1.0);

        let (lit, _) = engine.propagate(&sub, &[(BallId(1), 2.0)], &[&[1.0f32, 0.0][..]]);

        let four_count = lit
            .iter()
            .filter(|l| l.ball_id == BallId(4))
            .count();
        assert_eq!(four_count, 1, "球 4 被两条路径到达，也只能点亮一次: {lit:?}");
    }

    /// 条目 54「第二次到达只损失」
    ///
    /// 单源菱形图里，球 4 的水来自第一条到达的路径；第二条到达时水已经分好、
    /// 无法回收，只能全损——**不叠加到球 4 的水量上**。
    /// 球 4 的水量必须与「只有一条路径」时完全一致。
    #[tokio::test]
    async fn second_arrival_does_not_add_water() {
        let engine = FlowEngine::new(lossless_config());
        let sub = diamond_graph(1.0);

        let (lit, _) = engine.propagate(&sub, &[(BallId(1), 2.0)], &[&[1.0f32, 0.0][..]]);

        let w2 = water_of(&lit, 2).expect("球 2 应被点亮");
        let w4 = water_of(&lit, 4).expect("球 4 应被点亮");
        assert!(
            (w4 - w2).abs() < 1e-9,
            "球 4 的水应等于单条路径送达的水 {w2}，实际 {w4}；多出的部分是第二次到达被错误累加"
        );
    }

    /// 条目 48「回边排除」
    ///
    /// 1—2 一条粗管道，1 是起始球。2 点亮后唯一的出边是 1（已访问），
    /// 不应参与分配，否则水会沿来路原样退回。
    #[tokio::test]
    async fn water_never_flows_back_to_visited_ball() {
        let engine = FlowEngine::new(lossless_config());
        let sub = SubGraph {
            graph_version: 0,
            balls: vec![sample_ball(1, 0.0, vec![1.0, 0.0]), sample_ball(2, 0.0, vec![1.0, 0.0])],
            pipes: vec![sample_pipe(10, 1, 2, 1.0)],
        };

        let (lit, blocked) = engine.propagate(&sub, &[(BallId(1), 2.0)], &[&[1.0f32, 0.0][..]]);

        assert_eq!(lit.len(), 2, "1 和 2 都应被点亮: {lit:?}");
        assert!(blocked.is_empty(), "回边不该被当成「被挡」，它根本不参与分配");
        assert_eq!(water_of(&lit, 1), Some(2.0), "起始球的水量不该被回流改变");
    }

    /// 条目 61「深度计算」
    ///
    /// 深度按 BFS 首次到达算，即**最短路径**。图中 3 有两条路：1—2—3（2 跳）
    /// 与 1—3 直连（1 跳），取 1。
    #[tokio::test]
    async fn depth_is_shortest_path_not_longest() {
        let engine = FlowEngine::new(lossless_config());
        let sub = SubGraph {
            graph_version: 0,
            balls: (1..=3)
                .map(|i| sample_ball(i, 0.0, vec![1.0, 0.0]))
                .collect(),
            pipes: vec![sample_pipe(10, 1, 2, 1.0), sample_pipe(11, 2, 3, 1.0), sample_pipe(12, 1, 3, 1.0)],
        };

        let (lit, _) = engine.propagate(&sub, &[(BallId(1), 2.0)], &[&[1.0f32, 0.0][..]]);

        let d3 = lit
            .iter()
            .find(|l| l.ball_id == BallId(3))
            .map(|l| l.depth)
            .expect("球 3 应被点亮");
        assert_eq!(d3, 1, "3 与 1 直连，深度应是 1（最短路径），不是 2");
    }

    /// 条目 39「成功通过后」
    ///
    /// 管道被成功通过后，`blocked_pass_count_stored` 不清零（曾经被挡是历史事实）、
    /// 也不再增长（已通的管道不需要继续降阻）。
    #[tokio::test]
    async fn successful_pass_freezes_blocked_count() {
        let store = temp_store();
        let mut cfg = (*sample_config()).clone();
        cfg.blocked_discount = 0.5;
        let config = Arc::new(cfg);
        let engine = FlowEngine::new(Arc::clone(&config));
        let settle = SettleEngine::new(Arc::clone(&config));
        let query = vec![1.0f32, 0.0];

        // 细管 w=0.02：小水过不去，先制造一次 blocked
        seed(
            &store,
            vec![sample_ball(1, 0.0, vec![1.0, 0.0]), sample_ball(2, 0.0, vec![1.0, 0.0])],
            vec![sample_pipe(10, 1, 2, 0.02)],
        )
        .await;

        let sub_now = store
            .load_subgraph(&[BallId(1)], 1)
            .await
            .unwrap();
        let out = engine.propagate(&sub_now, &[(BallId(1), 0.1)], &[&query]);
        assert_eq!(out.1.len(), 1, "小水应被细管挡住");
        settle
            .settle(&store, &out.0, &sub_now, &[query.as_slice()], &out.1, None)
            .await
            .unwrap();

        let after_blocked = store
            .load_subgraph(&[BallId(1)], 1)
            .await
            .unwrap();
        assert_eq!(after_blocked.pipes[0].blocked_pass_count_stored, 1);

        // 再给足水通过
        let sub_now = store
            .load_subgraph(&[BallId(1)], 1)
            .await
            .unwrap();
        let out = engine.propagate(&sub_now, &[(BallId(1), 100.0)], &[&query]);
        assert_eq!(out.0.len(), 2, "足量水应通过");
        settle
            .settle(&store, &out.0, &sub_now, &[query.as_slice()], &out.1, None)
            .await
            .unwrap();

        let after_pass = store
            .load_subgraph(&[BallId(1)], 1)
            .await
            .unwrap();
        assert_eq!(after_pass.pipes[0].blocked_pass_count_stored, 1, "通过后不清零、不增长");
    }

    /// 条目 60「安全阀触发后」
    ///
    /// 触发上限后已点亮的球照常进入结算、不被撤销——上限只阻止继续扩散，
    /// 不回头删掉已经发生的点亮。
    #[tokio::test]
    async fn max_lit_balls_keeps_already_lit_balls() {
        let mut cfg = (*sample_config()).clone();
        cfg.max_lit_ball_count = 2;
        let engine = FlowEngine::new(Arc::new(cfg));
        let sub = line_graph(6, 1.0);

        let (lit, _) = engine.propagate(&sub, &[(BallId(1), 100.0)], &[&[1.0f32, 0.0][..]]);

        assert_eq!(lit.len(), 2, "上限 2 → 正好点亮 2 个，不是 0 个: {lit:?}");
    }

    /// 条目 9「size_stored」：大小不直接进入消费计算
    ///
    /// 起始球选择只用余弦。球 1 很大（10）但余弦低（0.5），球 2 很小（0.1）
    /// 但余弦高（0.8）；`top_n=1` 时必须选球 2。若排序乘了大小，
    /// 10×0.5=5 会压过 0.1×0.8=0.08，选中的就是球 1。
    #[tokio::test]
    async fn start_selection_ignores_ball_size() {
        let store = temp_store();
        seed(&store, vec![sample_ball(1, 10.0, vec![0.5, 0.866]), sample_ball(2, 0.1, vec![0.8, 0.6])], vec![]).await;

        let mut cfg = (*sample_config()).clone();
        cfg.start_top_n = 1;
        let engine = FlowEngine::new(Arc::new(cfg));

        let starts = engine
            .select_starts(&store, &[1.0f32, 0.0], None)
            .await
            .unwrap();

        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].0, BallId(2), "该选余弦高的小球，实际选了 {:?}——大小不该参与起始球选择", starts);
    }

    /// 条目 21「可释放水量」：`max_supplement_ratio` 截断
    ///
    /// 可分配总量 = min(流入 + 补充, 流入 × max_supplement_ratio)。
    /// 大球想释放 2.0，但流入只有 0.1、上限 2 倍，所以下游最多拿到 0.2。
    /// 没有这个截断，一个大球能让水流指数爆炸。
    #[tokio::test]
    async fn supplement_is_capped_by_max_supplement_ratio() {
        let mut cfg = (*sample_config()).clone();
        cfg.base_loss = 0.0;
        cfg.loss_pipe_factor = 0.0;
        cfg.blocked_discount = 0.0;
        cfg.max_supplement_ratio = 2.0;
        cfg.supplement_threshold = 0.3;
        cfg.supplement_ratio = 1.0;
        let engine = FlowEngine::new(Arc::new(cfg));

        // 1（小）→ 2（巨大、与查询完全对齐）→ 3
        let sub = SubGraph {
            graph_version: 0,
            balls: vec![
                sample_ball(1, 0.0, vec![1.0, 0.0]),
                sample_ball(2, 10.0, vec![1.0, 0.0]),
                sample_ball(3, 0.0, vec![1.0, 0.0]),
            ],
            pipes: vec![sample_pipe(10, 1, 2, 1.0), sample_pipe(11, 2, 3, 1.0)],
        };

        let (lit, _) = engine.propagate(&sub, &[(BallId(1), 1.0)], &[&[1.0f32, 0.0][..]]);

        let w3 = water_of(&lit, 3).expect("球 3 应被点亮");
        assert!((w3 - 2.0).abs() < 1e-9, "球 2 想释放 10.0，但流入 1.0 × 上限 2 = 2.0，球 3 最多拿到 2.0，实际 {w3}");
    }

    /// 条目 11「新鲜度只算一次」
    ///
    /// 补充量 = `size_effective × headroom × ratio`，而 `size_effective` 已经含了
    /// `exp(-Δt/S)`。若消费方在它之上再乘一次衰减因子，同一个 R(t) 就被算了两次，
    /// 陈旧球被平方过度沉底——这正是之前被废弃的「新鲜度乘三次」。
    ///
    /// 构造：球 2 大小 10、S=100 天、100 天未注水 → R = e⁻¹ ≈ 0.368，
    /// `size_effective` = 3.68。只算一次则补充 3.68；算两次则只剩 1.35。
    #[tokio::test]
    async fn decay_is_applied_once_in_supplement() {
        let mut cfg = (*sample_config()).clone();
        cfg.base_loss = 0.0;
        cfg.loss_pipe_factor = 0.0;
        cfg.blocked_discount = 0.0;
        cfg.supplement_threshold = 0.0; // 只要相关就补充
        cfg.supplement_ratio = 1.0;
        cfg.max_supplement_ratio = 100.0; // 放开截断，专测衰减次数
        // 本测试只验证「size 衰减不被重复乘」；关掉 S 自身的衰减（条目 12），
        // 否则 exp(-Δt/S_effective) 会再叠一层，测不出原本的意图。
        cfg.ball_stability_decay_days = 0.0;
        let engine = FlowEngine::new(Arc::new(cfg));

        let mut stale = sample_ball(2, 10.0, vec![1.0, 0.0]);
        stale.ball_stability = 100.0;
        stale.last_watered = chrono::Utc::now() - chrono::Duration::days(100);

        let sub = SubGraph {
            graph_version: 0,
            balls: vec![sample_ball(1, 0.0, vec![1.0, 0.0]), stale, sample_ball(3, 0.0, vec![1.0, 0.0])],
            pipes: vec![sample_pipe(10, 1, 2, 1.0), sample_pipe(11, 2, 3, 1.0)],
        };

        let (lit, _) = engine.propagate(&sub, &[(BallId(1), 1.0)], &[&[1.0f32, 0.0][..]]);

        let w3 = water_of(&lit, 3).expect("球 3 应被点亮");
        let supplement = w3 - 1.0;
        let once = 10.0 * (-1.0f64).exp(); // 3.6788
        assert!(
            (supplement - once).abs() < 0.05,
            "补充应为 size_effective = {once:.3}（衰减只算一次），实际 {supplement:.3}；\
             若接近 {:.3} 说明衰减被乘了两次",
            10.0 * (-2.0f64).exp()
        );
    }
}
