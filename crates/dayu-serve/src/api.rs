//! HTTP 端点组装
//!
//! 按职责分三个子模块，本文件只做拼装：
//! - `admin` — 运维（健康、重置、巩固）
//! - `mem`   — 业务（记忆的写、读、纠）
//! - `graph` — 只读可观测（图快照、流动轨迹）
//!
//! 用 `foo.rs` + `foo/bar.rs` 布局而非 `mod.rs`，符合项目级规范 19。

pub mod admin;
pub mod dto;
pub mod graph;
pub mod mem;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::middleware;

use crate::state::Registry;

/// 组装完整路由
///
/// `frontend` 为 `Some(dist)` 时挂载前端静态资源，并让未命中的路径
/// 回落到 `index.html`（SPA 路由需要）。`None` 时后端只提供 API——
/// 评测场景不需要前端，少一层文件服务少一份开销。
pub fn router(reg: Arc<Registry>, frontend: Option<PathBuf>) -> Router {
    let api = Router::new()
        .merge(admin::routes())
        .merge(mem::routes())
        .merge(graph::routes())
        .with_state(reg)
        // 套在所有路由外面：每个请求都拿到 `trace_id` 并回写响应头
        .layer(middleware::from_fn(crate::request_id::trace_middleware));

    match frontend {
        Some(dist) => {
            // 嵌入模式下 `dist` 只是一个「要不要挂前端」的开关，
            // 真正的文件已经在编译期进了二进制。
            #[cfg(feature = "embedded-frontend")]
            {
                let _ = dist;
                api.fallback(crate::embedded::serve)
            }
            #[cfg(not(feature = "embedded-frontend"))]
            {
                use tower_http::services::{ServeDir, ServeFile};
                let index = dist.join("index.html");
                // SPA 回落：`/graph/xxx` 这类前端路由没有对应文件，
                // 必须返回 index.html 让前端接管，而不是 404。
                let serve = ServeDir::new(&dist).fallback(ServeFile::new(index));
                api.fallback_service(serve)
            }
        }
        None => api,
    }
}
