//! 场景矩阵：多跨度 × 多配置跑一遍，横向对比命中率曲线
//!
//! 单跑一档只能回答「1 年后还行不行」。要知道「从哪一档开始不行」，
//! 必须同时跑 7 天 / 30 天 / 1 年 / 2 年 / 3 年。
//!
//! ```text
//! cargo xt scenario matrix --scenarios pi-1-week,pi-1-month,pi-1-year --run
//! cargo xt scenario matrix --scenarios pi-1-year --configs scenario.toml,no-merge.toml --run
//! ```
//!
//! 不带 `--run` 时只汇总 `test/artifacts/` 里已有的 `<场景>__<配置>.json`。
//!
//! ## 为什么走子进程而不是进程内调用
//!
//! 每档场景要一个**全新的库**（上一轮的球会污染这一轮）。进程内复用
//! `Core` 就必须自己保证所有缓存、连接、内存索引都清干净——这正是
//! `dayu-cli scenario` 子进程天然做到的事。这里用 `Command` 调它，
//! 而不是重写一遍清理逻辑。

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

use crate::config::{Kind, ScenarioDecl};
use crate::harness::{write_meta, Checks, Timer};
use crate::paths;

/// 一档场景的汇总行
struct Row {
    tag: String,
    span_days: f64,
    archived: u64,
    archived_mb: f64,
    errors: u64,
    queries: u64,
    hits: u64,
    hit_rate: f64,
    avg_ms: f64,
    sweeps: String,
}

pub async fn run(args: &[String]) -> Result<bool> {
    let scenarios = list_arg(args, "--scenarios")
        .unwrap_or_else(|| "pi-1-week,pi-1-month,pi-1-year,pi-2-year,pi-3-year".to_string());
    let configs = list_arg(args, "--configs").unwrap_or_else(|| "scenario.toml".to_string());
    let do_run = crate::smoke::probe::has_flag(args, "--run");

    let scenarios: Vec<&str> = scenarios.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    let configs: Vec<&str> = configs.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    anyhow::ensure!(!scenarios.is_empty(), "--scenarios 不能为空");

    let decl = ScenarioDecl::find("scenario-matrix")?;
    let timer = Timer::start();
    let run = paths::new_artifact("scenario-matrix", None)?;

    let mut rows = Vec::new();
    for cfg in &configs {
        for sc in &scenarios {
            let tag = format!("{}__{}", sc, Path::new(cfg).file_stem().unwrap().to_string_lossy());
            if do_run {
                run_one(sc, cfg, &tag)?;
            }
            match summarize(&tag) {
                Some(r) => rows.push(r),
                None => eprintln!("⚠️ 缺结果：{tag}（加 --run 先跑）"),
            }
        }
    }

    anyhow::ensure!(!rows.is_empty(), "没有可汇总的结果。加 --run 先跑。");

    print_table(&rows);
    let md = render_markdown(&rows);
    let md_path = paths::artifacts_dir().join(format!(
        "matrix-{}.md",
        chrono::Local::now().format("%Y-%m-%d")
    ));
    std::fs::write(&md_path, md)?;
    eprintln!("\n矩阵 → {}", md_path.display());

    let mut c = Checks::new();
    c.is_true("至少汇总一档", !rows.is_empty(), format!("{} 档", rows.len()));
    // 错误为 0 是硬要求：归档失败会让「3 年后还准」这个结论站不住脚
    let total_errors: u64 = rows.iter().map(|r| r.errors).sum();
    c.is_true("归档零错误", total_errors == 0, format!("{total_errors} 次"));
    // 命中率随跨度下降是正常的，但最低一档不该跌破 0.3
    let worst = rows.iter().map(|r| r.hit_rate).fold(f64::INFINITY, f64::min);
    c.is_true("最差档命中率 ≥ 0.3", worst >= 0.3, format!("{worst:.3}"));

    c.print();
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Scenario,
        &timer,
        serde_json::json!({
            "scenarios": scenarios,
            "configs": configs,
            "ran": do_run,
            "rows": rows.len(),
        }),
        &c,
    )?;
    Ok(c.all_ok())
}

