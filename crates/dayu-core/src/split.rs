//! 球分裂（`docs/01` 条目 42）：合并的逆操作
//!
//! 合并把「语义相近且管道很粗」的球收敛成一个；分裂处理相反的情况——
//! 一个球里塞了**语义上并不相干**的几条内容，说明它当初被错误地合并了。
//!
//! 判据是簇内内聚度：对球下所有 active 内容重新嵌入、两两算余弦，
//! 若存在明显分离的子簇，就把它拆开。

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use dayu_domain::error::CoreError;
use dayu_domain::traits::{EmbeddingBackend, StorageBackend};
use dayu_domain::types::*;

/// 分裂结果
#[derive(Clone, Debug)]
pub struct SplitOutcome {
    /// 原球 id（保留最大簇）
    pub kept: BallId,
    /// 新拆出的球
    pub created: Vec<BallId>,
    /// 簇数量
    pub clusters: usize,
    /// 审计日志 id
    pub log_id: uuid::Uuid,
}

/// 尝试分裂一个球
///
/// 两个判据全部来自 `config.split`（条目 63），不写死也不由调用方传：
/// 1. active 内容条数 ≥ `min_contents`——太少是噪声，不是混了多个方向
/// 2. 内聚度（两两平均余弦）< `cohesion_threshold`——语义还集中就不该拆
///
/// 通过判据后再用 `cluster_threshold` 聚类，聚不出 ≥2 簇同样不拆。
/// 拆不开返回 `Ok(None)`。
pub async fn split_ball(
    config: &Config,
    storage: &dyn StorageBackend,
    backend: &dyn EmbeddingBackend,
    ball_id: BallId,
    now: DateTime<Utc>,
) -> Result<Option<SplitOutcome>, CoreError> {
    let Some(ball) = storage
        .get_ball(ball_id)
        .await?
    else {
        return Ok(None);
    };
    let contents: Vec<Content> = ball
        .content_list
        .iter()
        .filter(|c| c.status == ContentStatus::Active)
        .cloned()
        .collect();
    // 条目 63：内容条数太少不分裂——两条内容的内聚度只有一对余弦，
    // 噪声就能让它低于阈值
    if contents.len() < config.split.min_contents {
        return Ok(None);
    }

    // 内容没有自己的嵌入字段，分裂时必须重新算——这也是分裂比合并贵的原因
    let mut embeddings: Vec<Vec<f32>> = Vec::with_capacity(contents.len());
    for c in &contents {
        embeddings.push(backend.embed(&c.text).await?);
    }

    // 条目 63：内聚度还高不分裂（语义还集中，没到该拆的时候）
    let cohesion_before = cohesion(&embeddings);
    if cohesion_before >= config.split.cohesion_threshold {
        return Ok(None);
    }

    let cluster_threshold = config.split.cluster_threshold;
    let clusters = cluster_by_similarity(&embeddings, cluster_threshold);
    if clusters.len() < 2 {
        return Ok(None);
    }

    let mut tx = storage
        .begin_transaction()
        .await?;
    let total = contents.len() as f64;

    // 保留最大簇（减少写入量，也让原球 id 继续可用）
    let (keep_idx, _) = clusters
        .iter()
        .enumerate()
        .max_by_key(|(_, ids)| ids.len())
        .expect("[SPLIT] 至少一个簇");
    let keep_ids = clusters[keep_idx].clone();

    let mut updated = ball.clone();
    updated.content_list = keep_ids
        .iter()
        .map(|i| contents[*i].clone())
        .collect();
    // 条目 89 的对称操作：强度按内容数占比分到各簇，总量守恒
    updated.ball_stored_size =
        (ball.ball_stored_size * keep_ids.len() as f64 / total).clamp(0.0, ball.ball_size_ceiling);
    tx.upsert_ball(&updated).await?;

    let mut created = Vec::new();
    for (idx, ids) in clusters.iter().enumerate() {
        if idx == keep_idx {
            continue;
        }
        let new_id = storage
            .allocate_ball_id()
            .await?;
        let centroid = normalize(&mean_vector(
            &ids.iter()
                .map(|i| &embeddings[*i])
                .collect::<Vec<_>>(),
        ));
        let mut nb = ball.clone();
        nb.id = new_id;
        nb.embedding = centroid.clone();
        nb.content_list = ids
            .iter()
            .map(|i| contents[*i].clone())
            .collect();
        nb.ball_stored_size = (ball.ball_stored_size * ids.len() as f64 / total).clamp(0.0, ball.ball_size_ceiling);
        nb.created_at = now;
        nb.last_watered = now;
        nb.status = BallStatus::Active;
        tx.upsert_ball(&nb).await?;

        // 簇之间建一条弱管道：它们曾经被当成同一个球，说明有关联，
        // 只是关联不足以维持合并。w 取两簇质心余弦 × 0.3（与离线补边同构）。
        let w = f64::from(dayu_domain::math::cosine_similarity(&centroid, &updated.embedding).unwrap_or(0.0)) * 0.3;
        if w > 0.0 {
            let pipe = Pipe {
                id: storage
                    .allocate_pipe_id()
                    .await?,
                a: new_id.min(ball_id),
                b: new_id.max(ball_id),
                pipe_base_thickness: w,
                pipe_stability: config
                    .create
                    .ball_stability_init,
                last_blocked_at: None,
                blocked_pass_count_stored: 0,
                last_flowed: now,
                source: PipeSource::OfflineSimilarity,
                status: PipeStatus::Active,
                revision: 0,
            };
            tx.upsert_pipe(&pipe).await?;
        }
        created.push(new_id);
    }

    let log = CorrectionLog {
        id: uuid::Uuid::new_v4(),
        target_type: "ball".into(),
        target_id: ball_id.0.to_string(),
        correction_type: CorrectionType::SplitBall,
        old_value: serde_json::to_value(&ball).unwrap_or(serde_json::Value::Null),
        new_value: serde_json::json!({
            "kept": ball_id.0,
            "created": created.iter().map(|b| b.0).collect::<Vec<_>>(),
            "clusters": clusters.len(),
        }),
        source: "offline_consolidation".into(),
        reason: format!(
            "簇内内聚度不足：{} 条内容分成 {} 簇（内聚度 {cohesion_before:.3} < {:.2}，聚类阈值 {cluster_threshold:.2}）",
            contents.len(),
            clusters.len(),
            config.split.cohesion_threshold,
        ),
        timestamp: now,
        reversible: false,
    };
    let log_id = log.id;
    tx.append_correction_log(log)
        .await?;
    tx.commit().await?;

    tracing::info!(ball_id = ball_id.0, clusters = clusters.len(), created = created.len(), "球已分裂");
    Ok(Some(SplitOutcome {
        kept: ball_id,
        created,
        clusters: clusters.len(),
        log_id,
    }))
}

