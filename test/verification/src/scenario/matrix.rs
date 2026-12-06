//! 场景矩阵：**配置组合 × 时间跨度** 的二维扫描
//!
//! 单跑一档只能回答「1 年后还行不行」。要知道「从哪一档开始不行」，
//! 必须同时跑 7 天 / 30 天 / 1 年 / 2 年 / 3 年。
//!
//! 单跑一套配置只能回答「这套参数行不行」。要知道「哪几个参数配合起来
//! 才有效」，必须让它们交叉。
//!
//! 所以这个矩阵有两个轴：
//!
//! ```text
//!               pi-1-week   pi-1-month   pi-1-year   pi-2-year   pi-3-year
//!   onnx        (cell)      (cell)       (cell)      (cell)      (cell)
//!   onnx+st0.4  (cell)      ...
//!   onnx+st0.5  (cell)      ...
//! ```
//!
//! ## 用法
//!
//! ```text
//! # 单配置 × 五档跨度（最常用）
//! cargo xt scenario matrix --run
//!
//! # 两个参数交叉：supplement_threshold × total_water_budget = 3×3 = 9 组合
//! cargo xt scenario matrix --axes "supplement_threshold=0.4,0.45,0.55;total_water_budget=2.5,6,10" --run
//!
//! # 多 profile × 单参数
//! cargo xt scenario matrix --profiles onnx,gguf --axes "start_top_n=3,5" --run
//! ```
//!
//! 不带 `--run` 时只汇总 `test/artifacts/` 里已有的 `<场景>__<组合>.json`。
//!
//! ## 为什么走子进程而不是进程内调用
//!
//! 每档场景要一个**全新的库**（上一轮的球会污染这一轮）。进程内复用
//! `Core` 就必须自己保证所有缓存、连接、内存索引都清干净——这正是
//! `dayu-mem-cli scenario` 子进程天然做到的事。这里用 `Command` 调它，
//! 而不是重写一遍清理逻辑。
//!
//! 而且 `dayu-mem-cli scenario` 需要 `MockClock` 注入，那条路径只在 CLI 里
//! 存在（见 `crates/dayu-mem-cli/src/main.rs` 的 `Commands::Scenario` 注释）。

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use crate::config::{Kind, ScenarioDecl};
use crate::harness::{config_to_toml, write_meta, Checks, Timer};
use crate::paths;

/// 一档结果
struct Cell {
    combo: String,
    scenario: String,
    span_days: f64,
    archived: u64,
    archived_mb: f64,
    errors: u64,
    queries: u64,
    hits: u64,
    hit_rate: f64,
    avg_ms: f64,
    /// 库文件大小（MB）——产物的一部分，记下来才知道「这个规模的库长什么样」
    db_mb: f64,
    sweeps: String,
}

/// 一个配置组合 = profile + 若干参数覆盖
#[derive(Clone)]
struct Combo {
    /// 写进 tag 的名字，如 `onnx+st0.4+twb2.5`
    name: String,
    /// 基础 profile（`test/config/<profile>.toml`）
    profile: String,
    /// 参数覆盖，按轴顺序
    params: Vec<(String, f64)>,
}

