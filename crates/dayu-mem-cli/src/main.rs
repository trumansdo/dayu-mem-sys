//! dayu-mem-cli: 离线巩固 CLI
//!
//! 子命令：consolidate / merge / split / archive / decay-pipes / diagnose / reembed。
//! 不要求实时，可 CLI 化隔离复杂度。
//!
//! 所有子命令都需要嵌入后端（归档扫描要算 `size_effective`，诊断要算相似度），
//! 而系统已无 mock 回退，因此 `gguf-cuda` 是默认 feature。

#[cfg(not(any(
    feature = "onnx",
    feature = "http",
    feature = "gguf",
    feature = "gguf-cuda",
    feature = "test-support"
)))]
compile_error!("dayu-mem-cli 至少需要一个嵌入后端 feature：gguf / gguf-cuda / onnx / http / test-support");

mod diagnose;
mod scenario;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

/// 大禹水利记忆网络 · 离线巩固工具
#[derive(Parser)]
#[command(name = "dayu-mem")]
#[command(version = "0.1.0")]
#[command(about = "大禹水利记忆网络离线巩固与诊断工具")]
struct Cli {
    /// 配置文件路径
    #[arg(short, long, default_value = "config.toml")]
    config: PathBuf,

    /// profile 名：决定打开哪个库
    ///
    /// 与 `dayu-mem-serve` 是同一套概念：`<安装根>/out/serve-store/{profile}_dayu_mem.tdb`。
    /// 不传用 `human`。与 `--store` 互斥。
    #[arg(short = 'p', long, conflicts_with = "store")]
    profile: Option<String>,

    /// 直接指定库文件路径，覆盖 `--profile`
    ///
    /// 只在要操作非标准位置的库时用（比如测试产出的临时库）。
    /// 相对路径基于安装根目录。
    #[arg(short, long)]
    store: Option<PathBuf>,

    /// 日志目录；相对路径基于安装根目录（`config.toml` 所在目录）
    ///
    /// 不传则用配置文件里的 `log_dir`，再没有就是 `logs`。
    #[arg(long)]
    log_dir: Option<PathBuf>,

