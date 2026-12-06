//! `/graph/*`：只读可观测
//!
//! 两个关注点分开：
//! - `/graph/snapshot` 给可视化：球坐标、大小、状态
//! - `/graph/layout/status` 给前端判断「要不要等布局算完」
//!
//! 布局按 `graph_version` 缓存：图没变就不重算。5000 球一次布局约 1–2s，
//! 每次请求都算会让前端每次刷新都卡住。

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use axum::{Json, Router};
use dayu_domain::traits::StorageBackend;
use dayu_domain::types::{Ball, BallId, BallStatus, Pipe};
use serde::{Deserialize, Serialize};

use crate::api::dto;
use crate::error::{ServeError, ServeResult};
use crate::layout::Layout;
use crate::state::Registry;

/// 组装 `/graph` 路由
pub fn routes() -> Router<Arc<Registry>> {
    Router::new()
        .route("/graph/snapshot", get(snapshot))
        .route("/graph/ball/{id}", get(ball_detail))
        .route("/graph/layout/status", get(layout_status))
        .route("/graph/activation/{request_id}", get(activation))
        .route("/graph/activation", get(recent_activations))
        .route("/graph/stream", get(stream))
}

fn default_profile() -> String {
    crate::state::DEFAULT_PROFILE.to_string()
}

#[derive(Deserialize)]
struct SnapshotQuery {
    #[serde(default = "default_profile")]
    profile: String,
    /// 最多返回多少个球（0 = 不限）。可视化只需要能画出来的量级，
    /// 全量返回会让 10 万球的图传 50MB JSON。
    #[serde(default)]
    limit: usize,
}

#[derive(Serialize)]
struct BallNode {
    id: String,
    x: f64,
    y: f64,
    z: f64,
    /// 存储大小
    size: f64,
    /// 衰减后有效大小
    size_effective: f64,
    /// 被点亮次数（可视化里映射为亮度）
    lit_count: u64,
    status: &'static str,
}

#[derive(Serialize)]
struct PipeEdge {
    a: String,
    b: String,
    /// 管道粗细（可视化里映射为线宽）
    w: f64,
}

#[derive(Serialize)]
struct Aggregates {
    ball_total: usize,
    ball_active: usize,
    ball_archived: usize,
    pipe_count: usize,
}

#[derive(Serialize)]
struct SnapshotResp {
    profile: String,
    /// 布局版本号：前端靠它判断要不要重拉
    layout_version: u64,
    /// 布局耗时（毫秒）
    layout_ms: u64,
    /// 是否被 `limit` 截断
    truncated: bool,
    balls: Vec<BallNode>,
    pipes: Vec<PipeEdge>,
    aggregates: Aggregates,
}

/// 图快照
///
/// 坐标来自布局缓存；缓存版本与 `graph_version` 不一致时重算。
/// 重算在 `spawn_blocking` 里跑——布局是 CPU 密集的纯计算，
/// 直接在 async 任务里跑会阻塞整个 executor。
async fn snapshot(State(reg): State<Arc<Registry>>, Query(q): Query<SnapshotQuery>) -> ServeResult<Json<SnapshotResp>> {
    reg.touch();
    let st = reg
        .state(&q.profile)
        .await
        .map_err(ServeError::internal)?;

    let version = st
        .storage
        .graph_version()
        .await
        .map_err(ServeError::internal)?;

    let layout = match st.cached_layout(version) {
        Some(l) => l,
        None => {
            let balls = st
                .core
                .list_balls(&st.storage, None)
                .await
                .map_err(ServeError::internal)?;
            let pipes = st
                .core
                .list_pipes(&st.storage)
                .await
                .map_err(ServeError::internal)?;
            let computed = tokio::task::spawn_blocking(move || crate::layout::compute(&balls, &pipes))
                .await
                .map_err(ServeError::internal)?;
            st.store_layout(version, computed);
            st.cached_layout(version)
                .ok_or_else(|| ServeError::internal("布局缓存写入后读取失败"))?
        }
    };

    // 快照需要的球与管道（只读一次，供聚合与渲染共用）
    let balls = st
        .core
        .list_balls(&st.storage, None)
        .await
        .map_err(ServeError::internal)?;
    let pipes = st
        .core
        .list_pipes(&st.storage)
        .await
        .map_err(ServeError::internal)?;

    let (balls, truncated) = apply_limit(balls, q.limit);
    let now = st.core.now();
    let decay_days = st
        .core
        .config()
        .ball_stability_decay_days;

    let nodes = build_nodes(&balls, &layout, now, decay_days);
    let edges = build_edges(&pipes);
    let aggregates = Aggregates {
        ball_total: layout.ball_count,
        ball_active: balls
            .iter()
            .filter(|b| b.status == BallStatus::Active)
            .count(),
        ball_archived: balls
            .iter()
            .filter(|b| b.status == BallStatus::Archived)
            .count(),
        pipe_count: pipes.len(),
    };

    Ok(Json(SnapshotResp {
        profile: q.profile,
        layout_version: version,
        layout_ms: layout.duration_ms,
        truncated,
        balls: nodes,
        pipes: edges,
        aggregates,
    }))
}