/// 内聚度：所有内容对余弦的平均
///
/// 条目 63 的判据。n 条内容有 n(n-1)/2 对，全部取平均——
/// 不用「与球心的平均距离」：球心本身是内容的平均，和它的距离
/// 会被离群点拉偏，而两两平均对「几条内容各说各的」更敏感。
pub fn cohesion(vectors: &[Vec<f32>]) -> f64 {
    if vectors.len() < 2 {
        return 1.0;
    }
    let mut sum = 0.0;
    let mut pairs = 0usize;
    for i in 0..vectors.len() {
        for j in (i + 1)..vectors.len() {
            sum += f64::from(dayu_domain::math::cosine_similarity(&vectors[i], &vectors[j]).unwrap_or(0.0));
            pairs += 1;
        }
    }
    sum / pairs as f64
}

/// 贪心聚类：按余弦阈值把内容分组
///
/// 为什么不用 k-means：k 需要预先指定，而「这个球该拆成几个」正是要回答的问题。
/// 贪心 + 阈值让簇数由数据决定。
fn cluster_by_similarity(embeddings: &[Vec<f32>], threshold: f64) -> Vec<Vec<usize>> {
    let mut assigned = vec![false; embeddings.len()];
    let mut clusters: Vec<Vec<usize>> = Vec::new();

    for i in 0..embeddings.len() {
        if assigned[i] {
            continue;
        }
        assigned[i] = true;
        let mut cluster = vec![i];
        for j in (i + 1)..embeddings.len() {
            if assigned[j] {
                continue;
            }
            let sim = dayu_domain::math::cosine_similarity(&embeddings[i], &embeddings[j]).unwrap_or(0.0);
            if f64::from(sim) >= threshold {
                assigned[j] = true;
                cluster.push(j);
            }
        }
        clusters.push(cluster);
    }
    clusters
}