    /// 日志级别（`info` / `debug` / `info,dayu_flow=debug` 这类 EnvFilter 语法）
    ///
    /// 不传则用配置文件里的 `log_level`。
    #[arg(long)]
    log_level: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 运行摘要巩固：对活跃球生成摘要
    Summaries {
        /// 每次运行最大球数
        #[arg(long, default_value = "100")]
        max_balls: usize,
    },
    /// 运行抽象巩固：从球中提取抽象概念
    Abstractions {
        #[arg(long, default_value = "50")]
        max_balls: usize,
    },
    /// 离线合并相似球（docs/32）
    ///
    /// 用 ANN 邻居建余弦图，取连通分量作为待合并簇；与处理顺序无关。
    /// 不传参数则用配置文件里的 `[merge]` 段。
    Merge {
        /// 相似度阈值（余弦），不传则用配置的 `merge.offline_threshold`
        #[arg(long)]
        threshold: Option<f64>,
        /// 一轮最多执行多少次合并，不传则用配置
        #[arg(long)]
        max_merges: Option<usize>,
        /// 一轮最多扫描多少个球，不传则用配置
        #[arg(long)]
        max_balls: Option<usize>,
        /// 试运行：只统计不落库
        #[arg(long)]
        dry_run: bool,
    },
    /// 拆分内聚度低的球（docs/01 条目 63）
    ///
    /// 判据：active 内容条数 ≥ `min_contents` 且两两平均余弦 < `cohesion_threshold`。
    /// 不传参数则用配置文件里的 `[split]` 段。
    Split {
        /// 内聚度阈值（余弦），不传则用配置的 `split.cohesion_threshold`
        #[arg(long)]
        cohesion_threshold: Option<f64>,
        /// 内容条数下限，不传则用配置
        #[arg(long)]
        min_contents: Option<usize>,
        /// 聚类阈值（余弦），不传则用配置
        #[arg(long)]
        cluster_threshold: Option<f64>,
        /// 一轮最多扫描多少个球，不传则用配置
        #[arg(long)]
        max_balls: Option<usize>,
        /// 一轮最多执行多少次分裂，不传则用配置
        #[arg(long)]
        max_splits: Option<usize>,
        /// 试运行：只统计不落库
        #[arg(long)]
        dry_run: bool,
    },
    /// 归档不活跃球
    ///
    /// 判定：`距 last_watered > inactive_days` 且 `size_effective < archive_size_threshold`。
    /// 另有容量兜底：活跃球超过 `max_balls` 时按有效大小升序强制归档。
    /// 不传参数则用配置文件里的 `[archive]` 段。
    ///
    /// 归档球仍可被检索到，命中即翻回 Active（无临时态）。
    Archive {
        /// 不活跃天数阈值（不传则用配置）
        #[arg(long)]
        inactive_days: Option<f64>,
        /// 活跃球数上限（不传则用配置）
        #[arg(long)]
        max_balls: Option<usize>,
    },
    /// 管道衰减：降低长期未使用管道的权重
    DecayPipes {
        /// 衰减因子（0-1）
        #[arg(long, default_value = "0.95")]
        factor: f64,
        /// 未使用天数阈值
        #[arg(long, default_value = "14")]
        unused_days: u32,
    },
    /// 运行诊断：输出结构化诊断信号
    Diagnose {
        /// 输出格式
        #[arg(long, default_value = "json")]
        format: String,
    },
    /// 场景测试：灌入 `test/scenarios/*.json`，按场景时间推进内核
    ///
    /// # 为什么要 CLI 子命令而不是 JS
    ///
    /// 场景要测「记忆在 7 天 / 1 年 / 3 年后还准不准」，要求内核 `now()` 跟着场景走。
    /// `MockClock::set()` 只能通过 `DayuCore::with_clock()` 注入，而 `.node` 的
    /// `init(toml)` 没有时钟入口——所以时间推进只能在 Rust 侧做。
    Scenario {
        /// 场景 JSON 路径
        #[arg(long)]
        input: PathBuf,
        /// 结果输出路径
        #[arg(long)]
        out: PathBuf,
        /// 库已存在时删掉重建
        ///
        /// 默认行为：库不存在就新建；已存在则**报错退出**，而不是静默删除。
        /// 场景库是「一次运行的状态快照」，误删就是丢掉整次实验的中间产物。
        #[arg(long)]
        rebuild: bool,
    },
    /// 重建向量：用当前模型重算维度不匹配的球的 embedding
    ///
    /// # 背景
    ///
    /// 球一旦建立，其 `embedding` 就绑定在生成它的模型上：不同维度（乃至同维不同模型）
    /// 的向量空间不可比。检索层已对维度不匹配的球「告警 + 跳过」，本命令负责把它们
    /// 真正迁移到新模型的向量空间。
    ///
    /// # 实现步骤
    ///
    /// 1. 读 config，构建 `OrtEmbeddingBackend`（维度由模型输出自动检测，不依赖配置）
    /// 2. 打开 `TriviumStorage`，遍历 Active 球
    /// 3. 跳过 `ball.embedding.len() == backend.dimension()` 的球（已在新空间）
    /// 4. 对不匹配的球：取 `content_list` 原文 → 按列表顺序拼接 → `embed()` → 替换 `embedding`
    /// 5. 只改 `embedding` 字段，`size` / `pipes` / `content_list` 均不动
    /// 6. 单事务批量提交；`--dry-run` 只统计不写回
    ///
    /// # 待定
    ///
    /// - 拼接 vs 逐条 embed 加权平均：当前按「顺序拼接」实现，语义简单可预测
    /// - 空 `content_list` 的球无法重算，计入 `failed` 并保留旧向量
    /// - 同维换模型无法靠维度区分，需后续给 Ball 加 `embedding_model` 指纹
    ///
    /// # 输出
    ///
    /// `total / skipped / reembedded / failed`
    Reembed {
        /// 只统计不写回（新库不会被创建）
        #[arg(long)]
        dry_run: bool,
        /// 最多迁移多少个球（0 = 不限）
        #[arg(long, default_value = "0")]
        max_balls: usize,
        /// 新库路径。省略时生成 `{store}.reembed-{时间戳}`
        #[arg(long)]
        to: Option<String>,
    },
    /// 库元数据操作（嵌入模型指纹）
    Meta {
        #[command(subcommand)]
        action: MetaAction,
    },
}

