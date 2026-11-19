//! 纠正机制（`docs/02` 七）
//!
//! 六条规则互相咬合，共同保证「纠正不是一次性销毁」：
//! - **审计先行**（条目 87）：先写 `correction_log` 再改状态，同一事务
//! - **软删默认**（条目 88）：默认置 `archived`/`deleted`，硬删需显式确认
//! - **强度守恒**（条目 89）：扣减按贡献比例、不为负、不重复计数
//! - **对称操作**（条目 90）：否定与确认作用于同一组状态量，只是方向相反
//! - **可逆性**（条目 92）：按日志原值快照回滚
//!
//! 隐式纠正（条目 91）不在这里——它只标记 `contested`，等离线巩固确认。

use chrono::{DateTime, Utc};
use dayu_domain::error::CoreError;
use dayu_domain::traits::StorageBackend;
use dayu_domain::types::*;

/// 一次纠正操作
#[derive(Clone, Debug)]
pub enum CorrectionOp {
    /// 用户否定：按贡献扣减强度，标记 `contested`（不删除、不归零）
    ///
    /// 单次否定可能是误触或情绪化，所以不直接删——标记争议、等离线巩固确认。
    Negate {
        ball_id: BallId,
        /// 否定强度 0~1：1 表示「完全不对」，0.5 表示「部分不对」
        severity: f64,
        reason: String,
    },
    /// 用户确认：增加强度、S 按注水增长，`contested` 恢复 `active`
    Confirm {
        ball_id: BallId,
        reason: String,
    },
    /// 移除一条内容：内容软删 + 按条数占比扣减强度
    RemoveContent {
        ball_id: BallId,
        content_id: ContentId,
        reason: String,
    },
    /// 忘记：软删（`archived`）或硬删（物理删除，不可逆）
    Forget {
        ball_id: BallId,
        /// `true` 才物理删除。这是系统里唯一不可逆的操作。
        hard: bool,
        reason: String,
    },
}

impl CorrectionOp {
    fn correction_type(&self) -> CorrectionType {
        match self {
            Self::Negate { .. } | Self::Confirm { .. } => CorrectionType::UpdateBall,
            Self::RemoveContent { .. } => CorrectionType::DeleteContent,
            Self::Forget { hard: true, .. } => CorrectionType::ForgetBall,
            Self::Forget { hard: false, .. } => CorrectionType::DeleteBall,
        }
    }

    fn target(&self) -> BallId {
        match self {
            Self::Negate { ball_id, .. }
            | Self::Confirm { ball_id, .. }
            | Self::RemoveContent { ball_id, .. }
            | Self::Forget { ball_id, .. } => *ball_id,
        }
    }

    fn reversible(&self) -> bool {
        !matches!(self, Self::Forget { hard: true, .. })
    }
}

/// 纠正结果
#[derive(Clone, Debug)]
pub struct CorrectionOutcome {
    /// 审计日志 id（可据此 `undo_correction`）
    pub log_id: uuid::Uuid,
    pub size_before: f64,
    pub size_after: f64,
    pub status_after: BallStatus,
    /// 是否真的改了东西（目标不存在时为 `false`）
    pub applied: bool,
}