fn mean_vector(vecs: &[&Vec<f32>]) -> Vec<f32> {
    if vecs.is_empty() {
        return Vec::new();
    }
    let dim = vecs[0].len();
    let mut out = vec![0.0f32; dim];
    for v in vecs {
        if v.len() != dim {
            continue;
        }
        for (o, x) in out.iter_mut().zip(v.iter()) {
            *o += x;
        }
    }
    let n = vecs.len() as f32;
    out.iter_mut()
        .for_each(|o| *o /= n);
    out
}

fn normalize(v: &[f32]) -> Vec<f32> {
    let norm = v
        .iter()
        .map(|x| x * x)
        .sum::<f32>()
        .sqrt();
    if norm <= f32::EPSILON {
        return v.to_vec();
    }
    v.iter()
        .map(|x| x / norm)
        .collect()
}

/// 内容嵌入缓存（测试用：按文本返回预设向量）
#[derive(Debug, Default)]
pub struct FixedEmbeddings(pub HashMap<String, Vec<f32>>);

#[async_trait::async_trait]
impl EmbeddingBackend for FixedEmbeddings {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, dayu_domain::error::EmbeddingError> {
        self.0
            .get(text)
            .cloned()
            .ok_or_else(|| dayu_domain::error::EmbeddingError::InferenceFailed(format!("未预置: {text}")))
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, dayu_domain::error::EmbeddingError> {
        let mut out = Vec::with_capacity(texts.len());
        for t in texts {
            out.push(self.embed(t).await?);
        }
        Ok(out)
    }

