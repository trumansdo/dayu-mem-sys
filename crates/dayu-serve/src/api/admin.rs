//! `/admin/*`：运维接口
//!
//! 与业务接口分开的理由：这些接口要么改全局状态（reset）、要么耗时（sweep）、
//! 要么被监控轮询（health）。混在 `/mem/*` 里会让「业务失败」与「运维失败」
//! 在日志和告警里难以区分。

use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use dayu_domain::traits::StorageBackend;
use dayu_domain::types::BallStatus;
use serde::{Deserialize, Serialize};

use crate::error::{ServeError, ServeResult};
use crate::state::Registry;

/// 组装 `/admin` 路由
pub fn routes() -> Router<Arc<Registry>> {
    Router::new()
        .route("/admin/health", get(health))
        .route("/admin/reset", post(reset))
        .route("/admin/sweep", post(sweep))
        .route("/admin/stats", get(stats))
}

fn default_profile() -> String {
    crate::state::DEFAULT_PROFILE.to_string()
}

// ============================================================
// /admin/health
// ============================================================

#[derive(Serialize)]
struct HealthResp {
    status: &'static str,
    version: &'static str,
    uptime_secs: u64,
    dim: usize,
}

/// 健康检查
///
/// 返回 JSON 而不是纯文本 `ok`：监控需要区分「进程活着」与「后端就绪」，
/// 纯文本只能表达前者。`dim` 非零说明嵌入后端加载成功。
async fn health(State(reg): State<Arc<Registry>>) -> Json<HealthResp> {
    reg.touch();
    Json(HealthResp {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        uptime_secs: reg.uptime_secs(),
        dim: reg.dim(),
    })
}

// ============================================================
// /admin/reset
// ============================================================

#[derive(Deserialize)]
struct ResetReq {
    #[serde(default = "default_profile")]
    profile: String,
}

#[derive(Serialize)]
struct OkResp {
    ok: bool,
}

async fn reset(
    State(reg): State<Arc<Registry>>,
    Json(req): Json<ResetReq>,
) -> ServeResult<Json<OkResp>> {
    reg.touch();
    reg.reset(&req.profile).map_err(ServeError::internal)?;
    Ok(Json(OkResp { ok: true }))
}

// ============================================================
// /admin/sweep
// ============================================================

#[derive(Deserialize, Default)]
struct SweepReq {
    /// 预留：consolidate 尚未支持按 profile 过滤，先接受参数不报错
    #[serde(default)]
    #[allow(dead_code)]
    profile: Option<String>,
}

#[derive(Serialize)]
struct SweepResp {
    merged: usize,
    split: usize,
    pipes_added: usize,
    archived: usize,
    errors: usize,
}

/// 手动触发一轮巩固（合并 / 分裂 / 补边 / 归档）
///
/// 与定时任务走同一个 `run_once`，保证「手动」与「自动」行为一致——
/// 两套实现迟早会分叉。
async fn sweep(
    State(reg): State<Arc<Registry>>,
    body: Option<Json<SweepReq>>,
) -> ServeResult<Json<SweepResp>> {
    reg.touch();
    let _ = body; // profile 过滤尚未接入 consolidate，先接受参数不报错
    let report = crate::consolidate::run_once(&reg)
        .await
        .map_err(ServeError::internal)?;
    Ok(Json(SweepResp {
        merged: report.merged,
        split: report.split,
        pipes_added: report.pipes_added,
        archived: report.archived,
        errors: report.errors,
    }))
}

// ============================================================
// /admin/stats
// ============================================================

#[derive(Serialize)]
struct StatsResp {
    profile: String,
    ball_total: usize,
    ball_active: usize,
    ball_archived: usize,
    pipe_count: usize,
    graph_version: u64,
}

#[derive(Deserialize)]
struct StatsQuery {
    #[serde(default = "default_profile")]
    profile: String,
}

/// 图规模统计
///
/// `graph_version` 对外暴露的理由：可视化前端靠它判断「要不要重拉快照」，
/// 比轮询全量快照便宜得多。
async fn stats(
    State(reg): State<Arc<Registry>>,
    axum::extract::Query(q): axum::extract::Query<StatsQuery>,
) -> ServeResult<Json<StatsResp>> {
    reg.touch();
    let st = reg
        .state(&q.profile)
        .await
        .map_err(ServeError::internal)?;

    let all = st
        .core
        .list_balls(&st.storage, None)
        .await
        .map_err(ServeError::internal)?;
    let active = all
        .iter()
        .filter(|b| b.status == BallStatus::Active)
        .count();
    let archived = all
        .iter()
        .filter(|b| b.status == BallStatus::Archived)
        .count();
    let pipes = st
        .core
        .list_pipes(&st.storage)
        .await
        .map_err(ServeError::internal)?;
    let version = st
        .storage
        .graph_version()
        .await
        .map_err(ServeError::internal)?;

    Ok(Json(StatsResp {
        profile: q.profile,
        ball_total: all.len(),
        ball_active: active,
        ball_archived: archived,
        pipe_count: pipes.len(),
        graph_version: version,
    }))
}
