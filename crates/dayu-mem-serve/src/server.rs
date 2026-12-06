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
pub async fn run(reg: Arc<Registry>, addr: SocketAddr, frontend: Option<PathBuf>) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("绑定 {addr} 失败"))?;
    let port = listener.local_addr()?.port();

    announce_ready(port)?;

    // 前端资源的来源分两种，日志要说清楚，否则看日志的人会以为
    // 「前端资源：」后面空着是出了 bug。
    #[cfg(feature = "embedded-frontend")]
    if frontend.is_some() {
        tracing::info!("前端资源：编译期嵌入二进制");
    }
    #[cfg(not(feature = "embedded-frontend"))]
    if let Some(dist) = &frontend {
        tracing::info!("前端资源：{}", dist.display());
    }

    axum::serve(listener, api::router(Arc::clone(&reg), frontend))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP 服务异常退出")?;

    // 优雅关闭后补一次无条件刷盘。存储后端按 `storage_flush_every_n`
    // 降频，最多有 n 次写入的索引增量没落盘——数据本体在 WAL 里不会丢，
    // 但索引不刷就要在下次启动时重建。
    tracing::info!("HTTP 已停止，开始刷盘");
    reg.flush_all();
    tracing::info!("刷盘完成，退出");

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
