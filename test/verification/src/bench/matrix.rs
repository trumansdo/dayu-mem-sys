//! 注入准确率矩阵：N 个嵌入模型 × 5 组配置
//!
//! 回答「换模型 / 调参数，注入质量会不会变差」。
//!
//! ## 准确率口径
//!
//! ```text
//! 分母 = 与查询余弦 > 0.3 的球数（低于 0.3 视为无关，不要求被注入）
//! 分子 = 最终注入的球里属于上述集合的个数
//! ```
//!
//! 用**完整链路**而不是只算嵌入相似度：嵌入只是第一跳，从起始球到最终注入
//! 中间还有流动、补充、结算排序、预算截断。任何一环偏了，纯嵌入指标都看不出来。
//!
//! ## 为什么每个组合起独立子进程
//!
//! `ort` 限制「一个进程只能有一个 environment」。同进程里 shutdown 再 init
//! 会报 `only one environment is allowed per process`。子进程顺带保证库状态
//! 不互相污染。向量缓存在磁盘上跨进程复用，所以不重复付费。
//!
//! ```text
//! cargo xt bench matrix                          # 全部组合
//! cargo xt bench matrix --profiles onnx          # 只跑一个模型
//! cargo xt bench matrix --configs C1,C3          # 只跑两档配置
//! ```

use anyhow::Result;

use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;
use crate::stats::cos;

/// 配置档位：每档只动「影响注入集大小」的参数
///
/// 这些 overrides 是**实验变量**，不是可调默认值——所以写死在代码里，
/// 不进 `config/`。改动它们等于换实验，历史结果不再可比。
const CONFIGS: &[(&str, &[(&str, f64)])] = &[
    ("C1-默认", &[]),
    (
        "C2-深扩散",
        &[
            ("total_water_budget", 4.0),
            ("max_flow_depth", 8.0),
            ("max_lit_ball_count", 100.0),
        ],
    ),
    (
        "C3-浅聚焦",
        &[("total_water_budget", 1.0), ("max_flow_depth", 3.0), ("start_top_n", 3.0)],
    ),
    ("C4-平均分配", &[]), // split_mode 单独处理（不是 f64）
    ("C5-大预算", &[("token_budget", 8192.0), ("max_balls_per_inject", 20.0)]),
];

const PROFILES: &[&str] = &["onnx", "lms", "http"];

pub async fn run(args: &[String]) -> Result<bool> {
    // 子进程模式：只跑一个组合，结果写文件
    if let Some(i) = args.iter().position(|a| a == "--worker") {
        let profile = args.get(i + 1).cloned().unwrap_or_default();
        let cfg_name = args.get(i + 2).cloned().unwrap_or_default();
        let out = args.get(i + 3).cloned().unwrap_or_default();
        return worker(&profile, &cfg_name, &out).await;
    }

    let profiles: Vec<&str> = crate::smoke::probe::arg_value(args, "--profiles")
        .unwrap_or_else(|| "onnx,lms,http".to_string())
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| PROFILES.iter().find(|p| **p == s).copied().unwrap_or("onnx"))
        .collect();
    let wanted: Vec<String> = crate::smoke::probe::arg_value(args, "--configs")
        .unwrap_or_default()
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    let decl = ScenarioDecl::find("bench-matrix")?;
    let timer = Timer::start();
    let run = paths::new_artifact("matrix", None)?;
    let results_dir = run.dir.join("cells");
    std::fs::create_dir_all(&results_dir)?;

    let exe = std::env::current_exe()?;
    let mut rows = Vec::new();

    for profile in &profiles {
        for (cfg_name, _) in CONFIGS {
            if !wanted.is_empty() && !wanted.iter().any(|w| cfg_name.starts_with(w.as_str())) {
                continue;
            }
            let safe = cfg_name.replace(|c: char| !c.is_alphanumeric() && c != '-', "");
            let out = results_dir.join(format!("{profile}-{safe}.json"));

            print!("{profile} × {cfg_name} … ");
            let status = std::process::Command::new(&exe)
                .args([
                    "bench", "matrix", "--worker", profile, cfg_name,
                    &out.to_string_lossy(),
                ])
                .status()?;

            if !status.success() {
                println!("失败（exit {:?}）", status.code());
                rows.push(serde_json::json!({
                    "profile": profile, "config": cfg_name, "error": "worker 退出非零"
                }));
                continue;
            }
            let cell: serde_json::Value = paths::read_json(&out)?.unwrap_or_default();
            println!(
                "recall={:.3} 注入={}",
                cell["recall"].as_f64().unwrap_or(0.0),
                cell["avgInjected"].as_f64().unwrap_or(0.0)
            );
            rows.push(cell);
        }
    }

    let report = serde_json::json!({ "cells": rows });
    paths::write_json(&run.result_path(), &report)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Bench,
        &timer,
        serde_json::json!({ "profiles": profiles, "cells": report["cells"].as_array().map(|a| a.len()) }),
        &Checks::new(),
    )?;
    println!("\n矩阵结果：{}", run.result_path().display());
    Ok(true)
}