/// 跑一档：清库 → 调 `dayu-cli scenario` → 清库
fn run_one(scenario: &str, config: &str, tag: &str) -> Result<()> {
    let input = paths::scenario_dir().join(format!("{scenario}.json"));
    let cfg_path = paths::scenario_dir().join(config);
    anyhow::ensure!(input.exists(), "场景不存在：{}", input.display());
    anyhow::ensure!(cfg_path.exists(), "配置不存在：{}", cfg_path.display());

    let out = paths::artifacts_dir().join(format!("{tag}.json"));
    let store = paths::artifacts_dir().join(format!("{tag}.tdb"));
    clear_store(&store)?;

    eprintln!("\n=== {tag} ===");
    let t0 = std::time::Instant::now();
    let bin = paths::cli_binary()?;
    let status = Command::new(&bin)
        .args([
            "--config",
            &cfg_path.to_string_lossy(),
            "--store",
            &store.to_string_lossy(),
            "scenario",
            "--input",
            &input.to_string_lossy(),
            "--out",
            &out.to_string_lossy(),
        ])
        .env("RUST_LOG", "warn")
        .status()
        .with_context(|| format!("启动 {} 失败（先 ./build.sh build）", bin.display()))?;
    anyhow::ensure!(status.success(), "dayu-cli scenario 退出码 {status}");
    eprintln!("=== {tag} 完成，{}s ===", t0.elapsed().as_secs());

    clear_store(&store)
}

/// 删掉 `store` 及其所有分片（TriviumDB 是多文件，前缀匹配才能清干净）
fn clear_store(store: &Path) -> Result<()> {
    let dir = store.parent().context("store 无父目录")?;
    let prefix = store.file_name().context("store 无文件名")?.to_string_lossy().to_string();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Ok(()); // 目录还不存在，无需清
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(&prefix) {
            std::fs::remove_file(entry.path()).ok();
        }
    }
    Ok(())
}

fn summarize(tag: &str) -> Option<Row> {
    let path = paths::artifacts_dir().join(format!("{tag}.json"));
    if !path.exists() {
        return None;
    }
    let r: serde_json::Value = paths::read_json(&path).ok().flatten()?;
    let m = &r["meta"];
    let sweeps = m["sweeps"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|s| {
                    format!(
                        "{}:{}/{}",
                        s["turn_idx"].as_u64().unwrap_or(0),
                        s["archived"].as_u64().unwrap_or(0),
                        s["revived"].as_u64().unwrap_or(0)
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "—".into());

    Some(Row {
        tag: tag.to_string(),
        span_days: m["span_days"].as_f64().unwrap_or(0.0),
        archived: m["archived_turns"].as_u64().unwrap_or(0),
        archived_mb: m["archived_bytes"].as_f64().unwrap_or(0.0) / 1024.0 / 1024.0,
        errors: m["archive_errors"].as_u64().unwrap_or(0),
        queries: m["query_count"].as_u64().unwrap_or(0),
        hits: m["hit_count"].as_u64().unwrap_or(0),
        hit_rate: m["hit_rate"].as_f64().unwrap_or(0.0),
        avg_ms: m["avg_recall_ms"].as_f64().unwrap_or(0.0),
        sweeps,
    })
}

const HEADER: &str = "| 场景 | 跨度(天) | 归档 | 归档(MB) | 错误 | 查询 | 命中 | 命中率 | 平均recall(ms) | sweep(归档/唤醒) |";
const SEP: &str = "|:--|--:|--:|--:|--:|--:|--:|--:|--:|:--|";

fn line(r: &Row) -> String {
    format!(
        "| {} | {} | {} | {:.1} | {} | {} | {} | {:.1}% | {:.0} | {} |",
        r.tag,
        r.span_days,
        r.archived,
        r.archived_mb,
        r.errors,
        r.queries,
        r.hits,
        r.hit_rate * 100.0,
        r.avg_ms,
        r.sweeps
    )
}

fn print_table(rows: &[Row]) {
    println!("\n## 场景矩阵\n");
    println!("{HEADER}");
    println!("{SEP}");
    for r in rows {
        println!("{}", line(r));
    }
}

fn render_markdown(rows: &[Row]) -> String {
    let mut md = vec![
        format!("# 场景矩阵 · {}\n", chrono::Local::now().format("%Y-%m-%d")),
        HEADER.to_string(),
        SEP.to_string(),
    ];
    md.extend(rows.iter().map(line));
    md.join("\n")
}

fn list_arg(args: &[String], key: &str) -> Option<String> {
    crate::smoke::probe::arg_value(args, key)
}