/// 库元数据子命令
#[derive(Subcommand)]
enum MetaAction {
    /// 为一个有数据但没有元数据的库认领模型
    ///
    /// 只有在**确认这个库是哪个模型建的**之后才该用。用错模型会让之后
    /// 所有检索静默出错——这也是为什么程序不自动认领。
    Adopt {
        /// 模型标识，如 `infinilabs/pizza-embed-zh-small-v1`
        #[arg(long)]
        model_id: String,
        /// 覆盖维度（默认从库里探测）
        #[arg(long)]
        dim: Option<usize>,
        /// 声明这个模型没有做 L2 归一化
        #[arg(long)]
        no_normalize: bool,
    },
    /// 查看库的元数据
    Show,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // --- 日志先于其他一切 ---
    //
    // 原来这里只有 `tracing_subscriber::fmt().init()`，只写 stdout。
    // 用户重定向到文件或者关掉终端，日志就没了。现在统一写到
    // `<安装根>/logs/dayu.YYYY-MM-DD.log`，同时保留控制台输出。
    //
    // 优先级：命令行 > config.toml > 默认值。
    let manager = dayu_config::ConfigManager::from_file_or_default(&cli.config)?;
    let config = manager.snapshot();

    let log_dir = cli
        .log_dir
        .clone()
        .or_else(|| (!config.log_dir.is_empty()).then(|| PathBuf::from(&config.log_dir)))
        .unwrap_or_else(|| PathBuf::from("logs"));
    let log_dir = dayu_config::paths::resolve(&log_dir);
    // profile 与 --store 二选一：前者是「名字」，后者是「路径」。
    // 两个都能打开任意库，但日常只用 --profile，与 serve 的语义一致。
    let store_path = match &cli.store {
        Some(p) => dayu_config::paths::resolve(p),
        None => dayu_config::paths::store_path_for(
            cli.profile.as_deref().unwrap_or(dayu_config::paths::DEFAULT_PROFILE),
        ),
    };
    // 库目录先建好：配置审计、元数据、WAL 都是往这个目录写文件，
    // 而发布形态下 `out/` 是运行时产物，解压后不存在。
    if let Some(parent) = store_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| anyhow::anyhow!("无法创建库目录 {}：{e}", parent.display()))?;
    }
    let log_level = cli
        .log_level
        .clone()
        .or_else(|| (!config.log_level.is_empty()).then(|| config.log_level.clone()))
        .unwrap_or_else(|| "info".to_string());

    // guard 必须活到 main 结束，否则非阻塞写入的尾部日志会丢。
    let _log_guard = dayu_observability::init(
        &log_dir.to_string_lossy(),
        &log_level,
        config.log_retention_days,
        config.metrics_enabled,
        config.metrics_retention_days,
    )
    .map_err(|e| anyhow::anyhow!("初始化日志失败（{e}）：{}", log_dir.display()))?;

    tracing::info!(
        config = %cli.config.display(),
        store = %store_path.display(),
        log_dir = %log_dir.display(),
        log_level = %log_level,
        "dayu-mem starting"
    );

    // 条目 9.7：配置变更审计（写日志文件，不进库）。
    // 放在命令分发之前——任何命令启动都该留下「这次配置和上次有什么不同」。
    if let Some(store) = store_path.to_str() {
        match dayu_config::audit::check_and_record(&config, store) {
            Ok(Some(audit)) => tracing::info!(
                version = audit.version,
                changed = audit.changes.len(),
                "配置已变更（详见 dayu::config_audit 日志）"
            ),
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "配置审计失败，继续执行"),
        }
    }

    match cli.command {
        Commands::Summaries { max_balls } => {
            // 返回错误而不是打印一句「骨架就位」：命令没做事却退出码 0，
            // 脚本与 CI 会把它当成成功。原来的提示还说「等待 TriviumDB
            // 存储接入」，而存储早就接入了——那是一句假话。
            anyhow::bail!(
                "`summaries` 尚未实现（max_balls={max_balls}）：离线摘要巩固算法未定，见 docs/03 §21.2。当前可用的离线巩固：merge / split / archive"
            );
        }
        Commands::Abstractions { max_balls } => {
            anyhow::bail!(
                "`abstractions` 尚未实现（max_balls={max_balls}）：抽象层巩固算法未定，见 docs/03 §21.2。当前可用的离线巩固：merge / split / archive"
            );
        }
        Commands::Merge {
            threshold,
            max_merges,
            max_balls,
            dry_run,
        } => {
            let mut config = (*dayu_config::ConfigManager::from_file_or_default(&cli.config)?.snapshot()).clone();
            if let Some(t) = threshold {
                config.merge.offline_threshold = t;
            }
            if let Some(n) = max_merges {
                config.merge.offline_max_merges = n;
            }
            if let Some(n) = max_balls {
                config.merge.offline_max_balls = n;
            }
            if dry_run {
                config.merge.dry_run = true;
            }
            let (thr, cap, is_dry) =
                (config.merge.offline_threshold, config.merge.offline_max_merges, config.merge.dry_run);
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let backend = rt
                .block_on(dayu_core::load_embedding_backend(&config))
                .map_err(|e| anyhow::anyhow!("嵌入后端加载失败: {e}"))?;
            let store_str = store_path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("非法存储路径"))?;
            let config = std::sync::Arc::new(config);
            // 先开库再构造 core：开库要校验嵌入模型指纹（docs/02 条目 6.8），
            // 用后端实际维度，而不是配置里的期望值
            let store = dayu_core::store::open_store(store_str, &config, backend.as_ref())?;
            let core = dayu_core::DayuCore::new(config, backend)?;
            let report = rt
                .block_on(core.merge_sweep(&store))
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!(
                "[merge] scanned={} clusters={} merged={} balls_removed={}                  (threshold={thr}, max_merges={cap}, dry_run={is_dry})",
                report.scanned, report.clusters, report.merged, report.balls_removed
            );
        }
        Commands::Split {
            cohesion_threshold,
            min_contents,
            cluster_threshold,
            max_balls,
            max_splits,
            dry_run,
        } => {
            let mut config = (*dayu_config::ConfigManager::from_file_or_default(&cli.config)?.snapshot()).clone();
            if let Some(t) = cohesion_threshold {
                config.split.cohesion_threshold = t;
            }
            if let Some(n) = min_contents {
                config.split.min_contents = n;
            }
            if let Some(t) = cluster_threshold {
                config.split.cluster_threshold = t;
            }
            if let Some(n) = max_balls {
                config.split.max_balls = n;
            }
            if let Some(n) = max_splits {
                config.split.max_splits = n;
            }
            if dry_run {
                config.split.dry_run = true;
            }
            // 命令行覆盖后的配置也要过校验：聚类阈值必须 > 内聚度阈值
            dayu_config::validate_config(&config).map_err(|e| anyhow::anyhow!("[split] 配置非法: {e}"))?;
            let (coh, min_c, clu, is_dry) = (
                config.split.cohesion_threshold,
                config.split.min_contents,
                config.split.cluster_threshold,
                config.split.dry_run,
            );
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let backend = rt
                .block_on(dayu_core::load_embedding_backend(&config))
                .map_err(|e| anyhow::anyhow!("嵌入后端加载失败: {e}"))?;
            let store_str = store_path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("非法存储路径"))?;
            let config = std::sync::Arc::new(config);
            // 先开库再构造 core：开库要校验嵌入模型指纹（docs/02 条目 6.8），
            // 用后端实际维度，而不是配置里的期望值
            let store = dayu_core::store::open_store(store_str, &config, backend.as_ref())?;
            let core = dayu_core::DayuCore::new(config, backend)?;
            let report = rt
                .block_on(core.split_sweep(&store, None))
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!(
                "[split] scanned={} eligible={} split={} new_balls={} lowest_cohesion={:.3}\n        (cohesion_threshold={coh}, min_contents={min_c}, cluster_threshold={clu}, dry_run={is_dry})",
                report.scanned, report.eligible, report.split, report.new_balls, report.lowest_cohesion
            );
        }
        Commands::Archive {
            inactive_days,
            max_balls,
        } => {
            let mut config = (*dayu_config::ConfigManager::from_file_or_default(&cli.config)?.snapshot()).clone();
            if let Some(d) = inactive_days {
                config.archive_inactive_days = d;
            }
            if let Some(n) = max_balls {
                config.max_active_balls = n;
            }
            let (days, cap) = (config.archive_inactive_days, config.max_active_balls);
            // 嵌入后端由 config.embedding_backend 决定（onnx / http / test）
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let backend = rt
                .block_on(dayu_core::load_embedding_backend(&config))
                .map_err(|e| anyhow::anyhow!("嵌入后端加载失败: {e}"))?;
            let store_str = store_path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("非法存储路径"))?;
            let config = std::sync::Arc::new(config);
            // 先开库再构造 core：开库要校验嵌入模型指纹（docs/02 条目 6.8），
            // 用后端实际维度，而不是配置里的期望值
            let store = dayu_core::store::open_store(store_str, &config, backend.as_ref())?;
            let core = dayu_core::DayuCore::new(config, backend)?;
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let report = rt
                .block_on(core.archive_sweep(&store))
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("[archive] archived={} (inactive_days={}, max_active_balls={})", report.archived, days, cap);
        }
        Commands::DecayPipes { factor, unused_days } => {
            println!("[decay-pipes] factor={factor} unused_days={unused_days}");
            // 管道衰减不是离线任务：`Pipe::effective_thickness()` 在读取时现算
            // `w × exp(-Δt/S_pipe)`，与球的 `size_effective` 同构。真正需要离线
            // 执行的是「把细到几乎不存在的管道归档」，那是 `archive` 子命令。
            println!("说明：管道粗细衰减在读取时现算（Pipe::effective_thickness），无需离线任务；");
            println!("      管道归档请用 `dayu archive`（条目 43：久未走通 + 已细到几乎不存在）");
        }
        Commands::Scenario {
            input,
            out,
            rebuild,
        } => {
            scenario::run_from_paths(
                input,
                out,
                cli.config.clone(),
                store_path.clone(),
                rebuild,
            )?;
        }
        Commands::Diagnose { format } => {
            let config = dayu_config::ConfigManager::from_file_or_default(&cli.config)?
                .snapshot()
                .clone();
            let log_dir = log_dir.clone();
            let report = diagnose::run(&log_dir, &config)?;
            let out = if format == "text" {
                diagnose::to_text(&report)
            } else {
                serde_json::to_string_pretty(&diagnose::to_json(&report))
                    .expect("诊断结果是内存里的 Value，序列化不会失败")
            };
            println!("{out}");
        }
        Commands::Meta { action } => {
            let path = store_path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("非法存储路径"))?
                .to_string();
            match action {
                MetaAction::Show => match dayu_storage::meta::read_meta(&path)? {
                    Some(meta) => {
                        println!("{}", serde_json::to_string_pretty(&meta)?);
                    }
                    None => println!("[meta] {path} 没有元数据文件"),
                },
                MetaAction::Adopt {
                    model_id,
                    dim,
                    no_normalize,
                } => {
                    if dayu_storage::meta::read_meta(&path)?.is_some() {
                        anyhow::bail!("{path} 已有元数据，若要换模型请用 reembed");
                    }
                    let dim = match dim {
                        Some(d) => d,
                        None => dayu_storage::TriviumStorage::probe_dimension(&path)?
                            .ok_or_else(|| anyhow::anyhow!("库不存在：{path}"))?,
                    };
                    let meta = dayu_storage::meta::StoreMeta::new(model_id, dim, !no_normalize);
                    dayu_storage::meta::write_meta(&path, &meta)?;
                    println!("[meta] 已认领：{}（{} 维，normalized={}）", meta.model_id, meta.dim, meta.normalized);
                    println!("[meta] 指纹：{}", meta.fingerprint);
                }
            }
        }
        Commands::Reembed {
            dry_run,
            max_balls,
            to,
        } => {
            let config = (*dayu_config::ConfigManager::from_file_or_default(&cli.config)?.snapshot()).clone();
            let old_path = store_path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("非法存储路径"))?
                .to_string();

            // 条目 6.8：先探测旧库维度。TriviumDB 的维度不可变，用错维度打不开。
            let old_dim = dayu_storage::TriviumStorage::probe_dimension(&old_path)?
                .ok_or_else(|| anyhow::anyhow!("旧库不存在：{old_path}"))?;

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let backend = rt
                .block_on(dayu_core::load_embedding_backend(&config))
                .map_err(|e| anyhow::anyhow!("嵌入后端加载失败: {e}"))?;
            let new_dim = dayu_domain::traits::EmbeddingBackend::dimension(backend.as_ref());

            println!("[reembed] old={old_path} dim={old_dim} → new_dim={new_dim}");
            if old_dim == new_dim {
                println!("[reembed] 维度一致，无需迁移。");
                return Ok(());
            }

            let new_path =
                to.unwrap_or_else(|| format!("{old_path}.reembed-{}", chrono::Utc::now().format("%Y%m%dT%H%M%S")));
            if new_path == old_path {
                anyhow::bail!("新库路径不能与旧库相同");
            }
            if std::path::Path::new(&new_path).exists() {
                anyhow::bail!("新库路径已存在，请先清理：{new_path}");
            }

            let old = dayu_storage::TriviumStorage::with_dim(&old_path, old_dim)?;
            // 新库直接写上新模型的元数据：迁移本身就是「换模型」，
            // 新库的指纹必须是新的，否则下次打开又要迁移一次
            let new_meta = dayu_core::store::expected_meta(&config, new_dim);
            let new = dayu_storage::TriviumStorage::open_checked(&new_path, new_dim, new_meta.as_ref())?;

            let report = rt
                .block_on(dayu_core::reembed::reembed_all(&old, &new, backend.as_ref(), dry_run, max_balls))
                .map_err(|e| anyhow::anyhow!("{e}"))?;

            println!(
                "[reembed] total={} skipped={} reembedded={} failed={}",
                report.total, report.skipped, report.reembedded, report.failed
            );
            println!(
                "[reembed] pipes copied={} dropped={}  logs={}",
                report.pipes_copied, report.pipes_dropped, report.logs_copied
            );

            if dry_run {
                println!("[reembed] dry_run：未写入任何数据");
                return Ok(());
            }

            // 迁移完立刻自检：逐球比对保留字段
            let check = rt
                .block_on(dayu_core::reembed::verify(&old, &new))
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if check.is_ok() {
                println!("[reembed] 校验通过：{} 球 / {} 管道，逐球字段一致", check.new_balls, check.new_pipes);
                // 校验通过才删旧库：删除不可逆，必须放在最后一步
                drop(old);
                drop(new);
                let removed = dayu_storage::meta::remove_store(&old_path)?;
                println!("[reembed] 已删除旧库 {} 个文件：", removed.len());
                for p in &removed {
                    println!("  - {}", p.display());
                }
                println!("[reembed] 新库：{new_path}");
                println!("[reembed] 请把配置里的存储路径改为新库");
            } else {
                println!(
                    "[reembed] 校验不通过：旧 {} 球 / 新 {} 球，旧 {} 管 / 新 {} 管，不一致 {} 处",
                    check.old_balls,
                    check.new_balls,
                    check.old_pipes,
                    check.new_pipes,
                    check.mismatches.len()
                );
                for (id, why) in check.mismatches.iter().take(10) {
                    println!("  - {:?}: {why}", id);
                }
                anyhow::bail!("迁移结果未通过校验，旧库未改动");
            }
        }
    };
    Ok(())
}
