//! 球合并（`docs/13-球合并机制.md`）
//!
//! 同一记忆被记成多个球时，把一簇近似球合成一个：内容与边并入保留球，
//! 其余球物理删除。
//!
//! 规则编号对应文档：R1 保留哪个 / R2 size / R3 管道 / R4 内容 / R5 状态 / R6 删除。
//!
//! 这个模块只负责「给定一簇球，怎么合」。谁提供簇（写入端兜底还是离线扫描）
//! 由调用方决定——两条路径共用同一套规则，只是候选集与阈值不同。

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use dayu_domain::error::{CoreError, StorageError};
use dayu_domain::traits::StorageBackend;
use dayu_domain::types::{Ball, BallId, BallStatus, Config, Content, Pipe, PipeSource, PipeStatus};

/// 一次合并的结果，用于观测与对照实验
#[derive(Debug, Clone, PartialEq)]
pub struct MergeOutcome {
    /// 保留球
    pub keep_id: BallId,
    /// 被合并掉的球（已物理删除）
    pub merged_ids: Vec<BallId>,
    /// 保留球合并前的大小（已含衰减）
    pub size_before: f64,
    /// 保留球合并后的大小
    pub size_after: f64,
    /// 追加进 `content_list` 的变体条数
    pub contents_added: usize,
    /// 因超出 `content_list_max` 被丢弃的变体条数
    pub contents_dropped: usize,
    /// 新建的管道数
    pub pipes_created: usize,
    /// 复用并加粗的管道数（`w` 取较大者）
    pub pipes_strengthened: usize,
    /// 被丢弃的簇内边（合并后成为自环）
    pub pipes_dropped: usize,
}

/// R2：多个副本合并后的大小
///
/// 现有强化公式（`dayu-flow/src/settle.rs`）在 `gamma = 1` 时剩余空间是
/// **乘性衰减**：`(1 - s'/C) = (1 - s/C) × (1 - delta/C)`。所以 n 个副本合并的
/// 解析解是剩余空间连乘：
///
/// ```text
/// s_merged = C × (1 - Π(1 - s_i / C))
/// ```
///
/// 性质：有界（≤ C）、单调（≥ max s_i）、可交换（与顺序无关）。
/// `gamma ≠ 1` 时无闭式解，此式作为**保守近似**（gamma < 1 时实际增长更快，
/// 连乘低估），与文档一致。
///
/// 为什么不是相加：`size` 是饱和量，相加后 clamp 会让 4 个 `size=5` 的球变成
/// `size=10`（顶格），等于宣称"强化到极限"，实际只是"说了 4 次"。
fn merged_size(balls: &[&Ball], now: DateTime<Utc>, s_decay: f64) -> f64 {
    let ceiling = balls
        .iter()
        .map(|b| b.ball_size_ceiling)
        .fold(0.0_f64, f64::max);
    if ceiling <= 0.0 {
        return 0.0;
    }

    let remaining: f64 = balls
        .iter()
        .map(|b| {
            let s = b.size_effective(now, s_decay);
            (1.0 - s / ceiling).clamp(0.0, 1.0)
        })
        .product();

    (ceiling * (1.0 - remaining)).clamp(0.0, ceiling)
}

/// 条目 20：嵌入 EMA —— `e = normalize((1-β)·e_old + β·e_new)`
///
/// 维度不一致（切过嵌入模型的历史球）时不更新，保留旧向量：
/// 混维度没有意义，强行截断/补零只会得到噪声。
fn ema_embedding(old: &[f32], new: &[f32], beta: f64) -> Vec<f32> {
    if old.len() != new.len() || old.is_empty() {
        return old.to_vec();
    }
    let b = beta.clamp(0.0, 1.0) as f32;
    let mut out: Vec<f32> = old
        .iter()
        .zip(new.iter())
        .map(|(o, n)| o * (1.0 - b) + n * b)
        .collect();
    let norm = out
        .iter()
        .map(|x| x * x)
        .sum::<f32>()
        .sqrt();
    if norm > f32::EPSILON {
        out.iter_mut()
            .for_each(|x| *x /= norm);
    }
    out
}

/// 语义中心：把多条内容的嵌入按强度加权平均后 L2 归一化
///
/// 权重用 `size_effective`——被强化得多的那条表述更接近这条记忆的核心语义。
/// 合并后不重算，保留球就只是"其中一个副本的视角"，而它从此代表整簇记忆。
///
/// 归一化是必须的：下游一律用余弦，非单位向量会让 `cos` 与 `sim` 失配。
/// 维度不一致（切过嵌入模型的历史球）时不混合，直接用第一条的向量——
/// 混维度没有意义，强行截断/补零只会得到噪声。
fn blend_embedding(items: &[(&[f32], f64)]) -> Vec<f32> {
    let Some((first, _)) = items.first() else {
        return Vec::new();
    };
    let dim = first.len();
    if dim == 0
        || items
            .iter()
            .any(|(v, _)| v.len() != dim)
    {
        return first.to_vec();
    }

    let weights: Vec<f64> = items
        .iter()
        .map(|(_, w)| w.max(1e-9))
        .collect();
    let total: f64 = weights.iter().sum();
    if total <= 0.0 {
        return first.to_vec();
    }

    let mut out = vec![0.0_f32; dim];
    for ((vec, _), w) in items.iter().zip(&weights) {
        let k = (w / total) as f32;
        for (o, v) in out.iter_mut().zip(vec.iter()) {
            *o += v * k;
        }
    }

    let norm = out
        .iter()
        .map(|x| x * x)
        .sum::<f32>()
        .sqrt();
    if norm > 1e-12 {
        for x in &mut out {
            *x /= norm;
        }
    }
    out
}

/// R1：保留哪个球——`size_effective` 最大者；相同时取 id 小的（确定性）
fn pick_keeper<'a>(balls: &[&'a Ball], now: DateTime<Utc>, s_decay: f64) -> &'a Ball {
    balls
        .iter()
        .copied()
        .reduce(|best, cur| {
            let (bs, cs) = (best.size_effective(now, s_decay), cur.size_effective(now, s_decay));
            match cs.partial_cmp(&bs) {
                Some(std::cmp::Ordering::Greater) => cur,
                Some(std::cmp::Ordering::Equal) if cur.id < best.id => cur,
                _ => best,
            }
        })
        .expect("pick_keeper 要求非空")
}

/// R4：把副本的内容并进保留球，按文本去重，超出上限按 FIFO 丢弃最旧的
fn merge_contents(keep: &Ball, dupes: &[&Ball]) -> (Vec<Content>, usize, usize, Vec<Content>) {
    let mut list: Vec<Content> = keep.content_list.clone();
    let mut added = 0;

    for dupe in dupes {
        for content in &dupe.content_list {
            if content.status != dayu_domain::types::ContentStatus::Active {
                continue;
            }
            if list
                .iter()
                .any(|c| c.text == content.text)
            {
                continue;
            }
            list.push(content.clone());
            added += 1;
        }
    }

    let (dropped, removed) = demote_overflow(&mut list, keep.content_list_max);
    (list, added, dropped, removed)
}