/// 执行一次纠正
///
/// 条目 87 的顺序在这里体现：先 `append_correction_log`，再 `upsert_ball`，
/// 最后 `commit`。中途任何一步失败都整体回滚，不会出现半完成状态。
pub async fn correct_memory(
    config: &Config,
    storage: &dyn StorageBackend,
    op: CorrectionOp,
    source: &str,
    now: DateTime<Utc>,
) -> Result<CorrectionOutcome, CoreError> {
    let ball_id = op.target();
    let ball = storage
        .get_ball(ball_id)
        .await?;

    // 目标不存在：日志仍写入（记录「曾经想纠正什么」），状态变更跳过
    let Some(ball) = ball else {
        let log = CorrectionLog {
            id: uuid::Uuid::new_v4(),
            target_type: "ball".into(),
            target_id: ball_id.0.to_string(),
            correction_type: op.correction_type(),
            old_value: serde_json::Value::Null,
            new_value: serde_json::json!({ "error": "target_not_found" }),
            source: source.to_string(),
            reason: reason_of(&op),
            timestamp: now,
            reversible: false,
        };
        let log_id = log.id;
        let mut tx = storage
            .begin_transaction()
            .await?;
        tx.append_correction_log(log)
            .await?;
        tx.commit().await?;
        tracing::warn!(ball_id = ball_id.0, "纠正目标不存在，仅记录审计日志");
        return Ok(CorrectionOutcome {
            log_id,
            size_before: 0.0,
            size_after: 0.0,
            status_after: BallStatus::Deleted,
            applied: false,
        });
    };

    let size_before = ball.ball_stored_size;
    let mut updated = ball.clone();
    let mut removed_content: Option<ContentId> = None;
    let mut hard_delete = false;

    match &op {
        CorrectionOp::Negate { severity, .. } => {
            // 条目 89：按贡献扣减，不为负
            let cut = (size_before * severity.clamp(0.0, 1.0) * config.negate_ratio).min(size_before);
            updated.ball_stored_size = (size_before - cut).max(0.0);
            // 条目 90：否定不删、不归零，标记争议等离线确认
            updated.status = BallStatus::Contested;
        }
        CorrectionOp::Confirm { .. } => {
            // 条目 90：确认 = 一次额外注水。饱和后 size 停涨，但 S 仍增长（条目 15）
            //
            // 强化量是固定值：确认动作本身不带「程度」——用户说「对」就是「对」，
            // 没有「对的程度」。需要更强的记忆就让后续召回自然累积（条目 7.4）。
            let gain = config.base_reinforcement;
            updated.ball_stored_size = (size_before + gain).min(updated.ball_size_ceiling);
            updated.last_watered = now;
            updated.ball_stability = (updated.ball_stability + gain).min(config.ball_stability_max);
            if updated.status == BallStatus::Contested {
                updated.status = BallStatus::Active;
            }
        }
        CorrectionOp::RemoveContent { content_id, .. } => {
            // 条目 89：按条数占比扣减——一条内容占该球强度的 1/n
            let active = updated
                .content_list
                .iter()
                .filter(|c| c.status == ContentStatus::Active)
                .count()
                .max(1);
            if let Some(c) = updated
                .content_list
                .iter_mut()
                .find(|c| c.id == *content_id)
            {
                // 条目 88：软删内容，留在温层但不参与渲染
                c.status = ContentStatus::Archived;
                removed_content = Some(*content_id);
                updated.ball_stored_size = (size_before * (1.0 - 1.0 / active as f64)).max(0.0);
            }
        }
        CorrectionOp::Forget { hard, .. } => {
            if *hard {
                // 条目 88：硬删是唯一不可逆操作，日志保留但标记不可逆
                hard_delete = true;
            } else {
                updated.status = BallStatus::Archived;
            }
        }
    }

    let log = CorrectionLog {
        id: uuid::Uuid::new_v4(),
        target_type: "ball".into(),
        target_id: ball_id.0.to_string(),
        correction_type: op.correction_type(),
        // 条目 92：原值快照是恢复的唯一依据，所以存整颗球
        old_value: serde_json::to_value(&ball)
            .map_err(|e| CoreError::Config(format!("[CORRECTION] 序列化原值失败: {e}")))?,
        new_value: serde_json::json!({
            "ball_stored_size": updated.ball_stored_size,
            "status": updated.status.as_str(),
            "removed_content": removed_content.map(|c| c.0),
            "hard_deleted": hard_delete,
        }),
        source: source.to_string(),
        reason: reason_of(&op),
        timestamp: now,
        reversible: op.reversible(),
    };
    let log_id = log.id;
    let status_after = updated.status;

    let mut tx = storage
        .begin_transaction()
        .await?;
    // 条目 87：审计先行——日志必须在状态变更之前进同一事务
    tx.append_correction_log(log)
        .await?;
    if hard_delete {
        tx.delete_ball(ball_id).await?;
    } else {
        tx.upsert_ball(&updated).await?;
    }
    tx.commit().await?;

    tracing::info!(
        ball_id = ball_id.0,
        size_before,
        size_after = updated.ball_stored_size,
        status = status_after.as_str(),
        log_id = %log_id,
        "纠正已执行"
    );

    Ok(CorrectionOutcome {
        log_id,
        size_before,
        size_after: if hard_delete { 0.0 } else { updated.ball_stored_size },
        status_after,
        applied: true,
    })
}

