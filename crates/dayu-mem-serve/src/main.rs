//! `dayu-mem-serve`：把大禹记忆引擎包成 HTTP 服务，供外部 Agent 与评测 harness 调用
//!
//! 本文件只做三件事：解析参数 → 装配依赖 → 交给 `server::run`。
//! 业务逻辑都在库（`lib.rs` 导出的模块）里，以便集成测试直接构造 `Router`。

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use dayu_config::ConfigManager;
use dayu_mem_serve::cli::{self, Args};
use dayu_mem_serve::preset;
use dayu_mem_serve::state::Registry;
use dayu_mem_serve::{consolidate, server};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let link_weight = cli::parse_link_weight(&args.link_weight)?;
    let resolved = preset::resolve(&args)?;

    let manager = ConfigManager::from_file(&resolved.config)
        .with_context(|| format!("加载配置失败：{}", resolved.config.display()))?;
    let config = manager.snapshot();

    // --- 日志必须在其他一切之前就绪 ---
    //
    // 之前这里只有一行 `tracing_subscriber::fmt()...init()`，写 stderr。
    // 发布包里用户双击 exe，日志全在控制台窗口，关窗即失。现在改成
    // 落到 `<安装根>/logs/dayu.YYYY-MM-DD.log`（JSON，按天轮转），
    // 同时保留控制台输出。
    //
    // 优先级：命令行 > config.toml > 默认值。
    let log_dir = resolved
        .log_dir
        .clone()
        .or_else(|| (!config.log_dir.is_empty()).then(|| PathBuf::from(&config.log_dir)))
        .unwrap_or_else(|| PathBuf::from("logs"));
    let log_dir = dayu_config::paths::resolve(&log_dir);
    let log_level = resolved
        .log_level
        .clone()
        .or_else(|| (!config.log_level.is_empty()).then(|| config.log_level.clone()))
        .unwrap_or_else(|| "info".to_string());

    // guard 必须活到 main 结束：它持有非阻塞写入线程，提前 drop 会丢尾部日志。
    let _log_guard = dayu_observability::init(
        &log_dir.to_string_lossy(),
        &log_level,
        config.log_retention_days,
        config.metrics_enabled,
        config.metrics_retention_days,
    )
    .map_err(|e| anyhow::anyhow!("初始化日志失败（{e}）：{}", log_dir.display()))?;

    tracing::info!(
        "日志就绪：dir={} level={}",
        log_dir.display(),
        log_level
    );

    let backend = dayu_core::load_embedding_backend(&config)
        .await
        .context("加载嵌入后端失败")?;
    tracing::info!("嵌入后端就绪：dim={} model={}", backend.dimension(), config.embedding_api_model);

    // 增强通道（docs/35）：按配置加载，关闭时返回 None
    let multivec = dayu_core::load_multivec_backend(&config).context("加载多向量后端失败")?;
    let lexical = if config.lexical.enabled {
        tracing::info!(
            "BM25 词面通道已启用（k1={}, b={}，每 profile 一个库）",
            config.lexical.k1,
            config.lexical.b
        );
        Some(dayu_lexical::Bm25Params {
            k1: config.lexical.k1,
            b: config.lexical.b,
        })
    } else {
        None
    };

    let reg = Arc::new(Registry::with_channels(
        config,
        backend,
        multivec,
        lexical,
        resolved.store_dir.clone(),
        link_weight,
    )?);
    tracing::info!(
        "服务就绪：dim={} store_dir={} link_weight={:?} preset={:?}",
        reg.dim(),
        resolved.store_dir.display(),
        link_weight,
        args.preset
    );

    // 离线巩固的定时调度（`consolidation.enabled = false` 时直接返回 None）
    let _consolidator = consolidate::spawn(Arc::clone(&reg));

    // 前端资源目录
    //
    // `embedded-frontend` 开启时，`web/dist` 的全部文件在编译期被 RustEmbed
    // 打进二进制（见 `lib.rs` 的 `Assets`），运行时不需要任何目录。此时
    // `frontend` 只作「要不要挂前端路由」的开关，用空 `PathBuf` 表示。
    //
    // 未开启时（`--no-default-features` 的裁剪构建），从 CWD 下的
    // `web/dist` 提供，仅供开发期 `trunk serve` 之外的场景使用。
    #[cfg(feature = "embedded-frontend")]
    let frontend = resolved.frontend.then(PathBuf::new);
    #[cfg(not(feature = "embedded-frontend"))]
    let frontend = resolved.frontend.then(|| PathBuf::from("web/dist"));

    server::run(reg, resolved.listen, frontend).await
}