/// 条目 85：超上限时把最不常用的内容**淘汰进冷层**，而不是丢弃
///
/// 判据是「被注入次数」——它直接反映这条内容有没有用。并列时取更老的。
/// 淘汰只是 `ContentStatus::Evicted`，内容仍在 `content_list` 里、可被审计与恢复。
///
/// 硬上限是 `content_list_max × 2`：到那时才物理移除最老的已淘汰内容，
/// 否则列表会无限膨胀。两级上限让「不丢弃」和「不失控」同时成立。
fn demote_overflow(list: &mut Vec<Content>, max: usize) -> (usize, Vec<Content>) {
    let max = max.max(1);
    let overflow = list.len().saturating_sub(max);
    if overflow > 0 {
        let mut idx: Vec<usize> = (0..list.len())
            .filter(|i| list[*i].status == dayu_domain::types::ContentStatus::Active)
            .collect();
        idx.sort_by_key(|i| (list[*i].injected_count, *i));
        for i in idx.into_iter().take(overflow) {
            list[i].status = dayu_domain::types::ContentStatus::Evicted;
        }
    }

    // 硬上限：到 `max × 2` 才物理移除最老的已淘汰内容——但移除不等于丢弃，
    // 调用方要把它们写进冷层（条目 85「淘汰不是删除，是转入冷层」）
    let hard_cap = max * 2;
    let mut removed = Vec::new();
    if list.len() > hard_cap {
        let need = list.len() - hard_cap;
        let mut evicted: Vec<usize> = (0..list.len())
            .filter(|i| list[*i].status == dayu_domain::types::ContentStatus::Evicted)
            .collect();
        evicted.sort_unstable();
        // 从后往前删，下标不会失效；同时按逆序收集，冷层里保持原顺序
        for i in evicted
            .into_iter()
            .take(need)
            .rev()
        {
            removed.push(list.remove(i));
        }
    }
    (overflow, removed)
}

/// 无向边的规范端点对
type EdgeKey = (BallId, BallId);

/// R3 的返回：`(权重表, 复用来源表, 被丢弃的簇内边数)`
type MergedEdges<'a> = (HashMap<EdgeKey, f64>, HashMap<EdgeKey, &'a Pipe>, usize);

/// R3：把簇内所有边映射到保留球上，按 `(min,max)` 合并，`w` 取最大值
///
/// 返回 `(端点对, 权重, 来源边)`。来源边用于复用已有 `PipeId` 与其他字段。
fn merge_edges<'a>(cluster: &HashSet<BallId>, keep_id: BallId, pipes: &'a [Pipe]) -> MergedEdges<'a> {
    let mut weights: HashMap<EdgeKey, f64> = HashMap::new();
    let mut sources: HashMap<EdgeKey, &'a Pipe> = HashMap::new();
    let mut dropped = 0;

    for pipe in pipes
        .iter()
        .filter(|p| p.status == PipeStatus::Active)
    {
        let a = if cluster.contains(&pipe.a) { keep_id } else { pipe.a };
        let b = if cluster.contains(&pipe.b) { keep_id } else { pipe.b };

        // 两端都在簇内 → 合并后成为自环，直接丢弃
        if a == b {
            dropped += 1;
            continue;
        }

        let key = if a < b { (a, b) } else { (b, a) };

        // 复用目标必须是**保留球原本就有的那条边**，否则 upsert 会新建一条
        // 同端点的管道（旧 PipeId 成为悬挂记录）。只在两端都没被映射时认领。
        let is_keepers_own =
            (pipe.a == keep_id && !cluster.contains(&pipe.b)) || (pipe.b == keep_id && !cluster.contains(&pipe.a));
        if is_keepers_own {
            sources
                .entry(key)
                .or_insert(pipe);
        }

        let w = pipe.pipe_base_thickness;
        weights
            .entry(key)
            .and_modify(|existing| *existing = existing.max(w))
            .or_insert(w);
    }

    (weights, sources, dropped)
}

/// 合并一簇球
///
/// `balls` 是候选簇，函数内部只保留 `Active` 的；少于 2 个返回 `Ok(None)`。
/// 调用方负责保证这些球两两之间的相似度已达到阈值——本函数不重复判定。
///
/// 全程一个事务：先写保留球与边，最后删从属球。先删会留下悬挂边。
pub async fn merge_cluster(
    storage: &dyn StorageBackend,
    balls: &[Ball],
    config: &Config,
    now: DateTime<Utc>,
) -> Result<Option<MergeOutcome>, CoreError> {
    let s_decay = config.ball_stability_decay_days;

    // R5：只合并 Active。Contested 被标过争议，不该被当作"已有记忆"吞掉新信息；
    // Archived 唤醒后语义可能漂移。
    let candidates: Vec<&Ball> = balls
        .iter()
        .filter(|b| b.status == BallStatus::Active)
        .collect();
    if candidates.len() < 2 {
        return Ok(None);
    }

    // R1
    let keep = pick_keeper(&candidates, now, s_decay);
    let dupes: Vec<&Ball> = candidates
        .iter()
        .copied()
        .filter(|b| b.id != keep.id)
        .collect();
    if dupes.is_empty() {
        return Ok(None);
    }

    // R2
    let size_before = keep.size_effective(now, s_decay);
    let size_after = merged_size(&candidates, now, s_decay);

    // R4
    let (content_list, contents_added, contents_dropped, contents_removed) = merge_contents(keep, &dupes);

    // R3：需要簇内球 1 跳内的所有边
    let cluster: HashSet<BallId> = candidates
        .iter()
        .map(|b| b.id)
        .collect();
    let ids: Vec<BallId> = cluster
        .iter()
        .copied()
        .collect();
    let subgraph = storage
        .load_subgraph(&ids, 1)
        .await?;
    let (weights, sources, pipes_dropped) = merge_edges(&cluster, keep.id, &subgraph.pipes);

    // 组装保留球
    let mut keeper = keep.clone();
    keeper.ball_stored_size = size_after;
    keeper.content_list = content_list;
    // 语义中心：合并后这个球代表整簇记忆，向量不能只留保留球那一个视角
    keeper.embedding = blend_embedding(
        &candidates
            .iter()
            .map(|b| (b.embedding.as_slice(), b.size_effective(now, s_decay)))
            .collect::<Vec<_>>(),
    );
    // 合并后这条记忆"被想起过"的次数是簇内之和：lit_count 决定归档判定，
    // 只留保留球自己的会让一条被反复记录的记忆看起来很少被想起。
    keeper.lit_count = candidates
        .iter()
        .map(|b| b.lit_count)
        .fold(0_u64, |a, b| a.saturating_add(b));

    let mut tx = storage
        .begin_transaction()
        .await?;
    tx.upsert_ball(&keeper).await?;
    // 条目 85：合并后溢出硬上限的内容转入冷层，不丢弃
    if !contents_removed.is_empty() {
        tx.append_cold_contents(keeper.id, contents_removed)
            .await?;
    }

    let mut pipes_created = 0;
    let mut pipes_strengthened = 0;
    for (key, weight) in &weights {
        let (a, b) = *key;
        let clamped = weight.clamp(0.0, config.pipe_thickness_ceiling);
        match sources.get(key) {
            // 复用已有管道：只把 w 抬到较大者，其余字段（稳定性、阻挡次数、
            // 最后流动时间）保持原样——它们是那条边的历史，不该被合并抹掉
            Some(src) => {
                if clamped > src.pipe_base_thickness {
                    let mut updated = (*src).clone();
                    updated.a = a;
                    updated.b = b;
                    updated.pipe_base_thickness = clamped;
                    tx.upsert_pipe(&updated).await?;
                    pipes_strengthened += 1;
                }
            }
            None => {
                let pipe = Pipe {
                    id: storage
                        .allocate_pipe_id()
                        .await?,
                    a,
                    b,
                    pipe_base_thickness: clamped,
                    pipe_stability: 3.0,
                    last_blocked_at: None,
                    blocked_pass_count_stored: 0,
                    last_flowed: now,
                    source: PipeSource::OfflineSimilarity,
                    status: PipeStatus::Active,
                    revision: 0,
                };
                tx.upsert_pipe(&pipe).await?;
                pipes_created += 1;
            }
        }
    }

    // R6：最后删。此时从属球的所有边已经映射到保留球上
    let merged_ids: Vec<BallId> = dupes
        .iter()
        .map(|b| b.id)
        .collect();
    for id in &merged_ids {
        tx.delete_ball(*id).await?;
    }

    tx.commit().await?;

    Ok(Some(MergeOutcome {
        keep_id: keep.id,
        merged_ids,
        size_before,
        size_after,
        contents_added,
        contents_dropped,
        pipes_created,
        pipes_strengthened,
        pipes_dropped,
    }))
}