pub async fn run(args: &[String]) -> Result<bool> {
    let scenarios = crate::smoke::probe::arg_value(args, "--scenarios").unwrap_or_else(|| {
        "pi-1-week,pi-1-month,pi-1-year,pi-2-year,pi-3-year".to_string()
    });
    let profiles = crate::smoke::probe::arg_value(args, "--profiles").unwrap_or_else(|| "gguf".to_string());
    let axes_arg = crate::smoke::probe::arg_value(args, "--axes").unwrap_or_default();
    let do_run = crate::smoke::probe::has_flag(args, "--run");

    let scenarios: Vec<String> = split_list(&scenarios);
    let profiles: Vec<String> = split_list(&profiles);
    anyhow::ensure!(!scenarios.is_empty(), "--scenarios 不能为空");
    anyhow::ensure!(!profiles.is_empty(), "--profiles 不能为空");

    let axes = parse_axes(&axes_arg)?;
    let combos = build_combos(&profiles, &axes);

    eprintln!(
        "矩阵：{} 组合 × {} 跨度 = {} 次运行",
        combos.len(),
        scenarios.len(),
        combos.len() * scenarios.len()
    );
    if !axes.is_empty() {
        let shape: Vec<String> = axes.iter().map(|(k, v)| format!("{k}×{}", v.len())).collect();
        eprintln!("  参数轴：{}", shape.join(" × "));
    }

    let decl = ScenarioDecl::find("scenario-matrix")?;
    let timer = Timer::start();
    let run = paths::new_artifact("scenario-matrix", None)?;
    let cfg_dir = run.dir.join("configs");
    std::fs::create_dir_all(&cfg_dir)?;

    let mut cells = Vec::new();
    for combo in &combos {
        for sc in &scenarios {
            let tag = format!("{sc}__{}", combo.name);
            // 每个组合一个子目录：库、结果、配置放一起。
            //
            // 库是**本次运行的产物**，不是可复用缓存——场景模拟的是时空连续
            // 交互，库的状态就是「模拟到某一刻」的快照。所以不删，也不跨运行
            // 复用，跟本次运行的其他产物放在一起。
            let cell_dir = run.dir.join(&tag);
            std::fs::create_dir_all(&cell_dir)?;
            if do_run {
                run_one(sc, combo, &tag, &cfg_dir, &cell_dir)?;
            }
            match summarize(&combo.name, sc, &cell_dir) {
                Some(c) => cells.push(c),
                None => eprintln!("⚠️ 缺结果：{tag}（加 --run 先跑）"),
            }
        }
    }

    anyhow::ensure!(!cells.is_empty(), "没有可汇总的结果。加 --run 先跑。");

    let md = render(&cells, &scenarios, &combos);
    println!("{md}");

    let md_path = paths::artifacts_dir().join(format!(
        "matrix-{}.md",
        chrono::Local::now().format("%Y-%m-%d-%H%M")
    ));
    std::fs::write(&md_path, &md)?;
    eprintln!("\n矩阵 → {}", md_path.display());

    let mut c = Checks::new();
    c.is_true("矩阵完整", cells.len() == combos.len() * scenarios.len(),
        format!("{}/{} 格", cells.len(), combos.len() * scenarios.len()));
    let total_errors: u64 = cells.iter().map(|x| x.errors).sum();
    c.is_true("归档零错误", total_errors == 0, format!("{total_errors} 次"));
    let worst = cells.iter().map(|x| x.hit_rate).fold(f64::INFINITY, f64::min);
    c.is_true("最差格命中率 ≥ 0.3", worst >= 0.3, format!("{worst:.3}"));

    c.print();
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Scenario,
        &timer,
        serde_json::json!({
            "scenarios": scenarios,
            "profiles": profiles,
            "axes": axes.iter().map(|(k, v)| (k, v)).collect::<Vec<_>>(),
            "combos": combos.len(),
            "cells": cells.len(),
            "ran": do_run,
            // 每格一个子目录，里面是 db.tdb + result.json + config.toml。
            // 库是本次运行的产物（场景模拟时空连续交互，库状态就是快照），
            // 不跨运行复用，也不删。
            "layout": "<run>/<场景>__<配置>/{db.tdb,result.json,config.toml}",
        }),
        &c,
    )?;
    Ok(c.all_ok())
}

// ============================================================
// 轴解析
// ============================================================

