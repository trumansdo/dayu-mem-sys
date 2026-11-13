//! `/mem/*`：记忆的写、读、纠
//!
//! 响应分三层：业务字段（`content` / `session_id` / `turn_idx`）在顶层，
//! 这次召回的诊断（`recall`）和球自身状态（`ball`）各自成对象。
//!
//! 为什么不把诊断字段平铺：业务方只关心「拿回了哪些记忆」，
//! 评测方关心「为什么是这些」。两个关注点混在同一层，
//! 业务方读起来噪音大，评测方改起来牵一发动全身。

use std::sync::Arc;
use std::time::Instant;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use dayu_core::correction::CorrectionOp;
use dayu_core::NewBall;
use dayu_domain::error::{CoreError, FlowError};
use dayu_domain::traits::StorageBackend;
use dayu_domain::types::{BallId, BallStatus, ContentId, QueryId, TurnId};
use serde::{Deserialize, Serialize};

use crate::api::dto;
use crate::error::{ServeError, ServeResult};
use crate::state::{Registry, SourceTurn};

/// 单轮注入时的显著度：评测场景取中性值
const EVAL_SIGNIFICANCE: f64 = 1.0;

/// 组装 `/mem` 路由
pub fn routes() -> Router<Arc<Registry>> {
    Router::new()
        .route("/mem/archive", post(archive))
        .route("/mem/archive_batch", post(archive_batch))
        .route("/mem/recall", post(recall))
        .route("/mem/correct", post(correct))
}

fn default_profile() -> String {
    crate::state::DEFAULT_PROFILE.to_string()
}

fn default_top_k() -> usize {
    10
}

// ============================================================
// 请求类型
// ============================================================

#[derive(Deserialize)]
struct ArchiveReq {
    #[serde(default = "default_profile")]
    profile: String,
    turn: TurnIn,
}

#[derive(Deserialize)]
struct TurnIn {
    content: String,
    #[serde(default)]
    #[allow(dead_code)] // 角色暂不参与检索，保留字段以免 harness 传值时 400
    role: String,
    session_id: String,
    turn_idx: i64,
    #[serde(default)]
    session_idx: i64,
    #[serde(default)]
    #[allow(dead_code)] // 时间过滤尚未实现（见 as_of_date 说明）
    timestamp: Option<String>,
}

#[derive(Deserialize)]
struct ArchiveBatchReq {
    #[serde(default = "default_profile")]
    profile: String,
    turns: Vec<TurnIn>,
}

#[derive(Deserialize)]
struct RecallReq {
    #[serde(default = "default_profile")]
    profile: String,
    query: String,
    #[serde(default = "default_top_k")]
    top_k: usize,
    /// 提问时刻（RFC3339）。假时钟模式下会拨到这里
    #[serde(default)]
    as_of_date: Option<String>,
}

