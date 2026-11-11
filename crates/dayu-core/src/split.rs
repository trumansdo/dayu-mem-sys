//! 球分裂（`docs/01` 条目 42）：合并的逆操作
//!
//! 合并把「语义相近且管道很粗」的球收敛成一个；分裂处理相反的情况——
//! 一个球里塞了**语义上并不相干**的几条内容，说明它当初被错误地合并了。
//!
//! 判据是簇内内聚度：对球下所有 active 内容重新嵌入、两两算余弦，
//! 若存在明显分离的子簇，就把它拆开。

use std::collections::HashMap;

use chrono::Utc;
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
/// `cluster_threshold`：两条内容余弦 ≥ 此值归为同一簇。默认取
/// `merge.offline_threshold`——分裂用的判据应当与合并对称：合并时认为
/// 「够像」的阈值，分裂时也认为「够像」。
///
/// 只有真的能拆出 ≥2 个簇才动手；拆不开返回 `Ok(None)`。
pub async fn split_ball(
    config: &Config,
    storage: &dyn StorageBackend,
    backend: &dyn EmbeddingBackend,
    ball_id: BallId,
    cluster_threshold: f64,
) -> Result<Option<SplitOutcome>, CoreError> {
    let Some(ball) = storage.get_ball(ball_id).await? else {
        return Ok(None);
    };
    let contents: Vec<Content> = ball
        .content_list
        .iter()
        .filter(|c| c.status == ContentStatus::Active)
        .cloned()
        .collect();
    if contents.len() < 2 {
        return Ok(None);
    }

    // 内容没有自己的嵌入字段，分裂时必须重新算——这也是分裂比合并贵的原因
    let mut embeddings: Vec<Vec<f32>> = Vec::with_capacity(contents.len());
    for c in &contents {
        embeddings.push(backend.embed(&c.text).await?);
    }

    let clusters = cluster_by_similarity(&embeddings, cluster_threshold);
    if clusters.len() < 2 {
        return Ok(None);
    }

    let now = Utc::now();
    let mut tx = storage.begin_transaction().await?;
    let total = contents.len() as f64;

    // 保留最大簇（减少写入量，也让原球 id 继续可用）
    let (keep_idx, _) = clusters
        .iter()
        .enumerate()
        .max_by_key(|(_, ids)| ids.len())
        .expect("[SPLIT] 至少一个簇");
    let keep_ids = clusters[keep_idx].clone();

    let mut updated = ball.clone();
    updated.content_list = keep_ids.iter().map(|i| contents[*i].clone()).collect();
    // 条目 89 的对称操作：强度按内容数占比分到各簇，总量守恒
    updated.ball_stored_size =
        (ball.ball_stored_size * keep_ids.len() as f64 / total).clamp(0.0, ball.ball_size_ceiling);
    tx.upsert_ball(&updated).await?;

    let mut created = Vec::new();
    for (idx, ids) in clusters.iter().enumerate() {
        if idx == keep_idx {
            continue;
        }
        let new_id = storage.allocate_ball_id().await?;
        let centroid = normalize(&mean_vector(&ids.iter().map(|i| &embeddings[*i]).collect::<Vec<_>>()));
        let mut nb = ball.clone();
        nb.id = new_id;
        nb.embedding = centroid.clone();
        nb.content_list = ids.iter().map(|i| contents[*i].clone()).collect();
        nb.ball_stored_size =
            (ball.ball_stored_size * ids.len() as f64 / total).clamp(0.0, ball.ball_size_ceiling);
        nb.created_at = now;
        nb.last_watered = now;
        nb.status = BallStatus::Active;
        tx.upsert_ball(&nb).await?;

        // 簇之间建一条弱管道：它们曾经被当成同一个球，说明有关联，
        // 只是关联不足以维持合并。w 取两簇质心余弦 × 0.3（与离线补边同构）。
        let w = f64::from(dayu_domain::math::cosine_similarity(&centroid, &updated.embedding).unwrap_or(0.0))
            * 0.3;
        if w > 0.0 {
            let pipe = Pipe {
                id: storage.allocate_pipe_id().await?,
                a: new_id.min(ball_id),
                b: new_id.max(ball_id),
                pipe_base_thickness: w,
                pipe_stability: config.create.ball_stability_init,
                last_blocked_at: None,
                blocked_pass_count_stored: 0,
                last_flowed: now,
                source: PipeSource::OfflineSimilarity,
                status: PipeStatus::Active,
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
            "簇内内聚度不足：{} 条内容分成 {} 簇（阈值 {cluster_threshold:.2}）",
            contents.len(),
            clusters.len()
        ),
        timestamp: now,
        reversible: false,
    };
    let log_id = log.id;
    tx.append_correction_log(log).await?;
    tx.commit().await?;

    tracing::info!(
        ball_id = ball_id.0,
        clusters = clusters.len(),
        created = created.len(),
        "球已分裂"
    );
    Ok(Some(SplitOutcome {
        kept: ball_id,
        created,
        clusters: clusters.len(),
        log_id,
    }))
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
            let sim = dayu_domain::math::cosine_similarity(&embeddings[i], &embeddings[j])
                .unwrap_or(0.0);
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
    out.iter_mut().for_each(|o| *o /= n);
    out
}

fn normalize(v: &[f32]) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm <= f32::EPSILON {
        return v.to_vec();
    }
    v.iter().map(|x| x / norm).collect()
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

    async fn embed_batch(
        &self,
        texts: &[String],
    ) -> Result<Vec<Vec<f32>>, dayu_domain::error::EmbeddingError> {
        let mut out = Vec::with_capacity(texts.len());
        for t in texts {
            out.push(self.embed(t).await?);
        }
        Ok(out)
    }

    fn dimension(&self) -> usize {
        self.0.values().next().map(|v| v.len()).unwrap_or(0)
    }
}