fn split_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `"a=1,2;b=3,4"` → `[("a", [1,2]), ("b", [3,4])]`
///
/// 用 `;` 分隔参数、`,` 分隔取值、`=` 分隔名字与取值。这三个符号都不出现在
/// 参数名里，所以不需要转义。
fn parse_axes(s: &str) -> Result<Vec<(String, Vec<f64>)>> {
    let mut out = Vec::new();
    for group in s.split(';').map(str::trim).filter(|g| !g.is_empty()) {
        let (name, values) = group
            .split_once('=')
            .with_context(|| format!("轴 `{group}` 缺少 `=`，格式应为 name=v1,v2"))?;
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "轴 `{group}` 的参数名为空");
        let vals: Result<Vec<f64>> = values
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.parse::<f64>()
                    .with_context(|| format!("轴 `{name}` 的取值 `{v}` 不是数字"))
            })
            .collect();
        let vals = vals?;
        anyhow::ensure!(!vals.is_empty(), "轴 `{name}` 没有取值");
        out.push((name.to_string(), vals));
    }
    Ok(out)
}

/// profile × 笛卡尔积(参数轴)
fn build_combos(profiles: &[String], axes: &[(String, Vec<f64>)]) -> Vec<Combo> {
    let mut param_sets: Vec<Vec<(String, f64)>> = vec![Vec::new()];
    for (name, vals) in axes {
        let mut next = Vec::with_capacity(param_sets.len() * vals.len());
        for base in &param_sets {
            for v in vals {
                let mut p = base.clone();
                p.push((name.clone(), *v));
                next.push(p);
            }
        }
        param_sets = next;
    }

    let mut out = Vec::new();
    for profile in profiles {
        for params in &param_sets {
            let mut name = profile.clone();
            for (k, v) in params {
                name.push('+');
                name.push_str(&abbrev(k));
                name.push_str(&fmt_num(*v));
            }
            out.push(Combo {
                name,
                profile: profile.clone(),
                params: params.clone(),
            });
        }
    }
    out
}

/// 参数名缩写：`supplement_threshold` → `st`
///
/// tag 会被写进文件名和表格列头，全名会让一行挤到看不清。
/// 取每个下划线段的首字母；单词轴（如 `base_loss`）就是 `bl`。
fn abbrev(name: &str) -> String {
    name.split('_')
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().next().unwrap())
        .collect()
}

/// 数字转成适合放进文件名的形式：`0.4` → `0.4`，`6.0` → `6`
fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

// ============================================================
// 执行
// ============================================================

/// 跑一档：生成临时配置 → 调 `dayu-mem-cli scenario`
///
/// 库落在 `cell_dir/db.tdb`，跑完**不删**——它是本次运行的产物。
fn run_one(scenario: &str, combo: &Combo, tag: &str, cfg_dir: &Path, cell_dir: &Path) -> Result<()> {
    let input = paths::scenario_dir().join(format!("{scenario}.json"));
    anyhow::ensure!(
        input.exists(),
        "场景不存在：{}\n可用的有：{}",
        input.display(),
        list_scenarios()
    );

    let cfg_path = write_combo_config(combo, cfg_dir, tag)?;

    // 每格目录里也放一份配置：单独打开一个格子的目录就能知道
    // 「这份库是用什么参数建的」，不用回上一层翻 configs/。
    std::fs::copy(&cfg_path, cell_dir.join("config.toml"))?;

    let out = cell_dir.join("result.json");
    let store = cell_dir.join("db.tdb");

    eprintln!("\n=== {tag} ===");
    let t0 = std::time::Instant::now();
    let bin = paths::cli_binary()?;
    let status = Command::new(&bin)
        .args([
            "--config",
            &win_path(&cfg_path),
            "--store",
            &win_path(&store),
            "scenario",
            "--input",
            &win_path(&input),
            "--out",
            &win_path(&out),
            // 子目录每次都是新建的，但同名重跑（比如上一轮失败）时
            // 库可能已存在——那时必须显式重建，否则 CLI 会拒绝。
            "--rebuild",
        ])
        .env("RUST_LOG", "warn")
        // 子进程是独立进程，不会继承父进程里 `ensure_ort_dylib` 设的变量。
        // 不传这个，子进程会去系统 PATH 找 `onnxruntime.dll`，撞上
        // 1.17.1 的旧副本后 panic（ort 2.0 要求 ≥ 1.31）。
        .env("ORT_DYLIB_PATH", paths::ort_dylib())
        .status()
        .with_context(|| format!("启动 {} 失败（先 ./build.sh build）", bin.display()))?;
    anyhow::ensure!(status.success(), "dayu-mem-cli scenario 退出码 {status}");
    eprintln!(
        "=== {tag} 完成，{}s，库 {} MB ===",
        t0.elapsed().as_secs(),
        store_bytes(&store) / 1024 / 1024
    );

    Ok(())
}