/// 纠正动作
///
/// 用 `tag = "action"` 的内部标签枚举：JSON 里 `action` 字段直接决定变体，
/// 解析期就能拒绝非法组合（如 `action=negate` 却没给 `severity`）。
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum CorrectAction {
    /// 用户否定：按贡献扣减强度，标记争议（不删除）
    Negate { severity: f64 },
    /// 用户确认：增加强度，争议恢复
    Confirm { significance: f64 },
    /// 移除一条内容
    RemoveContent { content_id: u64 },
    /// 忘记：软删或硬删
    Forget { #[serde(default)] hard: bool },
}

#[derive(Deserialize)]
struct CorrectReq {
    #[serde(default = "default_profile")]
    profile: String,
    target: String,
    #[serde(flatten)]
    action: CorrectAction,
    #[serde(default)]
    reason: String,
}

// ============================================================
// 响应类型
// ============================================================

#[derive(Serialize)]
struct ArchiveResp {
    memory_id: String,
    /// 新建还是追加（当前实现总是新建；合并机制在离线巩固里跑）
    action: &'static str,
}

#[derive(Serialize)]
struct ArchiveBatchResp {
    memory_ids: Vec<String>,
    elapsed_ms: u64,
}

/// 单条召回结果的业务字段
#[derive(Serialize)]
struct MemoryOut {
    memory_id: String,
    content: String,
    session_id: Option<String>,
    turn_idx: Option<i64>,
    session_idx: Option<i64>,
    status: &'static str,
    /// 这次召回的诊断
    recall: RecallDiag,
    /// 球自身的状态
    ball: BallDiag,
}

#[derive(Serialize)]
struct RecallDiag {
    /// 排序分：当前是语义相似度（`path_relevance` 待 S4 接入 trace 后替换）
    score: f64,
    /// 语义相似度（查询向量与该球向量的余弦）
    semantic_sim: f64,
    /// 从起始球走了几跳
    hop: usize,
    /// 是否起始球（余弦 Top-N 直接命中）
    is_start: bool,
    /// 注入置信度档：clear / deep_impression / impression / faint_impression
    tier: &'static str,
}

#[derive(Serialize)]
struct BallDiag {
    /// 存储大小（未衰减）
    size: f64,
    /// 衰减后的有效大小
    size_effective: f64,
    /// 被点亮次数
    lit_count: u64,
}

#[derive(Serialize)]
struct RecallResp {
    request_id: String,
    memories: Vec<MemoryOut>,
    elapsed_ms: u64,
}

#[derive(Serialize)]
struct CorrectResp {
    ok: bool,
    correction_type: String,
    reversible: bool,
    /// 目标球在纠正后的状态；`None` 表示被硬删或本就存在
    status: Option<&'static str>,
}

// ============================================================
// /mem/archive
// ============================================================

async fn archive(
    State(reg): State<Arc<Registry>>,
    Json(req): Json<ArchiveReq>,
) -> ServeResult<Json<ArchiveResp>> {
    reg.touch();
    let t = req.turn;
    let st = reg.state(&req.profile).await.map_err(ServeError::internal)?;

    let source = SourceTurn {
        session_id: t.session_id.clone(),
        turn_idx: t.turn_idx,
        session_idx: t.session_idx,
    };

    // 先把时钟拨到这条对话发生的时间，再建球——
    // `last_watered` / `created_at` 都取 `now()`，顺序反了就全错。
    if let Some(ts) = t
        .timestamp
        .as_ref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    {
        reg.set_clock(ts.with_timezone(&chrono::Utc));
    }
    let vec = reg
        .embed_cached(&t.content)
        .await
        .map_err(ServeError::internal)?;

    let id = st
        .core
        .create_ball_with_source(
            &st.storage,
            &t.content,
            &vec,
            1.0,
            TurnId(source.encode()),
        )
        .await
        .map_err(ServeError::internal)?;

    // 同一会话内相邻回合连管道：这是「水能扩散」的前提。
    // 没有管道时 recall 退化为纯余弦 Top-N，测不出流动的作用。
    if let Some(weight) = reg.link_weight() {
        if let Some(prev) = st.take_last_ball(&t.session_id) {
            // 连边失败不致命：本回合照样可被余弦直接召回
            if let Err(e) = st.core.link_balls(&st.storage, prev, id, weight).await {
                tracing::warn!("连管道失败（session={}）：{e}", t.session_id);
            }
        }
        st.set_last_ball(&t.session_id, id);
    }

    // 图结构变了：通知 SSE 订阅者重拉快照
    if let Ok(version) = st.storage.graph_version().await {
        reg.publish(crate::event::GraphEvent::GraphChanged {
            graph_version: version,
            reason: "archive",
        });
    }

    Ok(Json(ArchiveResp {
        memory_id: dto::encode_ball_id(id),
        action: "created",
    }))
}

// ============================================================
// /mem/archive_batch
// ============================================================

/// 批量存档：整批一个事务
///
/// 评测 harness 每题要灌几百到几千回合，逐个 `/mem/archive` 会让 fsync
/// 成为瓶颈（实测 ~37ms/球）。批量后同量级数据降到毫秒级。
async fn archive_batch(
    State(reg): State<Arc<Registry>>,
    Json(req): Json<ArchiveBatchReq>,
) -> ServeResult<Json<ArchiveBatchResp>> {
    let started = Instant::now();
    reg.touch();
    if req.turns.is_empty() {
        return Ok(Json(ArchiveBatchResp {
            memory_ids: Vec::new(),
            elapsed_ms: 0,
        }));
    }

    // 同一批（同一场对话）内的时间差是分钟级，衰减以天计——
    // 用批内最后一个时间戳，让这批球落在对话结束的时刻。
    if let Some(ts) = req
        .turns
        .iter()
        .rev()
        .find_map(|t| t.timestamp.as_ref())
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    {
        reg.set_clock(ts.with_timezone(&chrono::Utc));
    }

    let st = reg.state(&req.profile).await.map_err(ServeError::internal)?;

    // 先嵌入（带缓存），再一次性建球建边
    let mut sources = Vec::with_capacity(req.turns.len());
    let mut vectors = Vec::with_capacity(req.turns.len());
    for t in &req.turns {
        sources.push(
            SourceTurn {
                session_id: t.session_id.clone(),
                turn_idx: t.turn_idx,
                session_idx: t.session_idx,
            }
            .encode(),
        );
        vectors.push(
            reg.embed_cached(&t.content)
                .await
                .map_err(ServeError::internal)?,
        );
    }

    let items: Vec<NewBall<'_>> = req
        .turns
        .iter()
        .zip(vectors.iter())
        .zip(sources.iter())
        .map(|((t, v), src)| NewBall {
            content: &t.content,
            embedding: v.as_slice(),
            size: 1.0,
            source: TurnId(src.clone()),
            chain_key: Some(t.session_id.clone()),
        })
        .collect();

    let ids = st
        .core
        .create_turn_balls_batch(&st.storage, &items, reg.link_weight())
        .await
        .map_err(ServeError::internal)?;

    // 保持与单条 archive 的链式语义一致：记下每个会话的最后一球
    if reg.link_weight().is_some() {
        for (t, id) in req.turns.iter().zip(ids.iter()) {
            st.set_last_ball(&t.session_id, *id);
        }
    }

    if let Ok(version) = st.storage.graph_version().await {
        reg.publish(crate::event::GraphEvent::GraphChanged {
            graph_version: version,
            reason: "archive_batch",
        });
    }

    Ok(Json(ArchiveBatchResp {
        memory_ids: ids.iter().map(|i| dto::encode_ball_id(*i)).collect(),
        elapsed_ms: started.elapsed().as_millis() as u64,
    }))
}

// ============================================================
// /mem/recall
// ============================================================

async fn recall(
    State(reg): State<Arc<Registry>>,
    Json(req): Json<RecallReq>,
) -> ServeResult<Json<RecallResp>> {
    let started = Instant::now();
    reg.touch();
    let st = reg.state(&req.profile).await.map_err(ServeError::internal)?;
    // 提问时刻决定「现在几点」：衰减、归档判断都按它算
    if let Some(t) = req
        .as_of_date
        .as_ref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    {
        reg.set_clock(t.with_timezone(&chrono::Utc));
    }
    let qvec = reg
        .embed_cached(&req.query)
        .await
        .map_err(ServeError::internal)?;

    // 用带 qid 的版本：`request_id` 要能被 `/graph/activation/{id}` 反查
    let qid = QueryId::new();
    let request_id = qid.0.clone();
    let output = match st
        .core
        .recall_with_qid(&st.storage, &qvec, EVAL_SIGNIFICANCE, qid, Some(&req.query))
        .await
    {
        Ok(o) => o,
        // 「没有起始球」是正常状态——查不到相关记忆不是故障。
        // 把它当 500 会让 harness 无法区分「检索为空」与「服务挂了」。
        Err(CoreError::Flow(FlowError::NoStartingBalls)) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            // 空结果也记轨迹：「为什么什么都没想起来」同样需要能回放
            reg.traces().record(crate::trace::ActivationTrace::build(
                request_id.clone(),
                req.query.clone(),
                &[],
                Vec::new(),
                elapsed_ms,
            ));
            return Ok(Json(RecallResp {
                request_id,
                memories: Vec::new(),
                elapsed_ms,
            }));
        }
        Err(e) => return Err(ServeError::internal(e)),
    };

    // 注入块顺序即流动的排序结果；同一球可能出现在多个块里，按首次出现去重。
    // 去重时保留首次命中的档位与跳数——那是这个球「怎么被想起来」的记录。
    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<(BallId, &'static str, usize)> = Vec::new();
    for block in &output.injection_blocks {
        let tier = confidence_str(block.confidence);
        for (k, id) in block.ball_ids.iter().enumerate() {
            if seen.insert(*id) {
                let hop = block.hops.get(k).copied().unwrap_or(0);
                rows.push((*id, tier, hop));
            }
        }
    }
    rows.truncate(req.top_k);

    let now = chrono::Utc::now();
    let decay_days = st.core.config().ball_stability_decay_days;
    let mut memories = Vec::with_capacity(rows.len());
    for (id, tier, hop) in rows {
        let Some(ball) = st
            .core
            .get_ball(&st.storage, id)
            .await
            .map_err(ServeError::internal)?
        else {
            continue;
        };
        let text = dto::primary_content(&ball.content_list);
        let source = ball
            .content_list
            .iter()
            .find(|c| c.status == dayu_domain::types::ContentStatus::Active)
            .or_else(|| ball.content_list.first())
            .and_then(|c| SourceTurn::decode(&c.source.0));
        let sim = dot(&qvec, &ball.embedding);
        memories.push(MemoryOut {
            memory_id: dto::encode_ball_id(id),
            content: text,
            session_id: source.as_ref().map(|s| s.session_id.clone()),
            turn_idx: source.as_ref().map(|s| s.turn_idx),
            session_idx: source.as_ref().map(|s| s.session_idx),
            status: ball_status_str(ball.status),
            recall: RecallDiag {
                // TODO(S4)：接入 ActivationTrace 后改为 path_relevance
                score: sim,
                semantic_sim: sim,
                hop,
                is_start: hop == 0,
                tier,
            },
            ball: BallDiag {
                size: ball.ball_stored_size,
                size_effective: ball.size_effective(now, decay_days),
                lit_count: ball.lit_count,
            },
        });
    }

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let injected: Vec<String> = memories.iter().map(|m| m.memory_id.clone()).collect();
    reg.traces().record(crate::trace::ActivationTrace::build(
        request_id.clone(),
        req.query.clone(),
        &output.lit_balls,
        injected.clone(),
        elapsed_ms,
    ));
    reg.publish(crate::event::GraphEvent::Flow(crate::event::FlowSummary {
        request_id: request_id.clone(),
        query: req.query.clone(),
        start_count: output.stats.start_count,
        lit_count: output.stats.lit_count,
        max_depth: output
            .lit_balls
            .iter()
            .map(|l| l.depth)
            .max()
            .unwrap_or(0),
        injected_count: injected.len(),
        elapsed_ms,
    }));

    Ok(Json(RecallResp {
        request_id,
        memories,
        elapsed_ms,
    }))
}

// ============================================================
// /mem/correct
// ============================================================

async fn correct(
    State(reg): State<Arc<Registry>>,
    Json(req): Json<CorrectReq>,
) -> ServeResult<Json<CorrectResp>> {
    reg.touch();
    let ball_id = dto::decode_ball_id(&req.target)
        .ok_or_else(|| ServeError::BadRequest(format!("非法 memory_id：{}", req.target)))?;
    let st = reg.state(&req.profile).await.map_err(ServeError::internal)?;

    let op = match req.action {
        CorrectAction::Negate { severity } => CorrectionOp::Negate {
            ball_id,
            severity,
            reason: req.reason,
        },
        CorrectAction::Confirm { significance } => CorrectionOp::Confirm {
            ball_id,
            significance,
            reason: req.reason,
        },
        CorrectAction::RemoveContent { content_id } => CorrectionOp::RemoveContent {
            ball_id,
            content_id: ContentId(content_id),
            reason: req.reason,
        },
        CorrectAction::Forget { hard } => CorrectionOp::Forget {
            ball_id,
            hard,
            reason: req.reason,
        },
    };

    let outcome = dayu_core::correction::correct_memory(
        st.core.config(),
        &st.storage,
        op,
        "http",
    )
    .await
    .map_err(ServeError::internal)?;

    // 硬删之后球不存在，不报 status
    let status = if matches!(req.action, CorrectAction::Forget { hard: true }) {
        None
    } else {
        st.core
            .get_ball(&st.storage, ball_id)
            .await
            .map_err(ServeError::internal)?
            .map(|b| ball_status_str(b.status))
    };

    if let Ok(version) = st.storage.graph_version().await {
        reg.publish(crate::event::GraphEvent::GraphChanged {
            graph_version: version,
            reason: "correct",
        });
    }

    Ok(Json(CorrectResp {
        ok: true,
        correction_type: format!("{:?}", outcome.status_after),
        reversible: outcome.applied,
        status,
    }))
}

// ============================================================
// 辅助
// ============================================================

/// 注入置信度 → 字符串（评测侧按这个分档统计）
fn confidence_str(c: dayu_domain::types::InjectionConfidence) -> &'static str {
    use dayu_domain::types::InjectionConfidence::*;
    match c {
        Clear => "clear",
        DeepImpression => "deep_impression",
        Impression => "impression",
        FaintImpression => "faint_impression",
    }
}

/// 球状态 → 字符串
fn ball_status_str(s: BallStatus) -> &'static str {
    match s {
        BallStatus::Active => "active",
        BallStatus::Archived => "archived",
        BallStatus::Contested => "contested",
        BallStatus::Deleted => "deleted",
    }
}

/// 余弦相似度（两侧都已 L2 归一化时等价于点积）
fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| (*x as f64) * (*y as f64))
        .sum()
}
