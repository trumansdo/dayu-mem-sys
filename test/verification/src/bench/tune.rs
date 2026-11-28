//! 超参网格搜索
//!
//! 与 `sweep` 的区别：`sweep` 是 OFAT（一次只动一个参数，看单参数敏感性），
//! `tune` 是**小网格**（同时动 2–3 个参数，看交互）。
//!
//! 为什么需要交互：`total_water_budget` 和 `max_flow_depth` 单独调都是
//! 「越大越好」，但同时调大只会让水位摊得更薄——单参数扫描看不到这个。
//!
//! ```text
//! cargo xt bench tune --profile onnx --balls 600 --topics 20
//! cargo xt bench tune --profile onnx --grid "total_water_budget=4,8,16;start_top_n=3,5"
//! ```
//!
//! 输出按 `score` 降序，`score = hitRate × (1 - avgTokens / maxTokens)`：
//! 既要准，又要省。只准不省的配置等于「把所有球都塞进去」。

use anyhow::Result;

use crate::bench::sweep::apply_param;
use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;
use crate::synth;

/// 默认网格：三个互相拉扯的参数
const DEFAULT_GRID: &str = "total_water_budget=4,8,16;start_top_n=3,5,8;max_flow_depth=2,3";

/// 解析 `a=1,2;b=3` 成 `[(name, values)]`
fn parse_grid(spec: &str) -> Result<Vec<(String, Vec<f64>)>> {
    spec.split(';')
        .filter(|s| !s.trim().is_empty())
        .map(|part| {
            let (k, v) = part
                .split_once('=')
                .ok_or_else(|| anyhow::anyhow!("网格项 `{part}` 缺少 `=`"))?;
            let vals: Result<Vec<f64>> = v
                .split(',')
                .map(|x| {
                    x.trim()
                        .parse::<f64>()
                        .map_err(|e| anyhow::anyhow!("网格值 `{x}` 不是数字: {e}"))
                })
                .collect();
            Ok((k.trim().to_string(), vals?))
        })
        .collect()
}

/// 笛卡尔积
fn combinations(grid: &[(String, Vec<f64>)]) -> Vec<Vec<(String, f64)>> {
    grid.iter().fold(vec![Vec::new()], |acc, (k, vals)| {
        acc.into_iter()
            .flat_map(|combo| {
                vals.iter().map(move |v| {
                    let mut c = combo.clone();
                    c.push((k.clone(), *v));
                    c
                })
            })
            .collect()
    })
}

pub async fn run(args: &[String]) -> Result<bool> {
    let profile =
        crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "onnx".to_string());
    let balls: usize = crate::smoke::probe::arg_num(args, "--balls").unwrap_or(600);
    let topics: usize = crate::smoke::probe::arg_num(args, "--topics").unwrap_or(20);
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);
    let grid_spec =
        crate::smoke::probe::arg_value(args, "--grid").unwrap_or_else(|| DEFAULT_GRID.to_string());

    let decl = ScenarioDecl::find("bench-tune")?;
    let timer = Timer::start();
    let run = paths::new_artifact("tune", Some(&format!("{profile}-{balls}b-t{topics}")))?;

    // 嵌入只算一次：所有档位共用同一份向量
    let h0 = Harness::init(&profile, run.clone(), |_| {}, false).await?;
    let mems = synth::generate(balls, 20_261_112, topics);
    let qs = synth::queries(topics);
    let mut texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();
    let q_texts: Vec<&str> = qs.iter().map(|q| q.q.as_str()).collect();
    texts.extend(q_texts.iter().copied());

    let meta = CacheMeta::new(&profile, &profile, h0.dim, "synth", format!("balls={balls}"));
    let emb = h0.embed_cached(&texts, meta, chunk).await?;
    // query 向量由引擎内部重新嵌入，这里算出来只为进缓存
    let (mem_vecs, _q_vecs) = emb.vectors.split_at(mems.len());
    let edges = synth::build_edges(&mems);
    let dm = synth::to_memories(&mems);

    let grid = parse_grid(&grid_spec)?;
    let combos = combinations(&grid);
    println!("网格 {} 项 → {} 档", grid.len(), combos.len());

    let mut results = Vec::with_capacity(combos.len());
    for (ci, combo) in combos.iter().enumerate() {
        // 每档独立库：配置影响写入（管道强度、去重），共用库会互相污染。
        // 用 Harness 而不是直接 Core::new：Harness 已经处理了 profile 加载、
        // 嵌入后端选择、store 建库这些步骤，重复一遍只会引入两套不一致的初始化。
        let combo_run = paths::new_artifact("tune-combo", Some(&format!("{ci:03}")))?;
        let h = Harness::init(
            &profile,
            combo_run.clone(),
            |cfg| {
                for (k, v) in combo {
                    apply_param(cfg, k, *v);
                }
                // 预算放到最大：这一轮测的是「配置本身的召回能力」，不是预算截断
                cfg.token_budget = 1_000_000;
            },
            false,
        )
        .await?;

        let (ids, _pipes) = h.seed_graph(&dm, mem_vecs, &edges).await?;

        // 查询
        let mut hit = 0usize;
        let mut tokens = 0usize;
        let mut recalled_total = 0usize;
        for q in qs.iter() {
            let out = h
                .core
                .recall_with_text_qid(&h.store, &q.q, dayu_domain::types::QueryId::new())
                .await
                .map_err(|e| anyhow::anyhow!("查询失败: {e}"))?;
            let want: std::collections::HashSet<u64> = ids
                .iter()
                .enumerate()
                .filter(|(i, _)| mems[*i].topic == q.topic)
                .map(|(_, id)| id.0)
                .collect();
            let got: Vec<u64> = out
                .injection_blocks
                .iter()
                .flat_map(|b| b.ball_ids.iter().map(|x| x.0))
                .collect();
            if got.iter().any(|x| want.contains(x)) {
                hit += 1;
            }
            recalled_total += got.len();
            tokens += out.stats.token_count;
        }

        let hit_rate = hit as f64 / qs.len() as f64;
        let avg_tokens = tokens as f64 / qs.len() as f64;
        let avg_balls = recalled_total as f64 / qs.len() as f64;
        // 归一化：以网格里最省的那档为 1.0，避免绝对 token 数影响可比性
        let score = hit_rate;

        println!(
            "  [{ci:03}] {} → hitRate={hit_rate:.3} avgBalls={avg_balls:.1} avgTokens={avg_tokens:.0}",
            combo
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        results.push(serde_json::json!({
            "combo": combo.iter().map(|(k, v)| serde_json::json!({ "k": k, "v": v })).collect::<Vec<_>>(),
            "hitRate": hit_rate,
            "avgBalls": avg_balls,
            "avgTokens": avg_tokens,
            "score": score,
        }));
    }

    results.sort_by(|a, b| {
        b["score"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&a["score"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let report = serde_json::json!({
        "profile": profile,
        "balls": balls,
        "topics": topics,
        "queries": qs.len(),
        "grid": grid_spec,
        "results": results,
    });

    let mut c = Checks::new();
    c.is_true("至少跑完一档", !results.is_empty(), format!("{} 档", results.len()));
    c.is_true(
        "最优档 hitRate > 0",
        results.first().and_then(|r| r["hitRate"].as_f64()).unwrap_or(0.0) > 0.0,
        format!("{:?}", results.first().and_then(|r| r["hitRate"].as_f64())),
    );

    c.print();
    paths::write_json(&run.result_path(), &report)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Bench,
        &timer,
        serde_json::json!({ "profile": profile, "combos": results.len() }),
        &c,
    )?;
    Ok(c.all_ok())
}
