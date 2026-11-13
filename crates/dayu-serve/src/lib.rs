//! `dayu-serve` 库入口
//!
//! 二进制 `main.rs` 只做参数解析与进程装配，真正的业务逻辑都在这里，
//! 以便集成测试可以直接构造 `Router` 而不必拉起真实监听端口。

pub mod api;
pub mod cli;
pub mod consolidate;
pub mod error;
pub mod preset;
pub mod server;
pub mod state;
pub mod layout;
pub mod trace;
pub mod event;

/// 单文件嵌入的前端资源（`embedded-frontend` feature 开启时才有）
#[cfg(feature = "embedded-frontend")]
pub mod embedded;
