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

use axum::extract::{Extension, State};
use axum::http::{HeaderName, header};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use dayu_chunk::tier::TierConfig;
use dayu_chunk::{ChunkConfig, ChunkOutcome, chunk_text, chunk_text_batch};
use dayu_core::NewBall;
use dayu_core::correction::CorrectionOp;
use dayu_domain::error::{CoreError, FlowError};
use dayu_domain::traits::StorageBackend;
use dayu_domain::types::{BallId, BallStatus, ContentId, QueryId, TurnId};

use crate::request_id::TraceId;
use serde::{Deserialize, Serialize};

use crate::api::dto;
use crate::error::{ServeError, ServeResult};
use crate::state::{Registry, SourceTurn};

/// 组装 `/mem` 路由
pub fn routes() -> Router<Arc<Registry>> {
    Router::new()
        .route("/mem/archive", post(archive))
        .route("/mem/archive_batch", post(archive_batch))
        .route("/mem/recall", post(recall))
        .route("/mem/inject", post(inject))
        .route("/mem/correct", post(correct))
}

fn default_role() -> String {
    "user".to_string()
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
    /// 说话方：`user` / `assistant` / `tool`。默认 `user`。
    ///
    /// 存进球的 `Content.source`，并参与切分后的 `chain_key` 分链。
    #[serde(default = "default_role")]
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
    ///
    /// 不带「程度」：确认就是确认，没有「确认得多一点」。强化量固定。
    Confirm,
    /// 移除一条内容
    RemoveContent { content_id: u64 },
    /// 忘记：软删或硬删
    Forget {
        #[serde(default)]
        hard: bool,
    },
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
    /// 本轮写入的**第一个**球。保留它是为了向后兼容——
    /// 旧客户端只读这个字段，切分后它仍是「本轮的主要落点」。
    memory_id: String,
    /// 本轮写入的全部球。单球路径下长度为 1；切分后等于段数。
    memory_ids: Vec<String>,
    /// `created`（整条一个球）/ `chunked`（切分后多球）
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

/// 长文本切分。短文本、过渡语、单段结果都返回 `None`，调用方走单球路径。
///
/// 为什么用 `chunk_text` 而不是手动 `split_sentences` + `build_segments`：
/// 前者带 tier 分档、信息密度过滤、超大档 索引球，后者只是其中一步。
/// 代价是绕过 `embed_cache`——但段嵌入每轮只算一次、不重复，缓存收益为零。
/// 切分一轮对话
///
/// 返回 `None` 表示「不需要切分」：调用方把整条文本当一段处理。
/// 返回 `Some` 时，`segments` 里的嵌入**已经算好**，调用方直接复用，
/// 不要再调 `embed_cached`。
///
/// # 为什么 `segments.len() == 1` 也返回 `Some`
///
/// 早期实现在这里返回 `None`，让调用方重新 `embed_cached(&t.content)`。
/// 但 `chunk_text` 内部已经把每个句子编码过了，`segments[0].embedding`
/// 就是段嵌入（Boundary 策略下是句嵌入的归一化均值）——扔掉它再算一遍
/// 是纯浪费。实测 500 轮里约 17% 的时间花在这上面。
/// 切分决策：调用方拿到的三种结果。
enum ChunkDecision {
    /// 碎片 / 零信息：**不建球**。
    ///
    /// 早期这里返回 `None` 让调用方整条建球，注释写的是「对话碎片不该丢」。
    /// 但 `chunk_text` 内部已经把碎片判掉了（`Skipped::Fragment`），两处意图
    /// 冲突——结果是「好」「继续」「第2条」都进了图，污染起始球选择。
    /// 现在统一：判了碎片就不建。
    Skip {
        reason: dayu_chunk::Skipped,
        /// 原始文本，供日志与可观测性使用（不建球，但要知道丢了什么）
        text_chars: usize,
    },
    /// 整条建球。
    ///
    /// `Some(outcome)` 时复用切分算好的单段嵌入——`chunk_text` 内部已经
    /// 编码过每个句子，扔掉再算一遍是纯浪费（实测 500 轮里约 17% 的时间）。
    Whole(Option<ChunkOutcome>),
    /// 按段建球。
    Segmented(ChunkOutcome),
}

/// 切分一轮对话
async fn try_chunk(reg: &Registry, text: &str) -> ServeResult<ChunkDecision> {
    let outcome = chunk_text(
        text,
        reg.backend().as_ref(),
        &ChunkConfig::default(),
        &TierConfig::default(),
        "turn",
    )
    .await
    .map_err(|e| ServeError::internal(format!("切分失败：{e}")))?;

    // 超大档 会产出索引球 + 冷存储，`create_turn_balls_batch` 没有对应落点。
    // 对话归档不会到 超大档（> 32K 字符），真到了也先按段写，索引球留给离线巩固。
    if outcome.index_ball.is_some() {
        tracing::warn!("归档文本达到 超大档，索引球未写入（当前仅支持段级落库）");
    }

    if let Some(reason) = outcome.skipped {
        let text_chars = text.chars().count();
        tracing::debug!(?reason, text_chars, "判为碎片，不建球");
        return Ok(ChunkDecision::Skip { reason, text_chars });
    }

    match outcome.segments.len() {
        0 => Ok(ChunkDecision::Skip {
            reason: dayu_chunk::Skipped::Empty,
            text_chars: text.chars().count(),
        }),
        // 单段：把切分算好的嵌入交给调用方复用
        1 => Ok(ChunkDecision::Whole(Some(outcome))),
        _ => Ok(ChunkDecision::Segmented(outcome)),
    }
}

#[tracing::instrument(
    name = "archive",
    skip(reg, req),
    fields(trace_id = %trace.0, role = %req.turn.role)
)]
async fn archive(
    State(reg): State<Arc<Registry>>,
    Extension(trace): Extension<TraceId>,
    Json(req): Json<ArchiveReq>,
) -> ServeResult<Json<ArchiveResp>> {
    reg.touch();
    let t = req.turn;
    let st = reg
        .state(&req.profile)
        .await
        .map_err(ServeError::internal)?;

    let source = SourceTurn {
        session_id: t.session_id.clone(),
        turn_idx: t.turn_idx,
        session_idx: t.session_idx,
        role: t.role.clone(),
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

    let (ids, action) = match try_chunk(&reg, &t.content).await? {
        ChunkDecision::Skip { reason, text_chars } => {
            // 碎片不建球：返回空 ids，调用方据此知道「这一轮什么都没记」
            tracing::info!(?reason, text_chars, "碎片，未建球");
            (Vec::new(), "skipped")
        }
        ChunkDecision::Whole(single) => match single {
            // 单段：复用切分算好的嵌入，不再 encode 一次
            Some(outcome) => {
                let seg = &outcome.segments[0];
                let id = st
                    .core
                    .create_ball_with_source(&st.storage, &seg.text, &seg.embedding, TurnId(source.encode()))
                    .await
                    .map_err(ServeError::internal)?;
                (vec![id], "created")
            }
            // 未切分（低密度档被跳过但仍有内容等）：整条 encode 后建球
            None => {
                let vec = reg
                    .embed_cached(&t.content)
                    .await
                    .map_err(ServeError::internal)?;
                let id = st
                    .core
                    .create_ball_with_source(&st.storage, &t.content, &vec, TurnId(source.encode()))
                    .await
                    .map_err(ServeError::internal)?;
                (vec![id], "created")
            }
        },
        ChunkDecision::Segmented(outcome) => {
            // 同轮多段共享 chain_key，`create_turn_balls_batch` 把它们串成一条链。
            // 加 role 是为了让「用户问」和「助手答」各自成链，而不是混成一条。
            let chain = format!("{}:{}:{}", t.session_id, t.turn_idx, t.role);
            let items: Vec<NewBall<'_>> = outcome
                .segments
                .iter()
                .map(|seg| NewBall {
                    content: &seg.text,
                    embedding: &seg.embedding,
                    size: 1.0,
                    source: TurnId(source.encode()),
                    chain_key: Some(chain.clone()),
                })
                .collect();
            let ids = st
                .core
                .create_turn_balls_batch(&st.storage, &items, reg.link_weight())
                .await
                .map_err(ServeError::internal)?;
            (ids, "chunked")
        }
    };

    // 碎片不建球时 `ids` 为空——没有球就没有「链首/链尾」，直接返回。
    // `memory_id` 用空串：旧客户端拿到空串等于「本轮什么都没记」，
    // 比给一个假 ID 安全（假 ID 会被当成真球去 recall）。
    let Some(&first) = ids.first() else {
        return Ok(Json(ArchiveResp {
            memory_id: String::new(),
            memory_ids: Vec::new(),
            action,
        }));
    };
    let last = *ids.last().unwrap_or(&first);

    // 同一会话内相邻回合连管道：这是「水能扩散」的前提。
    // 没有管道时 recall 退化为纯余弦 Top-N，测不出流动的作用。
    // 跨轮只连首段——水从上一轮流进来，再沿轮内链扩散。
    if let Some(weight) = reg.link_weight() {
        if let Some(prev) = st.take_last_ball(&t.session_id) {
            // 连边失败不致命：本回合照样可被余弦直接召回
            if let Err(e) = st
                .core
                .link_balls(&st.storage, prev, first, weight)
                .await
            {
                tracing::warn!("连管道失败（session={}）：{e}", t.session_id);
            }
        }
        // 记链尾而不是链首：下一轮应该接在最后一段后面。
        st.set_last_ball(&t.session_id, last);
    }

    // 图结构变了：通知 SSE 订阅者重拉快照
    if let Ok(version) = st.storage.graph_version().await {
        reg.publish(crate::event::GraphEvent::GraphChanged {
            graph_version: version,
            reason: "archive",
        });
    }

    Ok(Json(ArchiveResp {
        memory_id: dto::encode_ball_id(first),
        memory_ids: ids
            .iter()
            .map(|i| dto::encode_ball_id(*i))
            .collect(),
        action,
    }))
}

// ============================================================
// /mem/archive_batch
// ============================================================

/// 批量存档：整批一个事务
///
/// 评测 harness 每题要灌几百到几千回合，逐个 `/mem/archive` 会让 fsync
/// 成为瓶颈（实测 ~37ms/球）。批量后同量级数据降到毫秒级。
#[tracing::instrument(
    name = "archive_batch",
    skip(reg, req),
    fields(trace_id = %trace.0, turns = req.turns.len())
)]
async fn archive_batch(
    State(reg): State<Arc<Registry>>,
    Extension(trace): Extension<TraceId>,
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

    let st = reg
        .state(&req.profile)
        .await
        .map_err(ServeError::internal)?;

    // 先批量切分（`docs/37` §六：把 N 次嵌入往返压到 1 次），再一次性建球建边。
    //
    // 旧路径逐条 `try_chunk`，每条一次 `embed_batch`。归档 500 轮时
    // 就是 500 次 HTTP 往返，占总耗时 75% 以上。
    let texts: Vec<&str> = req
        .turns
        .iter()
        .map(|t| t.content.as_str())
        .collect();
    let t_chunk = std::time::Instant::now();
    let batch = chunk_text_batch(
        &texts,
        reg.backend().as_ref(),
        &ChunkConfig::default(),
        &TierConfig::default(),
        "turn",
    )
    .await
    .map_err(|e| ServeError::internal(format!("批量切分失败：{e}")))?;
    let chunk_ms = t_chunk.elapsed().as_millis();

    let mut sources: Vec<String> = Vec::new();
    let mut contents: Vec<String> = Vec::new();
    let mut vectors: Vec<Arc<Vec<f32>>> = Vec::new();
    let mut chain_keys: Vec<Option<String>> = Vec::new();
    let mut turn_last: Vec<(String, usize)> = Vec::with_capacity(req.turns.len());

    // 碎片 / 零信息：**不建球**。
    //
    // 早期这里给 `skipped` 的回合整条建球，注释写的是「对话碎片不该丢
    // ——它们在链上提供上下文」。但 `chunk_text` 内部已经把碎片判掉了，
    // 两处意图冲突，实际结果是「好」「继续」「第2条」全进了图，
    // 污染起始球选择（`docs/33` 第十四节）。
    //
    // 链不会因此断：`turn_last` 按 session 记「上一个**非碎片**回合的最后一球」，
    // 碎片轮直接跳过，下一轮接的是碎片之前的那一球。
    let skipped_turns: usize = batch
        .iter()
        .filter(|o| o.skipped.is_some() || o.segments.is_empty())
        .count();
    if skipped_turns > 0 {
        tracing::info!(skipped_turns, total = req.turns.len(), "部分回合判为碎片，未建球");
    }

    for (t, outcome) in req.turns.iter().zip(batch) {
        let src = SourceTurn {
            session_id: t.session_id.clone(),
            turn_idx: t.turn_idx,
            session_idx: t.session_idx,
            role: t.role.clone(),
        }
        .encode();

        // 碎片 / 零信息：跳过，不建球，也不更新 `turn_last`（链跨过它继续）。
        if outcome.skipped.is_some() || outcome.segments.is_empty() {
            continue;
        }

        if outcome.index_ball.is_some() {
            tracing::warn!("归档文本达到 超大档，索引球未写入（当前仅支持段级落库）");
        }

        // 单段时内容用原文：`chunk_text` 会 trim 句子边界，
        // 写回去会让内容和用户输入不一致（影响后续去重与回源）。
        if outcome.segments.len() == 1 {
            sources.push(src);
            contents.push(t.content.clone());
            vectors.push(Arc::new(outcome.segments[0].embedding.clone()));
            chain_keys.push(Some(t.session_id.clone()));
        } else {
            for seg in &outcome.segments {
                sources.push(src.clone());
                contents.push(seg.text.clone());
                vectors.push(Arc::new(seg.embedding.clone()));
                chain_keys.push(Some(t.session_id.clone()));
            }
        }
        turn_last.push((t.session_id.clone(), contents.len() - 1));
    }

    let items: Vec<NewBall<'_>> = contents
        .iter()
        .zip(vectors.iter())
        .zip(sources.iter())
        .zip(chain_keys.iter())
        .map(|(((c, v), src), key)| NewBall {
            content: c,
            embedding: v.as_slice(),
            size: 1.0,
            source: TurnId(src.clone()),
            chain_key: key.clone(),
        })
        .collect();

    let t_create = std::time::Instant::now();
    let ids = st
        .core
        .create_turn_balls_batch(&st.storage, &items, reg.link_weight())
        .await
        .map_err(ServeError::internal)?;
    let create_ms = t_create.elapsed().as_millis();
    tracing::info!(
        turns = req.turns.len(),
        segments = contents.len(),
        // `total_ms` 是 handler 内部总耗时（从进函数到建完球）；
        // 中间件 `http` span 的 `http_ms` 比它大，差值是反序列化与响应序列化。
        total_ms = started.elapsed().as_millis() as u64,
        chunk_ms,
        create_ms,
        "archive_batch 分段耗时"
    );

    // 保持与单条 archive 的链式语义一致：记下每个会话的最后一球
    if reg.link_weight().is_some() {
        for (session_id, last_idx) in &turn_last {
            if let Some(id) = ids.get(*last_idx) {
                st.set_last_ball(session_id, *id);
            }
        }
    }

    if let Ok(version) = st.storage.graph_version().await {
        reg.publish(crate::event::GraphEvent::GraphChanged {
            graph_version: version,
            reason: "archive_batch",
        });
    }

    Ok(Json(ArchiveBatchResp {
        memory_ids: ids
            .iter()
            .map(|i| dto::encode_ball_id(*i))
            .collect(),
        elapsed_ms: started.elapsed().as_millis() as u64,
    }))
}