    fn dimension(&self) -> usize {
        self.0
            .values()
            .next()
            .map(|v| v.len())
            .unwrap_or(0)
    }
}

// ============================================================
// 离线扫描（条目 63 的第一个触发时机）
// ============================================================

/// 一轮离线分裂扫描的统计
#[derive(Clone, Debug, PartialEq)]
pub struct SplitReport {
    /// 扫描的活跃球数
    pub scanned: usize,
    /// 条数够的候选球数（内聚度判断之前）
    pub eligible: usize,
    /// 实际执行的分裂数
    pub split: usize,
    /// 新建的球总数
    pub new_balls: usize,
    /// 试运行
    pub dry_run: bool,
    /// 观察用：候选里最低的内聚度
    pub lowest_cohesion: f64,
}

/// 离线扫描：找出内聚度低的球并分裂
///
/// 条目 63 的第一个触发时机：**离线巩固阶段扫描**。不挂写入路径、不挂
/// 定时器——巩固本来就是离线过程（条目 165「离线巩固可 CLI 化」），
/// 由调用方（CLI / napi / 巩固任务）决定何时跑。
///
/// 扫描成本是 O(N_balls × n²)：每个候选球要嵌入 n 条内容、算 n(n-1)/2 对
/// 余弦。所以先用 `min_contents` 过滤——条数不够的球根本进不了嵌入环节，
/// 实际开销远小于全库两两计算。
pub async fn sweep(
    config: &Config,
    storage: &dyn StorageBackend,
    backend: &dyn EmbeddingBackend,
    dry_run: Option<bool>,
    now: DateTime<Utc>,
) -> Result<SplitReport, CoreError> {
    let cfg = &config.split;
    let dry_run = dry_run.unwrap_or(cfg.dry_run);

    let mut balls = storage
        .list_balls(Some(BallStatus::Active))
        .await?;
    balls.truncate(cfg.max_balls);

    let mut report = SplitReport {
        scanned: balls.len(),
        eligible: 0,
        split: 0,
        new_balls: 0,
        dry_run,
        lowest_cohesion: 1.0,
    };

    for ball in &balls {
        let active = ball
            .content_list
            .iter()
            .filter(|c| c.status == ContentStatus::Active)
            .count();
        if active < cfg.min_contents {
            continue;
        }
        report.eligible += 1;

        if report.split >= cfg.max_splits {
            continue;
        }

        // 试运行也要算内聚度，否则「试运行」看不出能拆几个
        if dry_run {
            let texts: Vec<String> = ball
                .content_list
                .iter()
                .filter(|c| c.status == ContentStatus::Active)
                .map(|c| c.text.clone())
                .collect();
            let Ok(vectors) = backend
                .embed_batch(&texts)
                .await
            else {
                continue;
            };
            if vectors.len() != texts.len() {
                continue;
            }
            let c = cohesion(&vectors);
            report.lowest_cohesion = report.lowest_cohesion.min(c);
            if c < cfg.cohesion_threshold {
                let groups = cluster_by_similarity(&vectors, cfg.cluster_threshold);
                if groups.len() >= 2 {
                    report.split += 1;
                    report.new_balls += groups.len() - 1;
                }
            }
            continue;
        }

        match split_ball(config, storage, backend, ball.id, now).await {
            Ok(Some(outcome)) => {
                report.split += 1;
                report.new_balls += outcome.created.len();
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(ball_id = ball.id.0, error = %e, "分裂失败，跳过"),
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: f32, y: f32) -> Vec<f32> {
        vec![x, y]
    }

    #[test]
    fn cohesion_of_identical_vectors_is_one() {
        let vs = vec![v(1.0, 0.0), v(1.0, 0.0), v(1.0, 0.0)];
        assert!((cohesion(&vs) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cohesion_of_orthogonal_vectors_is_zero() {
        let vs = vec![v(1.0, 0.0), v(0.0, 1.0)];
        assert!(cohesion(&vs).abs() < 1e-6);
    }

    #[test]
    fn cohesion_is_symmetric_and_order_independent() {
        let a = vec![v(1.0, 0.0), v(0.8, 0.6), v(0.0, 1.0)];
        let mut b = a.clone();
        b.reverse();
        assert!((cohesion(&a) - cohesion(&b)).abs() < 1e-9);
    }

    #[test]
    fn cohesion_of_single_vector_is_one() {
        // 一条内容谈不上「两两」，定义为完全内聚（不触发分裂）
        assert_eq!(cohesion(&[v(1.0, 0.0)]), 1.0);
        assert_eq!(cohesion(&[]), 1.0);
    }

    #[test]
    fn cluster_separates_two_directions() {
        let vs = vec![v(1.0, 0.0), v(0.99, 0.1), v(0.0, 1.0), v(0.1, 0.99)];
        let groups = cluster_by_similarity(&vs, 0.8);
        assert_eq!(groups.len(), 2, "应分成两组：{groups:?}");
    }

    #[test]
    fn cluster_keeps_uniform_content_together() {
        let vs = vec![v(1.0, 0.0), v(0.99, 0.1), v(0.98, 0.2)];
        let groups = cluster_by_similarity(&vs, 0.8);
        assert_eq!(groups.len(), 1, "同方向内容不该被拆开");
    }
}