/// 写入端兜底：把一条新内容并进已有球（`docs/13` §6）
///
/// 只做 R2（size 合并）与 R4（内容追加去重）——新内容本来就没有边可迁，
/// 也不该删任何球。`size` 是"本该新建的那个球"的大小，作为虚拟副本参与 R2。
///
/// 返回 `Ok(false)` 表示目标球不是 `Active`，调用方应改为新建球。
/// 离线相似补边报告（`docs/01` 条目 35③）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SimilaritySweepReport {
    /// 扫描的 active 球数
    pub scanned: usize,
    /// 新建的管道数（孤岛或稀疏区域补边）
    pub created: usize,
    /// 加粗的已有管道数
    pub thickened: usize,
}

/// 条目 35③：离线相似补边
///
/// 新球接图只在创建那一刻做一次。之后球会演化（追加内容 → 嵌入 EMA 漂移），
/// 早期是孤岛的球可能已经和某个球高度相似，但没有任何机制回头补这条边。
///
/// 两类操作：
/// - **补边**：余弦 > `offline_pipe_threshold` 且当前无管道 → 建 `w = 余弦 × 0.3`
/// - **加粗**：已有管道但 `effective_thickness < offline_pipe_min` 且余弦 > 0.8
///   → 抬到 `余弦 × 0.3`，防止本该连接的球因长期不流动而断开
///
/// 加粗比补边更保守（0.8 vs 0.7）：已经存在的管道说明当初判定过有关联，
/// 只是因为久不流动衰减了，这时才允许「续上」。
pub async fn similarity_sweep(
    core: &crate::DayuCore,
    storage: &dyn StorageBackend,
) -> Result<SimilaritySweepReport, CoreError> {
    let cfg = &core.config().create;
    let balls = storage
        .list_balls(Some(BallStatus::Active))
        .await?;
    let scanned = balls.len().min(
        core.config()
            .merge
            .offline_max_balls
            .max(1),
    );

    let mut existing: HashMap<(BallId, BallId), Pipe> = HashMap::new();
    for p in storage.list_pipes().await? {
        existing.insert((p.a, p.b), p);
    }

    let now = core.now();
    let mut report = SimilaritySweepReport {
        scanned,
        ..Default::default()
    };
    let mut tx = storage
        .begin_transaction()
        .await?;

    for ball in balls.iter().take(scanned) {
        let hits = match storage
            .search_by_embedding(&ball.embedding, cfg.new_pipe_top_k.max(1) + 1)
            .await
        {
            Ok(hits) => hits,
            // 维度不匹配（切过模型的历史球）：跳过，不阻断整轮补边
            Err(StorageError::DimensionMismatch { .. }) => continue,
            Err(e) => return Err(e.into()),
        };

        for (other_id, cos) in hits {
            if other_id == ball.id {
                continue;
            }
            let cos = f64::from(cos);
            let key = (ball.id.min(other_id), ball.id.max(other_id));

            match existing.get_mut(&key) {
                // 已有管道：只在「衰减到几乎断开」且余弦很高时续上
                Some(pipe) => {
                    if cos > 0.8 && pipe.effective_thickness(now) < cfg.offline_pipe_min {
                        let target = cos * 0.3;
                        if target > pipe.pipe_base_thickness {
                            pipe.pipe_base_thickness = target;
                            pipe.last_flowed = now;
                            tx.upsert_pipe(pipe).await?;
                            report.thickened += 1;
                        }
                    }
                }
                None => {
                    if cos > cfg.offline_pipe_threshold {
                        let pipe = Pipe {
                            id: storage
                                .allocate_pipe_id()
                                .await?,
                            a: key.0,
                            b: key.1,
                            pipe_base_thickness: cos * 0.3,
                            pipe_stability: cfg.ball_stability_init,
                            last_blocked_at: None,
                            blocked_pass_count_stored: 0,
                            last_flowed: now,
                            source: PipeSource::OfflineSimilarity,
                            status: PipeStatus::Active,
                            revision: 0,
                        };
                        tx.upsert_pipe(&pipe).await?;
                        existing.insert(key, pipe);
                        report.created += 1;
                    }
                }
            }
        }
    }

    tx.commit().await?;
    Ok(report)
}