/// 条目 91：隐式纠正 —— 检测到矛盾只标记 `contested`，不删除、不扣强度
///
/// 单次矛盾可能误判：用户可能只是在开玩笑、可能表达有歧义、可能记忆本身
/// 没错只是当前语境变了（「这次想详细听听」不否定「平时喜欢简洁」）。
/// 所以这里只标记，等离线巩固用更多上下文确认。
///
/// `injected` 是本轮注入过的球与它们的嵌入。返回被标记的球 id。
pub async fn detect_implicit_correction(
    config: &Config,
    storage: &dyn StorageBackend,
    injected: &[(BallId, Vec<f32>)],
    user_embedding: &[f32],
    user_text: &str,
    now: DateTime<Utc>,
) -> Result<Vec<BallId>, CoreError> {
    if injected.is_empty() || user_embedding.is_empty() {
        return Ok(Vec::new());
    }
    let threshold = config.implicit_contradiction_threshold;
    let mut marked = Vec::new();
    let mut tx = storage
        .begin_transaction()
        .await?;

    for (ball_id, emb) in injected {
        // 维度不匹配（切过模型）：无法判断矛盾，保守地不标记
        let Some(cos) = cosine(emb, user_embedding) else {
            continue;
        };
        if cos >= threshold {
            continue;
        }
        let Some(ball) = storage
            .get_ball(*ball_id)
            .await?
        else {
            continue;
        };
        // 已经争议或已归档的不重复标记
        if ball.status != BallStatus::Active {
            continue;
        }

        let mut updated = ball.clone();
        updated.status = BallStatus::Contested;

        let log = CorrectionLog {
            id: uuid::Uuid::new_v4(),
            target_type: "ball".into(),
            target_id: ball_id.0.to_string(),
            correction_type: CorrectionType::UpdateBall,
            old_value: serde_json::to_value(&ball).unwrap_or(serde_json::Value::Null),
            new_value: serde_json::json!({
                "status": BallStatus::Contested.as_str(),
                "contradicting_input": user_text,
                "cosine": cos,
            }),
            source: "user_implicit".into(),
            reason: format!("用户后续输入与注入记忆余弦 {cos:.3} 低于阈值 {threshold:.3}"),
            timestamp: now,
            reversible: true,
        };

        tx.append_correction_log(log)
            .await?;
        tx.upsert_ball(&updated).await?;
        marked.push(*ball_id);
    }

    tx.commit().await?;
    if !marked.is_empty() {
        tracing::info!(count = marked.len(), threshold, "隐式纠正：标记 contested，等离线巩固确认");
    }
    Ok(marked)
}

/// 余弦相似度；维度不一致或零向量返回 `None`
fn cosine(a: &[f32], b: &[f32]) -> Option<f64> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b.iter()) {
        dot += f64::from(*x) * f64::from(*y);
        na += f64::from(*x) * f64::from(*x);
        nb += f64::from(*y) * f64::from(*y);
    }
    let denom = na.sqrt() * nb.sqrt();
    (denom > f64::EPSILON).then(|| dot / denom)
}

/// 条目 92：按日志回滚一次纠正
///
/// 多次纠正同一球时按日志逆序回退，每次回退一步——所以要先撤最近的那条。
/// 回退本身也写日志（回退的回退），保持审计链完整。
pub async fn undo_correction(storage: &dyn StorageBackend, log_id: uuid::Uuid) -> Result<CorrectionOutcome, CoreError> {
    let logs = storage
        .list_correction_logs()
        .await?;
    let target = logs
        .iter()
        .find(|l| l.id == log_id)
        .ok_or_else(|| CoreError::Config(format!("[CORRECTION] 日志不存在: {log_id}")))?;

    if !target.reversible {
        return Err(CoreError::Config(format!("[CORRECTION] 该纠正不可逆（硬删）: {log_id}")));
    }

    let old: Ball = serde_json::from_value(target.old_value.clone())
        .map_err(|e| CoreError::Config(format!("[CORRECTION] 原值快照损坏: {e}")))?;
    let restored = storage.get_ball(old.id).await?;

    let undo_log = CorrectionLog {
        id: uuid::Uuid::new_v4(),
        target_type: "ball".into(),
        target_id: old.id.0.to_string(),
        correction_type: target.correction_type,
        old_value: restored
            .as_ref()
            .map(|b| serde_json::to_value(b).unwrap_or(serde_json::Value::Null))
            .unwrap_or(serde_json::Value::Null),
        new_value: serde_json::json!({
            "undo_of": log_id.to_string(),
            "ball_stored_size": old.ball_stored_size,
            "status": old.status.as_str(),
        }),
        source: "undo".into(),
        reason: format!("回滚纠正 {log_id}"),
        timestamp: Utc::now(),
        reversible: false,
    };
    let undo_id = undo_log.id;

    let mut tx = storage
        .begin_transaction()
        .await?;
    tx.append_correction_log(undo_log)
        .await?;
    // 原值整颗球覆盖回去：size / status / content_list 一并恢复
    tx.upsert_ball(&old).await?;
    tx.commit().await?;

    tracing::info!(ball_id = old.id.0, log_id = %log_id, "纠正已回滚");
    Ok(CorrectionOutcome {
        log_id: undo_id,
        size_before: restored
            .map(|b| b.ball_stored_size)
            .unwrap_or(0.0),
        size_after: old.ball_stored_size,
        status_after: old.status,
        applied: true,
    })
}

fn reason_of(op: &CorrectionOp) -> String {
    match op {
        CorrectionOp::Negate { reason, .. }
        | CorrectionOp::Confirm { reason, .. }
        | CorrectionOp::RemoveContent { reason, .. }
        | CorrectionOp::Forget { reason, .. } => reason.clone(),
    }
}