/// cygwin 路径 → Windows 路径
///
/// `/cygdrive/d/foo` → `D:\foo`。不转的话 Windows 程序会把它当相对路径，
/// 库静默落到 exe 同级目录，而调用方去 `cell_dir` 找——找不到还以为没生成。
fn win_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix("/cygdrive/") {
        let mut it = rest.chars();
        if let Some(drive) = it.next() {
            let tail = it.as_str().trim_start_matches('/').replace('/', "\\");
            return format!("{}:\\{tail}", drive.to_ascii_uppercase());
        }
    }
    s.replace('/', "\\")
}

/// 库文件总字节数（TriviumDB 多分片，按前缀统计）
fn store_bytes(store: &Path) -> u64 {
    let Some(dir) = store.parent() else { return 0 };
    let Some(prefix) = store.file_name().map(|n| n.to_string_lossy().to_string()) else {
        return 0;
    };
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// 加载 profile 配置 → 应用参数覆盖 → 写临时 toml
fn write_combo_config(combo: &Combo, cfg_dir: &Path, tag: &str) -> Result<PathBuf> {
    let profile_path = paths::config_dir().join(format!("{}.toml", combo.profile));
    anyhow::ensure!(
        profile_path.exists(),
        "profile 不存在：{}\n可用的有：{}",
        profile_path.display(),
        list_profiles()
    );

    let mut cfg = dayu_config::ConfigManager::from_file(&profile_path)
        .with_context(|| format!("加载 {} 失败", profile_path.display()))?
        .snapshot()
        .as_ref()
        .clone();

    for (k, v) in &combo.params {
        crate::bench::sweep::apply_param(&mut cfg, k, *v);
    }

    let path = cfg_dir.join(format!("{tag}.toml"));
    std::fs::write(&path, config_to_toml(&cfg)?)?;
    Ok(path)
}

fn list_scenarios() -> String {
    let dir = paths::scenario_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return format!("（{} 不存在）", dir.display());
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.strip_suffix(".json").map(str::to_owned)
        })
        .collect();
    names.sort();
    names.join(", ")
}

fn list_profiles() -> String {
    let dir = paths::config_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return format!("（{} 不存在）", dir.display());
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            // 排除示例与词表，只留真正的 profile
            if n.ends_with(".example.toml") || n == "fragment_lexicon.example.toml" {
                return None;
            }
            n.strip_suffix(".toml").map(str::to_owned)
        })
        .collect();
    names.sort();
    names.join(", ")
}

/// 删掉 `store` 及其所有分片（TriviumDB 是多文件，前缀匹配才能清干净）
///
/// 只在 `--rebuild` 语义下用（由 `dayu-mem-cli scenario --rebuild` 自己处理），
/// 这里保留是因为历史调用点还在——新代码不应该再调它。
#[allow(dead_code)]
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

// ============================================================
// 汇总
// ============================================================

fn summarize(combo: &str, scenario: &str, cell_dir: &Path) -> Option<Cell> {
    let path = cell_dir.join("result.json");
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

    Some(Cell {
        combo: combo.to_string(),
        scenario: scenario.to_string(),
        span_days: m["span_days"].as_f64().unwrap_or(0.0),
        archived: m["archived_turns"].as_u64().unwrap_or(0),
        archived_mb: m["archived_bytes"].as_f64().unwrap_or(0.0) / 1024.0 / 1024.0,
        errors: m["archive_errors"].as_u64().unwrap_or(0),
        queries: m["query_count"].as_u64().unwrap_or(0),
        hits: m["hit_count"].as_u64().unwrap_or(0),
        hit_rate: m["hit_rate"].as_f64().unwrap_or(0.0),
        avg_ms: m["avg_recall_ms"].as_f64().unwrap_or(0.0),
        // 库大小直接量磁盘，不信 result.json 里的旧值——
        // 那个值是在 CLI 进程里算的，多分片可能还没全写完。
        db_mb: store_bytes(&cell_dir.join("db.tdb")) as f64 / 1024.0 / 1024.0,
        sweeps,
    })
}

