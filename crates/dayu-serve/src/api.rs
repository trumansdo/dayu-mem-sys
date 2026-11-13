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

use std::sync::Arc;

use axum::Router;

use crate::state::Registry;

/// 组装完整路由
pub fn router(reg: Arc<Registry>) -> Router {
    Router::new()
        .merge(admin::routes())
        .merge(mem::routes())
        .merge(graph::routes())
        .with_state(reg)
}
