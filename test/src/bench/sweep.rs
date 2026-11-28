//! 参数敏感度扫描：哪些配置真正影响「点亮球数」
//!
//! 单因子扫描（OFAT）：每次只改一个参数，其余保持默认。相比全因子组合，
//! 它能直接回答「这个参数值不值得调」，而不是「这堆参数里哪个组合最好」。
//! 后者在 20+ 参数下要跑上万次，且结果无法归因。
//!
//! 每个配置用**独立的库副本**：结算会写库（强化球、加粗管道），共用一份库
//! 会让后跑的配置继承前面配置留下的痕迹。
//!
//! ```text
//! cargo xt bench sweep --balls 1000
//! cargo xt bench sweep --balls 10000 --queries 20
//! cargo xt bench sweep --params total_water_budget,base_loss
//! ```

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};

use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::corpus;
use crate::dataset::Dataset;
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;

/// 一个待扫参数：名称 + 低值 + 高值。默认值取 `config/base.toml` 的实际值。
/// 三档（低 / 默认 / 高）足以看出「单调还是有阈值」，不必做更细的网格。
struct Param {
    name: &'static str,
    low: f64,
    high: f64,
}

const PARAMS: [Param; 20] = [
    // 水量与深度
    Param { name: "total_water_budget", low: 0.5, high: 8.0 },
    Param { name: "max_flow_depth", low: 2.0, high: 10.0 },
    Param { name: "max_lit_ball_count", low: 10.0, high: 200.0 },
    // 补充（球释放的水）
    Param { name: "supplement_ratio", low: 0.05, high: 0.6 },
    Param { name: "max_supplement_ratio", low: 1.0, high: 5.0 },
    // 分配与阈值
    Param { name: "min_water_threshold", low: 0.001, high: 0.1 },
    // 损耗
    Param { name: "base_loss", low: 0.05, high: 0.5 },
    Param { name: "loss_pipe_factor", low: 0.3, high: 1.0 },
    Param { name: "loss_max", low: 0.3, high: 0.95 },
    // 阻力
    Param { name: "blocked_discount", low: 0.0, high: 0.5 },
    Param { name: "blocked_cap", low: 1.0, high: 20.0 },
    // 起始球
    Param { name: "start_top_n", low: 1.0, high: 10.0 },
    Param { name: "start_ball_threshold", low: 0.1, high: 0.5 },
    Param { name: "start_ball_relative_threshold", low: 0.5, high: 0.95 },
    Param { name: "start_dedupe_threshold", low: 0.8, high: 0.99 },
    // 路径折扣
    Param { name: "discount_per_hop", low: 0.05, high: 0.3 },
    Param { name: "min_discount", low: 0.2, high: 0.8 },
    Param { name: "flow_context_blend_alpha", low: 0.0, high: 0.6 },
    // 强线索
    Param { name: "strong_cue_threshold", low: 0.6, high: 0.95 },
    Param { name: "strong_cue_multiplier", low: 1.0, high: 6.0 },
];

