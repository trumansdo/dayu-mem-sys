//! `dayu-serve`：把大禹记忆引擎包成 HTTP 服务，供外部 Agent 与评测 harness 调用
//!
//! 本文件只做三件事：解析参数 → 装配依赖 → 交给 `server::run`。
//! 业务逻辑都在库（`lib.rs` 导出的模块）里，以便集成测试直接构造 `Router`。

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use dayu_config::ConfigManager;
use dayu_serve::cli::{self, Args};
use dayu_serve::preset;
use dayu_serve::state::Registry;
use dayu_serve::{consolidate, server};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")))
        .with_writer(std::io::stderr)
        .init();

    let args = Args::parse();
    let link_weight = cli::parse_link_weight(&args.link_weight)?;
    let resolved = preset::resolve(&args)?;

    let manager = ConfigManager::from_file(&resolved.config)
        .with_context(|| format!("加载配置失败：{}", resolved.config.display()))?;
    let config = manager.snapshot();

    let backend = dayu_core::load_embedding_backend(&config)
        .await
        .context("加载嵌入后端失败")?;
    tracing::info!("嵌入后端就绪：dim={} model={}", backend.dimension(), config.embedding_api_model);

    let reg = Arc::new(Registry::new(config, backend, resolved.store_dir.clone(), link_weight)?);
    tracing::info!(
        "服务就绪：dim={} store_dir={} link_weight={:?} preset={:?}",
        reg.dim(),
        resolved.store_dir.display(),
        link_weight,
        args.preset
    );

    // 离线巩固的定时调度（`consolidation.enabled = false` 时直接返回 None）
    let _consolidator = consolidate::spawn(Arc::clone(&reg));

    // 前端资源目录：预设开启前端时挂 `web/dist`
    let frontend = resolved
        .frontend
        .then(|| PathBuf::from("web/dist"));
    server::run(reg, resolved.listen, frontend).await
}