// ============================================================
// /mem/recall 与 /mem/inject 的公共部分
// ============================================================

/// 召回结果：两个端点共用，只是后续「怎么用」不同
struct RecallOutcome {
    request_id: String,
    /// 空结果（`NoStartingBalls`）时为 `None`
    output: Option<dayu_core::RecallOutput>,
    elapsed_ms: u64,
}

/// 召回的共同部分：解析 profile → 拨时钟 → 嵌入 → 调内核 → 记轨迹
///
/// 与 `/mem/recall`、`/mem/inject` 的差异无关的部分全部在这里。
/// 空结果不当作错误：`NoStartingBalls` 是「没想起来」，不是故障。
async fn do_recall(
    reg: &Arc<Registry>,
    req: &RecallReq,
    trace: &TraceId,
) -> ServeResult<RecallOutcome> {
    let started = Instant::now();
    reg.touch();
    let st = reg
        .state(&req.profile)
        .await
        .map_err(ServeError::internal)?;
    // 提问时刻决定「现在几点」：衰减、归档判断都按它算
    if let Some(t) = req
        .as_of_date
        .as_ref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    {
        reg.set_clock(t.with_timezone(&chrono::Utc));
    }
    let t_embed = Instant::now();
    let qvec = reg
        .embed_cached(&req.query)
        .await
        .map_err(ServeError::internal)?;
    // 嵌入是 HTTP 往返（本地 LM Studio），单次 80-320ms，
    // 与 search 的十几毫秒不在一个量级。不单独计时就只能看到「召回 300ms」。
    tracing::Span::current().record("embed_ms", t_embed.elapsed().as_millis() as u64);

    // 用带 qid 的版本：`request_id` 要能被 `/graph/activation/{id}` 反查。
    // qid 来自 `X-Request-Id` 头——同一轮里归档和召回因此共享一个 id，
    // 日志按它 grep 就能看到完整时序。客户端没传时中间件已经生成好了。
    let qid = QueryId::from_input(Some(&trace.0));
    let request_id = qid.0.clone();
    let output = match st
        .core
        .recall_with_qid(&st.storage, &qvec, qid, Some(&req.query))
        .await
    {
        Ok(o) => Some(o),
        // 「没有起始球」是正常状态——查不到相关记忆不是故障。
        // 把它当 500 会让 harness 无法区分「检索为空」与「服务挂了」。
        Err(CoreError::Flow(FlowError::NoStartingBalls)) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            // 空结果也记轨迹：「为什么什么都没想起来」同样需要能回放
            reg.traces()
                .record(crate::trace::ActivationTrace::build(
                    request_id.clone(),
                    req.query.clone(),
                    &[],
                    Vec::new(),
                    elapsed_ms,
                ));
            return Ok(RecallOutcome {
                request_id,
                output: None,
                elapsed_ms,
            });
        }
        Err(e) => return Err(ServeError::internal(e)),
    };

    Ok(RecallOutcome {
        request_id,
        output,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

// ============================================================
// /mem/recall
// ============================================================

async fn recall(
    State(reg): State<Arc<Registry>>,
    Extension(trace): Extension<TraceId>,
    Json(req): Json<RecallReq>,
) -> ServeResult<Json<RecallResp>> {
    let started = Instant::now();
    let outcome = do_recall(&reg, &req, &trace).await?;
    let RecallOutcome {
        request_id,
        output,
        ..
    } = outcome;
    let Some(output) = output else {
        return Ok(Json(RecallResp {
            request_id,
            memories: Vec::new(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        }));
    };

    let st = reg
        .state(&req.profile)
        .await
        .map_err(ServeError::internal)?;
    // 嵌入向量只用于诊断字段 `semantic_sim`，重算一次比把 qvec 穿过两层更直接。
    // 命中缓存时开销可忽略（`embed_cached` 有 LRU）。
    let qvec = reg
        .embed_cached(&req.query)
        .await
        .map_err(ServeError::internal)?;

    // 注入块顺序即流动的排序结果；同一球可能出现在多个块里，按首次出现去重。
    // 去重时保留首次命中的档位与跳数——那是这个球「怎么被想起来」的记录。
    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<(BallId, &'static str, usize)> = Vec::new();
    for block in &output.injection_blocks {
        let tier = confidence_str(block.confidence);
        for (k, id) in block
            .ball_ids
            .iter()
            .enumerate()
        {
            if seen.insert(*id) {
                let hop = block
                    .hops
                    .get(k)
                    .copied()
                    .unwrap_or(0);
                rows.push((*id, tier, hop));
            }
        }
    }
    rows.truncate(req.top_k);

    let now = st.core.now();
    let decay_days = st
        .core
        .config()
        .ball_stability_decay_days;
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
            session_id: source
                .as_ref()
                .map(|s| s.session_id.clone()),
            turn_idx: source
                .as_ref()
                .map(|s| s.turn_idx),
            session_idx: source
                .as_ref()
                .map(|s| s.session_idx),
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
    let injected: Vec<String> = memories
        .iter()
        .map(|m| m.memory_id.clone())
        .collect();
    reg.traces()
        .record(crate::trace::ActivationTrace::build(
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
// /mem/inject
// ============================================================

/// 召回并直接返回可注入对话的文本
///
/// 与 `/mem/recall` 的分工：那个返回球列表供观测（GUI 高亮、评测统计），
/// 这个返回内核已经拼好的注入文本，调用方不需要知道四档措辞、
/// 24 字主题截断、块与球的层级关系。
///
/// 为什么是 `text/plain` 而不是 JSON：调用方要的就是一段能直接塞进
/// `messages` 的字符串，包一层 `{"text": ...}` 只是多一次解包。
/// `request_id` 通过 `X-Request-Id` 头透出，保留 `/graph/activation/{id}` 反查。
async fn inject(
    State(reg): State<Arc<Registry>>,
    Extension(trace): Extension<TraceId>,
    Json(req): Json<RecallReq>,
) -> ServeResult<impl IntoResponse> {
    let outcome = do_recall(&reg, &req, &trace).await?;
    let text = outcome
        .output
        .as_ref()
        .map(|o| {
            o.injection_blocks
                .iter()
                .map(|b| b.rendered.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        })
        .unwrap_or_default();

    // 空结果也记轨迹：与 `/mem/recall` 一致，
    // 否则「注入过但什么都没给」在 `/graph/activation` 里查不到。
    if let Some(output) = outcome.output.as_ref() {
        reg.traces()
            .record(crate::trace::ActivationTrace::build(
                outcome.request_id.clone(),
                req.query.clone(),
                &output.lit_balls,
                output
                    .injection_blocks
                    .iter()
                    .flat_map(|b| b.ball_ids.iter())
                    .map(|id| dto::encode_ball_id(*id))
                    .collect(),
                outcome.elapsed_ms,
            ));
    }

    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string()),
            (HeaderName::from_static("x-request-id"), outcome.request_id),
        ],
        text,
    ))
}

// ============================================================
// /mem/correct
// ============================================================

#[tracing::instrument(
    name = "correct",
    skip(reg, req),
    fields(trace_id = %trace.0, target = %req.target)
)]
async fn correct(
    State(reg): State<Arc<Registry>>,
    Extension(trace): Extension<TraceId>,
    Json(req): Json<CorrectReq>,
) -> ServeResult<Json<CorrectResp>> {
    reg.touch();
    let ball_id = dto::decode_ball_id(&req.target)
        .ok_or_else(|| ServeError::BadRequest(format!("非法 memory_id：{}", req.target)))?;
    let st = reg
        .state(&req.profile)
        .await
        .map_err(ServeError::internal)?;

    let op = match req.action {
        CorrectAction::Negate { severity } => CorrectionOp::Negate {
            ball_id,
            severity,
            reason: req.reason,
        },
        CorrectAction::Confirm => CorrectionOp::Confirm {
            ball_id,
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
        st.core.now(),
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