async fn worker(profile: &str, cfg_name: &str, out: &str) -> Result<bool> {
    let (name, overrides) = CONFIGS
        .iter()
        .find(|(n, _)| *n == cfg_name)
        .ok_or_else(|| anyhow::anyhow!("未知配置：{cfg_name}"))?;

    let synth_mems = crate::synth::generate(375, 20_261_112, 60);
    let mems = crate::synth::to_memories(&synth_mems);
    let edges = crate::synth::build_edges(&synth_mems);

    let run = paths::new_artifact(
        "matrix",
        Some(&format!("{profile}-{}", name.replace(|c: char| !c.is_alphanumeric(), ""))),
    )?;

    let h = Harness::init(
        profile,
        run.clone(),
        |cfg| {
            for (k, v) in *overrides {
                match *k {
                    "total_water_budget" => cfg.total_water_budget = *v,
                    "max_flow_depth" => cfg.max_flow_depth = *v as usize,
                    "max_lit_ball_count" => cfg.max_lit_ball_count = *v as usize,
                    "start_top_n" => cfg.start_top_n = *v as usize,
                    "token_budget" => cfg.token_budget = *v as usize,
                    "max_balls_per_inject" => cfg.max_balls_per_inject = *v as usize,
                    other => eprintln!("⚠️ 未知 override {other}"),
                }
            }
            if *name == "C4-平均分配" {
                cfg.split_mode = dayu_domain::SplitMode::Equal;
            }
        },
        false,
    )
    .await?;

    let texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();
    let queries = crate::synth::queries(60);
    let queries = &queries[..queries.len().min(30)];
    let mut all_texts = texts.clone();
    let q_texts: Vec<&str> = queries.iter().map(|q| q.q.as_str()).collect();
    all_texts.extend(q_texts.iter().copied());

    let meta = CacheMeta::new(profile, profile, h.dim, "corpus-375", "v1");
    let emb = h.embed_cached(&all_texts, meta, 64).await?;
    let (mem_vecs, q_vecs) = emb.vectors.split_at(mems.len());

    let (ids, _pipes) = h.seed_graph(&mems, mem_vecs, &edges).await?;
    let idx_of: std::collections::HashMap<u64, usize> =
        ids.iter().enumerate().map(|(i, id)| (id.0, i)).collect();

    let thresholds = [0.3, 0.45, 0.6, 0.7];
    let mut per_thr: std::collections::HashMap<&str, (usize, usize, usize)> =
        thresholds.iter().map(|t| (fmt_thr(*t), (0, 0, 0))).collect();

    let mut injected_total = 0usize;
    let mut recall_sum = 0.0;
    let mut recall_n = 0usize;
    // 注入球的余弦分布：矩阵的「准确率」只看阈值划分，
    // 这里补上连续分布——阈值调高时准确率上去了，可能只是注入数变少。
    let mut injected_cos: Vec<f64> = Vec::new();

    for (qi, q) in queries.iter().enumerate() {
        let out = h
            .core
            .recall_with_text_qid(&h.store, &q.q, dayu_domain::types::QueryId::new())
            .await
            .map_err(|e| anyhow::anyhow!("查询失败: {e}"))?;

        let mut injected: std::collections::HashSet<usize> = Default::default();
        for blk in &out.injection_blocks {
            for bid in &blk.ball_ids {
                if let Some(idx) = idx_of.get(&bid.0) {
                    injected.insert(*idx);
                }
            }
        }
        injected_total += injected.len();

        let sims: Vec<f64> = mem_vecs
            .iter()
            .map(|v| cos(&q_vecs[qi], v).unwrap_or(f64::NEG_INFINITY))
            .collect();
        injected_cos.extend(injected.iter().map(|i| sims[*i]));

        for t in thresholds {
            let relevant: Vec<usize> = (0..sims.len()).filter(|i| sims[*i] > t).collect();
            if relevant.is_empty() {
                continue;
            }
            let hit = relevant.iter().filter(|i| injected.contains(i)).count();
            let acc = per_thr.get_mut(fmt_thr(t)).expect("已初始化");
            acc.0 += hit;
            acc.1 += relevant.len();
            acc.2 += injected.len();
            if (t - 0.3).abs() < 1e-9 {
                recall_sum += hit as f64 / relevant.len() as f64;
                recall_n += 1;
            }
        }
    }

    let by_threshold: serde_json::Map<String, serde_json::Value> = per_thr
        .iter()
        .map(|(k, (hit, rel, inj))| {
            (
                k.to_string(),
                serde_json::json!({
                    "recall": if *rel == 0 { None } else { Some(*hit as f64 / *rel as f64) },
                    "avgRelevant": *rel as f64 / queries.len() as f64,
                    "avgInjected": *inj as f64 / queries.len() as f64,
                }),
            )
        })
        .collect();

    let stats = h
        .core
        .stats(&h.store)
        .await
        .map_err(|e| anyhow::anyhow!("stats 失败: {e}"))?;

    let payload = serde_json::json!({
        "profile": profile,
        "dim": h.dim,
        "config": name,
        "recall": if recall_n == 0 { None } else { Some(recall_sum / recall_n as f64) },
        "avgInjected": injected_total as f64 / queries.len() as f64,
        "byThreshold": by_threshold,
        "cosStats": {
            "mean": crate::stats::mean(&injected_cos),
            "p10": crate::stats::percentile(&injected_cos, 0.1),
            "p50": crate::stats::percentile(&injected_cos, 0.5),
            "p90": crate::stats::percentile(&injected_cos, 0.9),
            "strongRate": if injected_cos.is_empty() { None } else {
                Some(injected_cos.iter().filter(|c| **c >= 0.6).count() as f64
                    / injected_cos.len() as f64)
            },
        },
        "balls": stats.active_balls,
    });
    paths::write_json(std::path::Path::new(out), &payload)?;
    Ok(true)
}

/// 阈值做键名：`0.3` → `"0.30"`，避免浮点显示差异产生重复键
fn fmt_thr(t: f64) -> &'static str {
    match (t * 100.0).round() as u32 {
        30 => "0.30",
        45 => "0.45",
        60 => "0.60",
        70 => "0.70",
        _ => "0.00",
    }
}