/// 渲染成两个表：命中率矩阵 + 明细
///
/// 为什么两张表：矩阵回答「哪个格子最好」，明细回答「为什么」。
/// 只看矩阵会漏掉「命中率一样但 recall 慢十倍」这种情形。
fn render(cells: &[Cell], scenarios: &[String], combos: &[Combo]) -> String {
    let mut s = String::new();
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M");

    s.push_str(&format!("# 场景矩阵 · {now}\n\n"));

    // ---------- 表 1：命中率矩阵 ----------
    s.push_str("## 命中率\n\n");
    s.push_str("| 配置 \\ 跨度 |");
    for sc in scenarios {
        s.push_str(&format!(" {sc} |"));
    }
    s.push_str("\n|:--|");
    for _ in scenarios {
        s.push_str("--:|");
    }
    s.push('\n');

    for combo in combos {
        s.push_str(&format!("| `{}` |", combo.name));
        for sc in scenarios {
            match cells.iter().find(|c| c.combo == combo.name && &c.scenario == sc) {
                Some(c) => s.push_str(&format!(" {:.1}% |", c.hit_rate * 100.0)),
                None => s.push_str(" — |"),
            }
        }
        s.push('\n');
    }

    // ---------- 表 2：明细 ----------
    s.push_str("\n## 明细\n\n");
    s.push_str(
        "| 配置 | 场景 | 跨度(天) | 归档 | 归档(MB) | 库(MB) | 错误 | 查询 | 命中 | 平均recall(ms) | sweep(归档/唤醒) |\n",
    );
    s.push_str("|:--|:--|--:|--:|--:|--:|--:|--:|--:|--:|:--|\n");
    for c in cells {
        s.push_str(&format!(
            "| `{}` | {} | {} | {} | {:.1} | {:.1} | {} | {} | {} | {:.0} | {} |\n",
            c.combo,
            c.scenario,
            c.span_days,
            c.archived,
            c.archived_mb,
            c.db_mb,
            c.errors,
            c.queries,
            c.hits,
            c.avg_ms,
            c.sweeps
        ));
    }

    // ---------- 结论 ----------
    if let Some(best) = cells
        .iter()
        .max_by(|a, b| a.hit_rate.partial_cmp(&b.hit_rate).unwrap_or(std::cmp::Ordering::Equal))
    {
        s.push_str(&format!(
            "\n**最佳**：`{}` @ {}，命中率 {:.1}%，recall {:.0}ms\n",
            best.combo,
            best.scenario,
            best.hit_rate * 100.0,
            best.avg_ms
        ));
    }

    // 每档跨度的最佳配置：看「最优配置是否随跨度变化」
    // ——如果最优配置随跨度漂移，说明参数需要按数据年龄分段设置，
    //   这比「哪个配置总分最高」更有信息量。
    s.push_str("\n### 各跨度的最佳配置\n\n");
    s.push_str("| 跨度 | 最佳配置 | 命中率 |\n|:--|:--|--:|\n");
    for sc in scenarios {
        let best = cells
            .iter()
            .filter(|c| &c.scenario == sc)
            .max_by(|a, b| a.hit_rate.partial_cmp(&b.hit_rate).unwrap_or(std::cmp::Ordering::Equal));
        match best {
            Some(b) => s.push_str(&format!(
                "| {sc} | `{}` | {:.1}% |\n",
                b.combo,
                b.hit_rate * 100.0
            )),
            None => s.push_str(&format!("| {sc} | — | — |\n")),
        }
    }

    s
}