// 参数都是「这次追加」的独立事实（内容/向量/强化量/两个时间常数/时刻），
// 打包成结构体反而让调用方多一层解构，读起来更绕。
#[allow(clippy::too_many_arguments)]
pub async fn absorb_content(
    storage: &dyn StorageBackend,
    target: &Ball,
    content: Content,
    new_embedding: &[f32],
    size: f64,
    beta: f64,
    s_decay: f64,
    now: DateTime<Utc>,
) -> Result<bool, CoreError> {
    if target.status != BallStatus::Active {
        return Ok(false);
    }

    let mut updated = target.clone();
    // 语义中心：新内容并进来，向量要往它靠。不重算的话，这条球永远只代表
    // 第一次记下它的那句说法，后续所有变体都被这句话的向量"代表"。
    // 条目 20：EMA 更新，不是「按强度重新加权平均」。
    // 重新加权会让新内容一次性占满权重（球的语义身份突变），EMA 让它缓慢漂移。
    updated.embedding = ema_embedding(&target.embedding, new_embedding, beta);

    // R2：把本该新建的球当成一个副本
    let virtual_new = Ball {
        ball_stored_size: size.clamp(0.0, target.ball_size_ceiling),
        ..target.clone()
    };
    updated.ball_stored_size = merged_size(&[target, &virtual_new], now, s_decay);

    // R4：按文本去重；重复内容不重复存，但上面的 R2 已经算过这次强化
    let mut tx = storage
        .begin_transaction()
        .await?;
    if !updated
        .content_list
        .iter()
        .any(|c| c.text == content.text)
    {
        updated
            .content_list
            .push(content);
        // 条目 85：溢出不是「丢掉最老的」，而是「把最不常用的收进冷层」
        let (_, removed) = demote_overflow(&mut updated.content_list, updated.content_list_max);
        if !removed.is_empty() {
            tx.append_cold_contents(updated.id, removed)
                .await?;
        }
    }

    // 这次写入就是一次强化，衰减基准跟着刷新
    updated.last_watered = now;

    tx.upsert_ball(&updated).await?;
    tx.commit().await?;
    Ok(true)
}

/// 离线合并一轮的报告
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// 本轮扫描的球数
    pub scanned: usize,
    /// 找到的待合并簇数（连通分量 size ≥ 2）
    pub clusters: usize,
    /// 实际执行的合并次数
    pub merged: usize,
    /// 被合并掉的球总数
    pub balls_removed: usize,
    /// 是否试运行（`dry_run = true` 时只统计不落库）
    pub dry_run: bool,
    /// 最大簇的球数
    ///
    /// 并查集是**传递**的：A~B、B~C 就算 A 与 C 无关也会同簇。链式传播能把
    /// 一片语义不相关的球串成一个大簇，合并后等于把整片记忆揉成一个球。
    /// 这个数字必须被观测，否则收缩率再漂亮也可能是灾难。
    pub max_cluster_size: usize,
    /// 簇大小的 P50 / P90
    pub cluster_size_p50: usize,
    pub cluster_size_p90: usize,
}

/// 并查集：用路径压缩 + 按秩合并，`O(α(n))`
struct UnionFind {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            rank: vec![0; n],
        }
    }

    fn find(&mut self, x: usize) -> usize {
        let mut root = x;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        // 路径压缩
        let mut cur = x;
        while self.parent[cur] != root {
            let next = self.parent[cur];
            self.parent[cur] = root;
            cur = next;
        }
        root
    }

    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            return;
        }
        match self.rank[ra].cmp(&self.rank[rb]) {
            std::cmp::Ordering::Less => self.parent[ra] = rb,
            std::cmp::Ordering::Greater => self.parent[rb] = ra,
            std::cmp::Ordering::Equal => {
                self.parent[rb] = ra;
                self.rank[ra] += 1;
            }
        }
    }
}

