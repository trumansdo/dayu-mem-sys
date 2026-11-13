//! 进程装配：监听、就绪通告、优雅退出
//!
//! `LISTENING <port>` 这一行是评测 harness 的唯一同步点：
//! `--listen 127.0.0.1:0` 由内核分配端口，harness 读这行拿真实端口。
//! 必须在 `axum::serve` 之前写出并 flush，否则 harness 可能永远等不到。

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;

use crate::api;
use crate::state::Registry;

/// 启动 HTTP 服务并阻塞直到收到中断信号
pub async fn run(
    reg: Arc<Registry>,
    addr: SocketAddr,
    frontend: Option<PathBuf>,
) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("绑定 {addr} 失败"))?;
    let port = listener.local_addr()?.port();

    announce_ready(port)?;

    if let Some(dist) = &frontend {
        tracing::info!("前端资源：{}", dist.display());
    }
    axum::serve(listener, api::router(reg, frontend))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP 服务异常退出")?;

    Ok(())
}

/// 向 stdout 打印就绪行并立即 flush
fn announce_ready(port: u16) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "LISTENING {port}")?;
    out.flush()
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("收到中断信号，正在退出");
}
