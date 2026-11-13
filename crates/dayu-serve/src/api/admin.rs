//! `/admin/*`：运维接口
//!
//! 本阶段（S1）仍是旧路径 `/health` `/reset`，行为不变；
//! S2 才切到 `/admin/*` 并返回 JSON。

use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::error::{ServeError, ServeResult};
use crate::state::Registry;

/// 组装 `/admin` 路由
pub fn routes() -> Router<Arc<Registry>> {
    Router::new()
        .route("/health", get(health))
        .route("/reset", post(reset))
}

async fn health() -> &'static str {
    "ok"
}

#[derive(Deserialize)]
struct ResetReq {
    #[serde(default = "default_profile")]
    profile: String,
}

fn default_profile() -> String {
    crate::state::DEFAULT_PROFILE.to_string()
}

#[derive(Serialize)]
struct OkResp {
    ok: bool,
}

async fn reset(State(reg): State<Arc<Registry>>, Json(req): Json<ResetReq>) -> ServeResult<Json<OkResp>> {
    reg.touch();
    reg.reset(&req.profile)
        .map_err(ServeError::internal)?;
    Ok(Json(OkResp { ok: true }))
}