#[derive(Serialize)]
struct PipeRef {
    /// 对端球 id
    peer: String,
    /// 对端内容摘要（前 40 字）
    peer_preview: String,
    w: f64,
}

#[derive(Serialize)]
struct BallDetailResp {
    id: String,
    /// 主内容（`content_list` 首条）
    content: String,
    /// 全部内容条目（合并后的球会有多条）
    contents: Vec<String>,
    size: f64,
    size_ceiling: f64,
    size_effective: f64,
    stability_days: f64,
    lit_count: u64,
    status: &'static str,
    domain: Option<String>,
    created_at: String,
    last_watered: String,
    /// 关联管道，按粗细降序
    pipes: Vec<PipeRef>,
}

/// 单球详情
///
/// 点击拾取用。管道按粗细降序——一个球可能有几百条边，
/// 前端只展示前几条最强的关联，弱关联没信息量。
async fn ball_detail(
    State(reg): State<Arc<Registry>>,
    Path(raw_id): Path<String>,
    Query(q): Query<StatsQuery>,
) -> ServeResult<Json<BallDetailResp>> {
    reg.touch();
    let id = dto::decode_ball_id(&raw_id).ok_or_else(|| ServeError::ProfileNotFound(format!("非法球 id：{raw_id}")))?;
    let st = reg
        .state(&q.profile)
        .await
        .map_err(ServeError::internal)?;

    let ball = st
        .core
        .get_ball(&st.storage, id)
        .await
        .map_err(ServeError::internal)?
        .ok_or_else(|| ServeError::ProfileNotFound(format!("球不存在：{raw_id}")))?;

    let pipes = st
        .core
        .list_pipes(&st.storage)
        .await
        .map_err(ServeError::internal)?;

    // 对端摘要需要内容，而 `list_pipes` 只给 id。一次性取全部球建索引，
    // 比每条边单独 `get_ball` 少几百次往返。
    let all = st
        .core
        .list_balls(&st.storage, None)
        .await
        .map_err(ServeError::internal)?;
    let preview = |bid: BallId| -> String {
        all.iter()
            .find(|b| b.id == bid)
            .map(|b| dto::primary_content(&b.content_list))
            .unwrap_or_default()
    };

    let mut refs: Vec<PipeRef> = pipes
        .iter()
        .filter(|p| p.a == id || p.b == id)
        .map(|p| {
            let peer = if p.a == id { p.b } else { p.a };
            let text = preview(peer);
            PipeRef {
                peer: dto::encode_ball_id(peer),
                peer_preview: text.chars().take(40).collect(),
                w: p.pipe_base_thickness,
            }
        })
        .collect();
    refs.sort_by(|x, y| y.w.total_cmp(&x.w));

    let now = st.core.now();
    let decay_days = st
        .core
        .config()
        .ball_stability_decay_days;

    Ok(Json(BallDetailResp {
        id: dto::encode_ball_id(ball.id),
        content: dto::primary_content(&ball.content_list),
        contents: ball
            .content_list
            .iter()
            .map(|c| c.text.clone())
            .collect(),
        size: ball.ball_stored_size,
        size_ceiling: ball.ball_size_ceiling,
        size_effective: ball.size_effective(now, decay_days),
        stability_days: ball.ball_stability,
        lit_count: ball.lit_count,
        status: ball_status_str(ball.status),
        domain: ball.domain.clone(),
        created_at: ball.created_at.to_rfc3339(),
        last_watered: ball.last_watered.to_rfc3339(),
        pipes: refs,
    }))
}

#[derive(Serialize)]
struct LayoutStatusResp {
    ready: bool,
    ball_count: usize,
    layout_ms: u64,
    layout_version: u64,
    /// 当前图的版本号；与 `layout_version` 不一致说明布局已过期
    graph_version: u64,
}

async fn layout_status(
    State(reg): State<Arc<Registry>>,
    Query(q): Query<StatsQuery>,
) -> ServeResult<Json<LayoutStatusResp>> {
    reg.touch();
    let st = reg
        .state(&q.profile)
        .await
        .map_err(ServeError::internal)?;
    let graph_version = st
        .storage
        .graph_version()
        .await
        .map_err(ServeError::internal)?;
    let cached = st.cached_layout(graph_version);

    Ok(Json(LayoutStatusResp {
        ready: cached.is_some(),
        ball_count: cached
            .as_ref()
            .map(|l| l.ball_count)
            .unwrap_or(0),
        layout_ms: cached
            .as_ref()
            .map(|l| l.duration_ms)
            .unwrap_or(0),
        layout_version: if cached.is_some() { graph_version } else { 0 },
        graph_version,
    }))
}

#[derive(Deserialize)]
struct StatsQuery {
    #[serde(default = "default_profile")]
    profile: String,
}

// ============================================================
// /graph/stream（SSE）
// ============================================================

