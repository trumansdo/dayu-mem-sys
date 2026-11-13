//! `/graph/*`：只读可观测
//!
//! S1 阶段为空壳——先占位，S4 实现布局与快照后才挂载路由。
//! 保留模块是为了让 `api.rs` 的子模块声明稳定，后续阶段只改这个文件。

use std::sync::Arc;

use axum::Router;

use crate::state::Registry;

/// 组装 `/graph` 路由（暂空）
pub fn routes() -> Router<Arc<Registry>> {
    Router::new()
}