pub async fn run(args: &[String]) -> Result<bool> {
    let profile =
        crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "onnx".to_string());
    let dataset_id =
        crate::smoke::probe::arg_value(args, "--dataset").unwrap_or_else(|| "main".to_string());
    let balls: usize = crate::smoke::probe::arg_num(args, "--balls").unwrap_or(1000);
    let n_queries: usize = crate::smoke::probe::arg_num(args, "--queries").unwrap_or(30);
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);
    let only: Vec<String> = crate::smoke::probe::arg_value(args, "--params")
        .map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
        .unwrap_or_default();

    let decl = ScenarioDecl::find("bench-sweep")?;
    let ds = Dataset::load(&dataset_id)?;
    let timer = Timer::start();
    let run = paths::new_run("sweep", Some(&format!("{profile}-{balls}b")))?;

    // ---------- 1. 建基准库（只做一次） ----------
    let mems = ds.memories(balls)?.to_vec();
    let texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();
    let meta = CacheMeta::new(
        &profile,
        &profile,
        // dim 在 init 之后才知道，但缓存键需要它。先按 profile 探一次。
        0,
        ds.id.clone(),
        ds.source_hash.clone(),
    );
    // 用真实 dim 重建 meta：先跑一次 init 取 dim 太浪费，改为读已有缓存文件名
    // 不可靠（可能还没建）。这里直接 init 一个临时库拿 dim。
    let probe_run = paths::new_run("sweep-probe", Some(&profile))?;
    let probe = Harness::init(&profile, probe_run.clone(), |_| {}, false).await?;
    let dim = probe.dim;
    drop(probe);
    let _ = std::fs::remove_dir_all(&probe_run.dir);

    let meta = CacheMeta::new(
        &profile,
        &profile,
        dim,
        ds.id.clone(),
        ds.source_hash.clone(),
    );
    let emb = {
        let h = Harness::init(&profile, run.clone(), |_| {}, false).await?;
        let e = h.embed_cached(&texts, meta, chunk).await?;
        // 建基准库
        let edges = corpus::build_edges(&mems);
        h.seed_graph(&mems, &e.vectors, &edges).await?;
        e
    };
    let base_db = run.db_path();
    anyhow::ensure!(base_db.exists(), "基准库未生成：{}", base_db.display());

    // ---------- 2. 逐参数扫描 ----------
    let selected: Vec<&Param> = if only.is_empty() {
        PARAMS.iter().collect()
    } else {
        PARAMS.iter().filter(|p| only.iter().any(|n| n == p.name)).collect()
    };

    let mut rows = Vec::new();
    for p in &selected {
        for (label, value) in [("low", p.low), ("high", p.high)] {
            let cell_run = paths::new_run("sweep", Some(&format!("{profile}-{}b-{}-{label}", balls, p.name)))?;
            copy_store(&base_db, &cell_run.db_path())?;

            let h = Harness::init(
                &profile,
                cell_run.clone(),
                |cfg| apply_param(cfg, p.name, value),
                true, // reuse_db：库刚复制过来
            )
            .await?;

            let t = Instant::now();
            let mut lit = 0usize;
            let mut lit_max = 0usize;
            let mut start = 0usize;
            let mut blocked = 0usize;
            let mut strengthen = 0usize;
            let mut injected = 0usize;

            for q in ds.queries.iter().take(n_queries) {
                let out = h
                    .core
                    .recall_with_text_qid(&h.store, &q.q, dayu_domain::types::QueryId::new())
                    .await
                    .map_err(|e| anyhow::anyhow!("查询 `{}` 失败: {e}", q.q))?;
                lit += out.stats.lit_count;
                lit_max = lit_max.max(out.stats.lit_count);
                start += out.stats.start_count;
                blocked += out.stats.blocked_pipe_count;
                strengthen += out.stats.strengthened_count;
                injected += out.injection_blocks.iter().map(|b| b.ball_ids.len()).sum::<usize>();
            }
            let elapsed_ms = t.elapsed().as_millis() as u64;

            rows.push(serde_json::json!({
                "param": p.name,
                "level": label,
                "value": value,
                "lit": lit,
                "litMax": lit_max,
                "start": start,
                "blocked": blocked,
                "strengthened": strengthen,
                "injected": injected,
                "elapsedMs": elapsed_ms,
            }));
        }
    }

    // ---------- 3. 输出 ----------
    println!();
    println!("{:<32} {:>6} {:>8} {:>7} {:>7} {:>7} {:>7}", "参数", "档", "值", "点亮", "起始", "注入", "耗时ms");
    println!("{}", "-".repeat(84));
    for r in &rows {
        println!(
            "{:<32} {:>6} {:>8} {:>7} {:>7} {:>7} {:>7}",
            r["param"].as_str().unwrap_or("-"),
            r["level"].as_str().unwrap_or("-"),
            r["value"].as_f64().map(|v| format!("{v:.3}")).unwrap_or_default(),
            r["lit"],
            r["start"],
            r["injected"],
            r["elapsedMs"],
        );
    }
    println!();

    paths::write_json(&run.result_path(), &rows)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Bench,
        &timer,
        serde_json::json!({
            "profile": profile,
            "dim": dim,
            "cache": emb.cache_path,
            "params": { "balls": balls, "queries": n_queries, "only": only },
        }),
        &Checks::new(),
    )?;

    Ok(true)
}

/// 把参数名映射到配置字段。新增可扫参数时只改这里。
fn apply_param(cfg: &mut dayu_domain::Config, name: &str, v: f64) {
    match name {
        "total_water_budget" => cfg.total_water_budget = v,
        "max_flow_depth" => cfg.max_flow_depth = v as usize,
        "max_lit_ball_count" => cfg.max_lit_ball_count = v as usize,
        "supplement_ratio" => cfg.supplement_ratio = v,
        "max_supplement_ratio" => cfg.max_supplement_ratio = v,
        "min_water_threshold" => cfg.min_water_threshold = v,
        "base_loss" => cfg.base_loss = v,
        "loss_pipe_factor" => cfg.loss_pipe_factor = v,
        "loss_max" => cfg.loss_max = v,
        "blocked_discount" => cfg.blocked_discount = v,
        "blocked_cap" => cfg.blocked_cap = v,
        "start_top_n" => cfg.start_top_n = v as usize,
        "start_ball_threshold" => cfg.start_ball_threshold = v,
        "start_ball_relative_threshold" => cfg.start_ball_relative_threshold = v,
        "start_dedupe_threshold" => cfg.start_dedupe_threshold = v,
        "discount_per_hop" => cfg.discount_per_hop = v,
        "min_discount" => cfg.min_discount = v,
        "flow_context_blend_alpha" => cfg.flow_context_blend_alpha = v,
        "strong_cue_threshold" => cfg.strong_cue_threshold = v,
        "strong_cue_multiplier" => cfg.strong_cue_multiplier = v,
        other => eprintln!("⚠️ 未知参数 {other}，已忽略"),
    }
}

/// TriviumDB 一个库由多个文件组成：base / .vec / .wal / .pld.*
fn store_files(db_path: &Path) -> Result<Vec<PathBuf>> {
    let dir = db_path.parent().context("库路径没有父目录")?;
    let stem = db_path.file_name().context("库路径没有文件名")?.to_string_lossy().to_string();
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        if name == stem || name.starts_with(&format!("{stem}.")) {
            out.push(e.path());
        }
    }
    Ok(out)
}

/// 复制一份库。文件名前缀替换成目标名。
fn copy_store(from: &Path, to: &Path) -> Result<()> {
    let from_stem = from.file_name().context("源库无文件名")?.to_string_lossy().to_string();
    let to_stem = to.file_name().context("目标库无文件名")?.to_string_lossy().to_string();
    let dir = to.parent().context("目标库无父目录")?;
    std::fs::create_dir_all(dir)?;
    for src in store_files(from)? {
        let name = src.file_name().context("无文件名")?.to_string_lossy().to_string();
        let dst = dir.join(name.replacen(&from_stem, &to_stem, 1));
        std::fs::copy(&src, &dst)
            .with_context(|| format!("复制 {} → {} 失败", src.display(), dst.display()))?;
    }
    Ok(())
}