/// 实时事件流
///
/// 只推「发生了什么」的最小信息，不推完整图快照——
/// 每次事件推全量图会让 5000 球的会话每秒传几十 MB。
/// 前端收到 `graph_changed` 后自己决定要不要重拉。
///
/// `KeepAlive` 每 15s 发一次注释行：中间的代理和浏览器会掐掉
/// 长时间无数据的连接。
async fn stream(
    State(reg): State<Arc<Registry>>,
) -> Sse<impl futures_core::Stream<Item = Result<Event, std::convert::Infallible>>> {
    use tokio_stream::StreamExt;
    use tokio_stream::wrappers::BroadcastStream;

    reg.touch();
    let rx = reg.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(ev) => {
            let name = ev.name();
            match serde_json::to_string(&ev) {
                Ok(json) => Some(Ok(Event::default()
                    .event(name)
                    .data(json))),
                Err(e) => {
                    tracing::warn!(error = %e, "事件序列化失败，跳过");
                    None
                }
            }
        }
        // 客户端跟不上导致丢消息：不是错误，继续推后续事件
        Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(n)) => {
            tracing::debug!(skipped = n, "SSE 客户端落后，丢弃旧事件");
            None
        }
    });

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(std::time::Duration::from_secs(15))
            .text("keep-alive"),
    )
}

// ============================================================
// /graph/activation
// ============================================================

/// 单次召回的完整点亮路径
///
/// `request_id` 来自 `/mem/recall` 的响应。查不到时 404——
/// 轨迹是环形保留的，超过 100 轮就会被挤掉。
async fn activation(
    State(reg): State<Arc<Registry>>,
    Path(request_id): Path<String>,
) -> ServeResult<Json<crate::trace::ActivationTrace>> {
    reg.touch();
    reg.traces()
        .get(&request_id)
        .map(Json)
        .ok_or_else(|| ServeError::ProfileNotFound(format!("轨迹不存在或已过期：{request_id}")))
}

#[derive(Deserialize)]
struct RecentQuery {
    #[serde(default = "default_recent")]
    n: usize,
}

fn default_recent() -> usize {
    20
}

/// 最近的若干条轨迹（新的在前），用于可视化面板的「最近流动」列表
async fn recent_activations(
    State(reg): State<Arc<Registry>>,
    Query(q): Query<RecentQuery>,
) -> Json<Vec<crate::trace::ActivationTrace>> {
    reg.touch();
    Json(
        reg.traces()
            .recent(q.n.min(100)),
    )
}

// ============================================================
// 组装
// ============================================================

/// 按 `limit` 截断球列表
///
/// 截断时优先保留 `Active`——归档球在可视化里是灰的，
/// 挤掉活跃球会让图看起来「全是死的」。
fn apply_limit(mut balls: Vec<Ball>, limit: usize) -> (Vec<Ball>, bool) {
    if limit == 0 || balls.len() <= limit {
        return (balls, false);
    }
    balls.sort_by_key(|b| (b.status != BallStatus::Active, std::cmp::Reverse(b.lit_count)));
    balls.truncate(limit);
    (balls, true)
}

fn build_nodes(balls: &[Ball], layout: &Layout, now: chrono::DateTime<chrono::Utc>, decay_days: f64) -> Vec<BallNode> {
    balls
        .iter()
        .map(|b| {
            // 布局里没有的球（维度不一致被跳过）给一个确定性的占位坐标，
            // 而不是随机——随机会让前端每次刷新都看到球在跳。
            let pos = layout
                .positions
                .get(&b.id)
                .copied()
                .unwrap_or_else(|| {
                    let h =
                        b.id.0
                            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
                    let f = |shift: u32| {
                        let x = ((h >> shift) & 0xFFFF) as f64 / 65535.0;
                        x * 2.0 - 1.0
                    };
                    [f(0), f(16), f(32)]
                });
            BallNode {
                id: dto::encode_ball_id(b.id),
                x: pos[0],
                y: pos[1],
                z: pos[2],
                size: b.ball_stored_size,
                size_effective: b.size_effective(now, decay_days),
                lit_count: b.lit_count,
                status: ball_status_str(b.status),
            }
        })
        .collect()
}

fn build_edges(pipes: &[Pipe]) -> Vec<PipeEdge> {
    pipes
        .iter()
        .map(|p| PipeEdge {
            a: dto::encode_ball_id(p.a),
            b: dto::encode_ball_id(p.b),
            w: p.pipe_base_thickness,
        })
        .collect()
}

fn ball_status_str(s: BallStatus) -> &'static str {
    match s {
        BallStatus::Active => "active",
        BallStatus::Archived => "archived",
        BallStatus::Contested => "contested",
        BallStatus::Deleted => "deleted",
    }
}

/// 未使用但保留：布局输入需要 `BallId` 集合时用
#[allow(dead_code)]
fn ball_ids(balls: &[Ball]) -> Vec<BallId> {
    balls
        .iter()
        .map(|b| b.id)
        .collect()
}