/// 离线合并一轮（`docs/13` §6）
///
/// 全库两两比较是 `O(n²)`，不可行。这里用 ANN 邻居建"余弦图"，取连通分量：
/// 与处理顺序无关，结果可复现（贪心会依赖顺序）。
///
/// 单簇一个事务：两簇无关，跨簇原子性没有意义；单簇原子性保证不会出现半个合并。
/// 任一簇失败只记日志，不影响其他簇。
pub async fn sweep(
    storage: &dyn StorageBackend,
    config: &Config,
    now: DateTime<Utc>,
) -> Result<MergeReport, CoreError> {
    let cfg = &config.merge;
    let mut report = MergeReport {
        dry_run: cfg.dry_run,
        ..MergeReport::default()
    };
    if !cfg.offline_enabled {
        return Ok(report);
    }

    let mut balls = storage
        .list_balls(Some(BallStatus::Active))
        .await?;
    if cfg.merge_archived {
        balls.extend(
            storage
                .list_balls(Some(BallStatus::Archived))
                .await?,
        );
    }
    balls.truncate(cfg.offline_max_balls);
    report.scanned = balls.len();
    if balls.len() < 2 {
        return Ok(report);
    }

    let index: HashMap<BallId, usize> = balls
        .iter()
        .enumerate()
        .map(|(i, b)| (b.id, i))
        .collect();
    let mut uf = UnionFind::new(balls.len());

    // 每球取 k 个近邻；多取 1 个是因为最近的往往是它自己
    let k = cfg.offline_neighbor_k.max(1) + 1;
    for (i, ball) in balls.iter().enumerate() {
        let hits = match storage
            .search_by_embedding(&ball.embedding, k)
            .await
        {
            Ok(hits) => hits,
            // 维度不匹配（切过模型）：整轮放弃，否则每个球都报一次同样的错
            Err(StorageError::DimensionMismatch { .. }) => {
                tracing::warn!("离线合并跳过：库内向量维度与当前嵌入模型不一致");
                return Ok(report);
            }
            Err(e) => return Err(e.into()),
        };
        for (nid, sim) in hits {
            if f64::from(sim) < cfg.offline_threshold {
                continue;
            }
            if let Some(&j) = index.get(&nid)
                && i != j
            {
                uf.union(i, j);
            }
        }
    }

    let mut clusters: HashMap<usize, Vec<Ball>> = HashMap::new();
    for (i, ball) in balls.into_iter().enumerate() {
        clusters
            .entry(uf.find(i))
            .or_default()
            .push(ball);
    }

    let mut sizes: Vec<usize> = clusters
        .values()
        .map(|c| c.len())
        .filter(|n| *n >= 2)
        .collect();
    sizes.sort_unstable();
    report.max_cluster_size = sizes
        .last()
        .copied()
        .unwrap_or(0);
    if !sizes.is_empty() {
        report.cluster_size_p50 = sizes[sizes.len() / 2];
        report.cluster_size_p90 = sizes[(sizes.len() * 9 / 10).min(sizes.len() - 1)];
    }

    let mut merges = 0;
    for cluster in clusters.into_values() {
        if cluster.len() < 2 {
            continue;
        }
        report.clusters += 1;
        if cfg.dry_run {
            continue;
        }
        if merges >= cfg.offline_max_merges {
            break;
        }
        match merge_cluster(storage, &cluster, config, now).await {
            Ok(Some(outcome)) => {
                merges += 1;
                report.merged += 1;
                report.balls_removed += outcome.merged_ids.len();
                tracing::info!(
                    keep = outcome.keep_id.0,
                    removed = outcome.merged_ids.len(),
                    size_before = outcome.size_before,
                    size_after = outcome.size_after,
                    "离线合并完成"
                );
            }
            Ok(None) => {}
            Err(e) => {
                // 单簇失败不影响其他簇
                tracing::warn!(
                    ball_count = cluster.len(),
                    error = %e,
                    "离线合并单簇失败，跳过"
                );
            }
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayu_domain::types::{ContentEncoding, ContentId, PipeId, TurnId};
    use dayu_storage::testing::{seed, temp_store};
    use proptest::prelude::*;

    fn ball(id: u64, size: f64) -> Ball {
        Ball {
            id: BallId(id),
            embedding: vec![0.1; 8],
            ball_stored_size: size,
            ball_size_ceiling: 10.0,
            content_list: vec![],
            content_list_max: 5,
            last_watered: Utc::now(),
            ball_stability: 7.0,
            lit_count: 0,
            status: BallStatus::Active,
            domain: None,
            created_at: Utc::now(),
            schema_version: 1,
            revision: 0,
        }
    }

    #[test]
    fn merged_size_is_bounded_and_monotonic() {
        let now = Utc::now();
        let cases: Vec<Vec<f64>> =
            vec![vec![5.0, 5.0], vec![5.0, 5.0, 5.0, 5.0], vec![1.0, 2.0, 3.0], vec![10.0, 10.0], vec![0.1, 9.9]];
        for sizes in cases {
            let balls: Vec<Ball> = sizes
                .iter()
                .enumerate()
                .map(|(i, s)| ball(i as u64 + 1, *s))
                .collect();
            let refs: Vec<&Ball> = balls.iter().collect();
            let merged = merged_size(&refs, now, 0.0);
            let max = sizes
                .iter()
                .copied()
                .fold(f64::MIN, f64::max);

            assert!(merged <= 10.0 + 1e-9, "有界失败: {sizes:?} -> {merged}");
            assert!(merged >= max - 1e-9, "单调失败: {sizes:?} -> {merged}");
        }
    }

    #[test]
    fn merged_size_uses_remaining_space_product_not_sum() {
        let now = Utc::now();
        let balls = [ball(1, 5.0), ball(2, 5.0)];
        let refs: Vec<&Ball> = balls.iter().collect();
        // C=10：10 × (1 - 0.5×0.5) = 7.5
        assert!((merged_size(&refs, now, 0.0) - 7.5).abs() < 1e-9);
    }

    #[test]
    fn merged_size_is_order_independent() {
        let now = Utc::now();
        let a = [ball(1, 1.0), ball(2, 2.0), ball(3, 3.0)];
        let b = [ball(3, 3.0), ball(1, 1.0), ball(2, 2.0)];
        let ra: Vec<&Ball> = a.iter().collect();
        let rb: Vec<&Ball> = b.iter().collect();
        assert!((merged_size(&ra, now, 0.0) - merged_size(&rb, now, 0.0)).abs() < 1e-12);
    }

    #[test]
    fn keeper_is_largest_then_smallest_id() {
        let now = Utc::now();
        let balls = [ball(3, 2.0), ball(7, 8.0), ball(5, 8.0)];
        let refs: Vec<&Ball> = balls.iter().collect();
        // size 相同（8.0）时取 id 小的 5
        assert_eq!(pick_keeper(&refs, now, 0.0).id, BallId(5));
    }

    #[test]
    fn contents_are_deduped_and_fifo_trimmed() {
        let mut keep = ball(1, 1.0);
        keep.content_list_max = 2;
        keep.content_list.push(Content {
            id: dayu_domain::types::ContentId(1),
            text: "A".into(),
            encoding: dayu_domain::types::ContentEncoding::Raw,
            source: dayu_domain::types::TurnId("t1".into()),
            injected_count: 0,
            status: dayu_domain::types::ContentStatus::Active,
            created_at: Some(chrono::Utc::now()),
        });

        let mut d1 = ball(2, 1.0);
        d1.content_list.push(Content {
            id: dayu_domain::types::ContentId(2),
            text: "A".into(), // 与保留球重复，应被去重
            encoding: dayu_domain::types::ContentEncoding::Raw,
            source: dayu_domain::types::TurnId("t2".into()),
            injected_count: 0,
            status: dayu_domain::types::ContentStatus::Active,
            created_at: Some(chrono::Utc::now()),
        });
        d1.content_list.push(Content {
            id: dayu_domain::types::ContentId(3),
            text: "B".into(),
            encoding: dayu_domain::types::ContentEncoding::Raw,
            source: dayu_domain::types::TurnId("t3".into()),
            injected_count: 0,
            status: dayu_domain::types::ContentStatus::Active,
            created_at: Some(chrono::Utc::now()),
        });

        let dupes = vec![&d1];
        let (list, added, dropped, _) = merge_contents(&keep, &dupes);
        assert_eq!(added, 1, "只有 B 是新的");
        assert_eq!(list.len(), 2);
        assert_eq!(dropped, 0);

        // 再塞一条超过上限 → 最旧的 A 被丢
        let mut d2 = ball(3, 1.0);
        d2.content_list.push(Content {
            id: dayu_domain::types::ContentId(4),
            text: "C".into(),
            encoding: dayu_domain::types::ContentEncoding::Raw,
            source: dayu_domain::types::TurnId("t4".into()),
            injected_count: 0,
            status: dayu_domain::types::ContentStatus::Active,
            created_at: Some(chrono::Utc::now()),
        });
        let (list, _, dropped, _) = merge_contents(&keep, &[&d1, &d2]);
        assert_eq!(dropped, 1);
        // 条目 85：溢出不是丢弃，是把最不常用的收进冷层——内容还在，只是不再 Active
        assert_eq!(list.len(), 3, "内容不物理移除");
        let a = list
            .iter()
            .find(|c| c.text == "A")
            .expect("A 应仍在列表里");
        assert_eq!(a.status, dayu_domain::types::ContentStatus::Evicted, "A 注入次数最低，应被淘汰进冷层");
        assert_eq!(
            list.iter()
                .filter(|c| c.status == dayu_domain::types::ContentStatus::Active)
                .count(),
            2
        );
    }

    #[test]
    fn edges_map_onto_keeper_and_take_max() {
        let keep = BallId(1);
        let cluster: HashSet<BallId> = [BallId(1), BallId(2)]
            .into_iter()
            .collect();

        let mut p_inner = sample_pipe(1, 1, 2, 0.9); // 簇内，应丢弃
        p_inner.a = BallId(1);
        p_inner.b = BallId(2);

        let mut p_keep = sample_pipe(2, 1, 9, 0.3);
        p_keep.a = BallId(1);
        p_keep.b = BallId(9);

        let mut p_dupe = sample_pipe(3, 2, 9, 0.8);
        p_dupe.a = BallId(2);
        p_dupe.b = BallId(9);

        let pipes = vec![p_inner, p_keep, p_dupe];
        let (weights, _sources, dropped) = merge_edges(&cluster, keep, &pipes);

        assert_eq!(dropped, 1, "簇内边应丢弃");
        assert_eq!(weights.len(), 1);
        let key = if BallId(1) < BallId(9) { (BallId(1), BallId(9)) } else { (BallId(9), BallId(1)) };
        assert!((weights[&key] - 0.8).abs() < 1e-9, "同一条边取较大 w");
    }

    fn with_content(id: u64, size: f64, texts: &[&str]) -> Ball {
        let mut b = ball(id, size);
        b.content_list = texts
            .iter()
            .enumerate()
            .map(|(i, t)| Content {
                id: ContentId(id * 100 + i as u64),
                text: (*t).to_string(),
                encoding: ContentEncoding::Raw,
                source: TurnId(format!("t{id}")),
                injected_count: 0,
                status: dayu_domain::types::ContentStatus::Active,
                created_at: Some(chrono::Utc::now()),
            })
            .collect();
        b
    }

    #[tokio::test]
    async fn merge_cluster_deletes_dupes_and_reconnects_edges() {
        let store = temp_store();
        let config = dayu_testkit::sample_config();
        let now = Utc::now();

        let a = with_content(1, 8.0, &["用户用 Rust 写服务"]);
        let b = with_content(2, 4.0, &["用户喜欢 Rust"]);
        let c = with_content(3, 1.0, &["用户用 Rust 写服务"]); // 与 a 内容重复
        let n = ball(9, 1.0);

        seed(
            &store,
            vec![a.clone(), b.clone(), c.clone(), n],
            vec![
                sample_pipe(1, 1, 2, 0.5), // 簇内 → 丢弃
                sample_pipe(2, 1, 9, 0.3), // 保留球原有边
                sample_pipe(3, 2, 9, 0.8), // 从属球的边，w 更大 → 抬到 0.8
                sample_pipe(4, 3, 9, 0.6), // 从属球的边，w 更小 → 不降
            ],
        )
        .await;

        let outcome = merge_cluster(&store, &[a.clone(), b, c], &config, now)
            .await
            .unwrap()
            .expect("3 个 Active 球应能合并");

        assert_eq!(outcome.keep_id, BallId(1), "保留 size_effective 最大的球");
        assert_eq!(outcome.merged_ids.len(), 2);
        assert_eq!(outcome.pipes_dropped, 1, "簇内边 1-2 丢弃");
        assert_eq!(outcome.pipes_strengthened, 1, "1-9 从 0.3 抬到 0.8");

        // R6：从属球物理删除
        assert!(
            store
                .get_ball(BallId(2))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .get_ball(BallId(3))
                .await
                .unwrap()
                .is_none()
        );

        // R2：size = 10 × (1 - 0.2×0.6×0.9)
        let keeper = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert!(
            (keeper.ball_stored_size - 8.92).abs() < 1e-6,
            "合并后 size 应为 8.92，实际 {}",
            keeper.ball_stored_size
        );

        // R4：内容去重后 2 条（"用户用 Rust 写服务" + "用户喜欢 Rust"）
        assert_eq!(keeper.content_list.len(), 2);
        assert_eq!(outcome.contents_added, 1);

        // 语义中心：三个球的 embedding 相同（vec![0.1; 8]），加权平均后仍应
        // 归一化到单位长度——不归一化会让下游余弦计算失真
        let norm = keeper
            .embedding
            .iter()
            .map(|x| x * x)
            .sum::<f32>()
            .sqrt();
        assert!((norm - 1.0).abs() < 1e-5, "合并后向量应归一化，实际 {norm}");

        // R3：保留球只剩一条到 9 的边，w = 0.8
        let sub = store
            .load_subgraph(&[BallId(1)], 1)
            .await
            .unwrap();
        let to_n: Vec<&Pipe> = sub
            .pipes
            .iter()
            .filter(|p| p.a == BallId(1) && p.b == BallId(9) || p.a == BallId(9) && p.b == BallId(1))
            .collect();
        assert_eq!(to_n.len(), 1, "多条边映射到同一条边，应合并为一条");
        assert!((to_n[0].pipe_base_thickness - 0.8).abs() < 1e-9);
    }

    #[tokio::test]
    async fn merge_cluster_skips_non_active_and_small_clusters() {
        let store = temp_store();
        let config = dayu_testkit::sample_config();
        let now = Utc::now();

        let mut archived = ball(2, 9.0);
        archived.status = BallStatus::Archived;
        seed(&store, vec![ball(1, 1.0), archived], vec![]).await;

        assert!(
            merge_cluster(&store, &[ball(1, 1.0)], &config, now)
                .await
                .unwrap()
                .is_none(),
            "单个球不合并"
        );

        let a = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        let b = store
            .get_ball(BallId(2))
            .await
            .unwrap()
            .unwrap();
        assert!(
            merge_cluster(&store, &[a, b], &config, now)
                .await
                .unwrap()
                .is_none(),
            "只剩 1 个 Active 球时不合并"
        );
        assert!(
            store
                .get_ball(BallId(2))
                .await
                .unwrap()
                .is_some(),
            "Archived 球不能被吞"
        );
    }

    /// 条目 35③：离线相似补边 —— 孤岛补一条、第二轮幂等
    #[tokio::test]
    async fn similarity_sweep_links_orphans_once() {
        let store = temp_store();
        let core = dayu_core_test_core();

        let mut a = vec![0.0f32; 512];
        a[0] = 1.0;
        let mut b = vec![0.0f32; 512];
        b[0] = 0.92;
        b[1] = 0.39; // 与 a 余弦 ≈ 0.92 > offline_pipe_threshold(0.7)

        seed(
            &store,
            vec![
                dayu_testkit::sample_ball_with_content(1, 1.0, a, &["孤岛一"]),
                dayu_testkit::sample_ball_with_content(2, 1.0, b, &["孤岛二"]),
            ],
            vec![],
        )
        .await;
        assert!(
            store
                .list_pipes()
                .await
                .unwrap()
                .is_empty()
        );

        let r = core
            .similarity_sweep(&store)
            .await
            .unwrap();
        assert_eq!(r.created, 1, "两个孤岛余弦 0.92 应补一条边");

        let pipes = store
            .list_pipes()
            .await
            .unwrap();
        assert_eq!(pipes.len(), 1);
        assert_eq!(pipes[0].source, PipeSource::OfflineSimilarity);
        assert!(
            (pipes[0].pipe_base_thickness - 0.92 * 0.3).abs() < 0.01,
            "w 应为 余弦 × 0.3，实际 {}",
            pipes[0].pipe_base_thickness
        );

        let again = core
            .similarity_sweep(&store)
            .await
            .unwrap();
        assert_eq!(again.created, 0, "已有管道时不该重复补边");
        assert_eq!(again.thickened, 0, "新鲜管道不该被加粗");
    }

    #[tokio::test]
    async fn write_path_absorbs_duplicate_instead_of_creating() {
        let store = temp_store();
        let core = dayu_core_test_core();
        let emb = vec![0.6_f32; 8];

        seed(&store, vec![dayu_testkit::sample_ball_with_content(1, 8.0, emb.clone(), &["用户喜欢 Rust"])], vec![])
            .await;

        let id = core
            .create_ball(&store, "用户喜欢用 Rust 编程", &emb)
            .await
            .unwrap();

        assert_eq!(id, BallId(1), "余弦 1.0 应被兜底合并进已有球");
        assert_eq!(
            store
                .list_balls(None)
                .await
                .unwrap()
                .len(),
            1
        );

        let ball = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ball.content_list.len(), 2, "新内容追加进 content_list");
        // 条目 16：兜底合并的强化量 = 显著性 × size_init_factor = 1.0 × 0.5 = 0.5
        // （不叠加 size_init_min——已有球不需要「保底可扩散」）
        // R2 合并：10 × (1 - (1 - 8/10) × (1 - 0.5/10)) = 8.1
        assert!((ball.ball_stored_size - 8.1).abs() < 1e-6, "size 应为 8.1，实际 {}", ball.ball_stored_size);
    }

    #[tokio::test]
    async fn write_path_creates_new_ball_when_dissimilar() {
        let store = temp_store();
        let core = dayu_core_test_core();
        let mut a = vec![0.0_f32; 8];
        a[0] = 1.0;
        let mut b = vec![0.0_f32; 8];
        b[1] = 1.0;

        seed(&store, vec![dayu_testkit::sample_ball_with_content(1, 1.0, a.clone(), &["A"])], vec![]).await;

        let id = core
            .create_ball(&store, "B", &b)
            .await
            .unwrap();
        assert_ne!(id, BallId(1), "正交向量不应合并");
        assert_eq!(
            store
                .list_balls(None)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn write_path_skips_non_active_ball() {
        let store = temp_store();
        let core = dayu_core_test_core();
        let emb = vec![0.6_f32; 8];

        let mut archived = dayu_testkit::sample_ball_with_content(1, 8.0, emb.clone(), &["已归档"]);
        archived.status = BallStatus::Archived;
        seed(&store, vec![archived], vec![]).await;

        let id = core
            .create_ball(&store, "新内容", &emb)
            .await
            .unwrap();
        assert_ne!(id, BallId(1), "归档球不接收新内容");
        assert_eq!(
            store
                .list_balls(None)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    /// 测试用 DayuCore：默认配置 + mock 嵌入后端
    fn dayu_core_test_core() -> crate::DayuCore {
        crate::DayuCore::new(
            std::sync::Arc::new(Config::default()),
            std::sync::Arc::new(dayu_embedding::TestEmbeddingBackend::new(8)),
        )
        .expect("构造测试 DayuCore 失败")
    }

    /// 三个球：A-B 与 B-C 余弦 0.95，A-C 只有 0.805。
    /// 并查集应把它们连成一个簇——贪心按余弦降序也能连，但顺序一变结果就变。
    fn transitive_cluster() -> Vec<Ball> {
        vec![
            dayu_testkit::sample_ball_with_content(1, 5.0, vec![1.0, 0.0], &["A"]),
            dayu_testkit::sample_ball_with_content(2, 3.0, vec![0.95, 0.3122], &["B"]),
            dayu_testkit::sample_ball_with_content(3, 2.0, vec![0.805, 0.593], &["C"]),
        ]
    }

    #[tokio::test]
    async fn sweep_merges_transitive_cluster() {
        let store = temp_store();
        let config = Config::default();
        seed(&store, transitive_cluster(), vec![]).await;

        let report = sweep(&store, &config, Utc::now())
            .await
            .unwrap();
        assert_eq!(report.scanned, 3);
        assert_eq!(report.clusters, 1, "传递相似应归为同一簇");
        assert_eq!(report.merged, 1);
        assert_eq!(report.balls_removed, 2);
        assert_eq!(
            store
                .list_balls(None)
                .await
                .unwrap()
                .len(),
            1
        );

        // 保留 size 最大的 A，三条内容都在
        let ball = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ball.content_list.len(), 3);
    }

    #[tokio::test]
    async fn sweep_dry_run_only_counts() {
        let store = temp_store();
        let mut config = Config::default();
        config.merge.dry_run = true;
        seed(&store, transitive_cluster(), vec![]).await;

        let report = sweep(&store, &config, Utc::now())
            .await
            .unwrap();
        assert!(report.dry_run);
        assert_eq!(report.clusters, 1);
        assert_eq!(report.merged, 0);
        assert_eq!(report.balls_removed, 0);
        assert_eq!(
            store
                .list_balls(None)
                .await
                .unwrap()
                .len(),
            3,
            "试运行不落库"
        );
    }

    #[tokio::test]
    async fn sweep_ignores_pairs_below_threshold() {
        let store = temp_store();
        let config = Config::default();
        // A 与 C 余弦 0.805 < 0.88
        seed(
            &store,
            vec![
                dayu_testkit::sample_ball_with_content(1, 5.0, vec![1.0, 0.0], &["A"]),
                dayu_testkit::sample_ball_with_content(2, 2.0, vec![0.805, 0.593], &["C"]),
            ],
            vec![],
        )
        .await;

        let report = sweep(&store, &config, Utc::now())
            .await
            .unwrap();
        assert_eq!(report.clusters, 0);
        assert_eq!(
            store
                .list_balls(None)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn sweep_respects_max_merges() {
        let store = temp_store();
        let mut config = Config::default();
        config.merge.offline_max_merges = 1;

        // 两个互不相干的簇：(1,2) 与 (3,4)
        seed(
            &store,
            vec![
                dayu_testkit::sample_ball_with_content(1, 5.0, vec![1.0, 0.0], &["A"]),
                dayu_testkit::sample_ball_with_content(2, 3.0, vec![1.0, 0.0], &["B"]),
                dayu_testkit::sample_ball_with_content(3, 5.0, vec![0.0, 1.0], &["C"]),
                dayu_testkit::sample_ball_with_content(4, 3.0, vec![0.0, 1.0], &["D"]),
            ],
            vec![],
        )
        .await;

        let report = sweep(&store, &config, Utc::now())
            .await
            .unwrap();
        assert_eq!(report.clusters, 2);
        assert_eq!(report.merged, 1, "达到 offline_max_merges 后停止");
        assert_eq!(
            store
                .list_balls(None)
                .await
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn blend_embedding_is_unit_length_and_weighted() {
        // 两条正交向量，强度 3:1 → 结果偏向强的那个
        let a = [1.0_f32, 0.0];
        let b = [0.0_f32, 1.0];
        let out = blend_embedding(&[(&a, 3.0), (&b, 1.0)]);

        let norm = out
            .iter()
            .map(|x| x * x)
            .sum::<f32>()
            .sqrt();
        assert!((norm - 1.0).abs() < 1e-6, "必须归一化，实际模长 {norm}");
        assert!(out[0] > out[1], "强度大的向量权重应更大");
        // 3:1 加权后是 (0.75, 0.25)，归一化 → (0.9487, 0.3162)
        assert!((out[0] - 0.9487).abs() < 1e-3);
    }

    #[test]
    fn blend_embedding_falls_back_on_dimension_mismatch() {
        let a = [1.0_f32, 0.0, 0.0];
        let b = [1.0_f32, 0.0];
        let out = blend_embedding(&[(&a, 1.0), (&b, 1.0)]);
        assert_eq!(out, vec![1.0, 0.0, 0.0], "维度不一致时不混合");
    }

    #[test]
    fn blend_embedding_single_item_is_normalized_copy() {
        let a = [3.0_f32, 4.0];
        let out = blend_embedding(&[(&a, 1.0)]);
        assert!((out[0] - 0.6).abs() < 1e-6);
        assert!((out[1] - 0.8).abs() < 1e-6);
    }

    // ============================================================
    // 第一层：物理不变量（docs/07 §1）
    //
    // 手写用例只能证明「这几组输入没问题」，证明不了「任意输入都没问题」。
    // 合并是对任意 size 组合做的代数运算，正是属性测试该管的地方。
    // ============================================================

    proptest! {
        /// 不变量 1 + 2：任意 size 组合，合并结果有界且不削弱记忆
        #[test]
        fn prop_merged_size_is_bounded_and_monotonic(
            sizes in prop::collection::vec(0.0f64..=10.0, 2..=20)
        ) {
            let now = Utc::now();
            let balls: Vec<Ball> = sizes
                .iter()
                .enumerate()
                .map(|(i, s)| ball(i as u64 + 1, *s))
                .collect();
            let refs: Vec<&Ball> = balls.iter().collect();
            let merged = merged_size(&refs, now, 0.0);

            let max = sizes.iter().copied().fold(f64::MIN, f64::max);
            prop_assert!(merged.is_finite(), "合并结果必须是有限值: {merged}");
            prop_assert!(merged <= 10.0 + 1e-9, "有界失败: {sizes:?} -> {merged}");
            prop_assert!(merged >= max - 1e-9, "单调失败: {sizes:?} -> {merged}");
            prop_assert!(merged >= 0.0, "非负失败: {sizes:?} -> {merged}");
        }

        /// 不变量 7：任意 size 组合 + 任意顺序，结果相同（可交换）
        #[test]
        fn prop_merged_size_is_order_independent(
            sizes in prop::collection::vec(0.0f64..=10.0, 2..=20),
            seed in any::<u64>(),
        ) {
            let now = Utc::now();
            let forward: Vec<Ball> = sizes
                .iter()
                .enumerate()
                .map(|(i, s)| ball(i as u64 + 1, *s))
                .collect();

            // 确定性洗牌（seed 驱动），避免引入 rand 依赖
            let mut order: Vec<usize> = (0..forward.len()).collect();
            let mut x = seed | 1;
            for i in (1..order.len()).rev() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                order.swap(i, (x as usize) % (i + 1));
            }
            let shuffled: Vec<Ball> = order.iter().map(|&i| forward[i].clone()).collect();

            let ra: Vec<&Ball> = forward.iter().collect();
            let rb: Vec<&Ball> = shuffled.iter().collect();
            let (a, b) = (merged_size(&ra, now, 0.0), merged_size(&rb, now, 0.0));
            prop_assert!((a - b).abs() < 1e-9, "顺序无关失败: {a} vs {b}, sizes={sizes:?}");
        }

        /// 不变量 3：任意 w 组合，同一条边取最大值且不越界
        #[test]
        fn prop_pipe_weight_is_max_and_bounded(
            ws in prop::collection::vec(0.0f64..=2.0, 2..=10)
        ) {
            let keep = BallId(1);
            // 簇 = {1, 2, …, ws.len()+1}，第 i 条边从簇内球 i+2 连到同一个外部球 99
            let cluster: HashSet<BallId> = std::iter::once(keep)
                .chain((2..=(ws.len() as u64 + 1)).map(BallId))
                .collect();
            let pipes: Vec<Pipe> = ws
                .iter()
                .enumerate()
                .map(|(i, w)| sample_pipe(i as u64 + 1, i as u64 + 2, 99, *w))
                .collect();

            let (weights, _sources, _dropped) = merge_edges(&cluster, keep, &pipes);
            let key = (BallId(1), BallId(99));
            let got = weights[&key];
            let want = ws.iter().copied().fold(f64::MIN, f64::max);

            prop_assert!((got - want).abs() < 1e-9, "应取最大值: {got} vs {want}, ws={ws:?}");
            prop_assert!(got >= 0.0, "粗细不能为负: {got}");
            prop_assert!(weights.len() == 1, "所有边应合并成一条");
        }

        /// 语义中心：任意向量组合，结果必须是单位向量（或维度不一致时原样返回）
        #[test]
        fn prop_blend_embedding_is_unit_length(
            vecs in prop::collection::vec(prop::collection::vec(-1.0f32..=1.0, 4..=4), 1..=8),
            weights in prop::collection::vec(0.0f64..=10.0, 1..=8),
        ) {
            let n = vecs.len().min(weights.len());
            let items: Vec<(&[f32], f64)> = (0..n)
                .map(|i| (vecs[i].as_slice(), weights[i]))
                .collect();
            let out = blend_embedding(&items);

            prop_assert_eq!(out.len(), 4);
            let norm = out.iter().map(|x| x * x).sum::<f32>().sqrt();
            // 全零向量没有方向，归一化被跳过，模长为 0 是合法的
            let all_zero = vecs[..n].iter().all(|v| v.iter().all(|x| *x == 0.0));
            if !all_zero {
                prop_assert!((norm - 1.0).abs() < 1e-5, "必须归一化: norm={norm}");
            }
        }
    }

    /// 不变量 6：幂等——同一批球再跑一次不产生新合并
    ///
    /// 这条同时验证「球真的被删了」和「边没留残骸」：如果删得不干净，
    /// 第二轮还会找到同一个簇。
    #[tokio::test]
    async fn sweep_is_idempotent() {
        let store = temp_store();
        let config = Config::default();
        seed(&store, transitive_cluster(), vec![]).await;

        let first = sweep(&store, &config, Utc::now())
            .await
            .unwrap();
        assert_eq!(first.merged, 1);

        let second = sweep(&store, &config, Utc::now())
            .await
            .unwrap();
        assert_eq!(second.clusters, 0, "第一轮已合并干净，第二轮不该再有簇");
        assert_eq!(second.merged, 0);
        assert_eq!(second.balls_removed, 0);
        assert_eq!(
            store
                .list_balls(None)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    fn sample_pipe(id: u64, a: u64, b: u64, w: f64) -> Pipe {
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        Pipe {
            id: PipeId(id),
            a: BallId(lo),
            b: BallId(hi),
            pipe_base_thickness: w,
            pipe_stability: 3.0,
            last_blocked_at: None,
            blocked_pass_count_stored: 0,
            last_flowed: Utc::now(),
            source: PipeSource::Manual,
            status: PipeStatus::Active,
            revision: 0,
        }
    }
}
