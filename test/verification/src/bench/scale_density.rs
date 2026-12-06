//! 相关球密度 × 规模：找出起始球在哪一档开始失效
//!
//! 只看一个数：**注入球里有多少比例真的和查询同话题**。
//!
//! 这个数随规模下降是必然的——球多了，随机噪声球也多。关键是找到
//! 「断崖点」：密度降到多少以下，起始球的余弦阈值就筛不出有效种子了。
//!
//! ```text
//! cargo xt bench scale-density --profile onnx --sizes 100,500,2000 --topics 60
//! ```
//!
//! 三档话题数对应三种密度（见 `synth::density`）：
//!
//! | topics | 强关联密度 | 场景 |
//! |--:|--:|:--|
//! | 60 | 1.7% | 宽松，起始球容易找到种子 |
//! | 20 | 5.0% | 接近真实记忆系统 |
//! | 12 | 8.3% | 重度相关，测预算截断 |

use anyhow::Result;

use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;
use crate::synth;

pub async fn run(args: &[String]) -> Result<bool> {
    let profile =
        crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "gguf".to_string());
    let sizes: Vec<usize> = crate::smoke::probe::arg_value(args, "--sizes")
        .unwrap_or_else(|| "100,500,2000".to_string())
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    let topics: usize = crate::smoke::probe::arg_num(args, "--topics").unwrap_or(60);
    let budget: f64 = crate::smoke::probe::arg_num(args, "--budget").unwrap_or(8.0);
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);

    anyhow::ensure!(!sizes.is_empty(), "--sizes 解析为空");

    let decl = ScenarioDecl::find("bench-scale-density")?;
    let timer = Timer::start();
    let run = paths::new_artifact(
        "scale-density",
        Some(&format!("{profile}-t{topics}")),
    )?;

    // 所有规模共用一份 query，这样跨规模可比
    let qs = synth::queries(topics);
    let qs = &qs[..qs.len().min(15)];

    let mut rows = Vec::new();
    for &n in &sizes {
        let mems = synth::generate(n, 20_261_112, topics);
        let dm = synth::to_memories(&mems);
        let edges = synth::build_edges(&mems);

        let mut texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();
        let q_texts: Vec<&str> = qs.iter().map(|q| q.q.as_str()).collect();
        texts.extend(q_texts.iter().copied());

        let h = Harness::init(
            &profile,
            paths::new_artifact("scale-density", Some(&format!("{profile}-n{n}")))?,
            |cfg| {
                cfg.total_water_budget = budget;
                cfg.token_budget = 1_000_000;
                cfg.max_balls_per_inject = 5000;
            },
            false,
        )
        .await?;

        let meta = CacheMeta::new(
            &profile,
            &profile,
            h.dim,
            "synth",
            format!("n={n};t={topics};seed=20261112"),
        );
        let emb = h.embed_cached(&texts, meta, chunk).await?;
        let (mem_vecs, _q) = emb.vectors.split_at(mems.len());

        let (ids, pipe_count) = h.seed_graph(&dm, mem_vecs, &edges).await?;
        let topic_of: std::collections::HashMap<u64, &str> =
            ids.iter().zip(&mems).map(|(id, m)| (id.0, m.topic)).collect();

        let mut hit = 0usize;
        let mut total = 0usize;
        let mut seed_hit = 0usize;
        let mut seed_total = 0usize;

        for q in qs {
            let out = h
                .core
                .recall_with_text_qid(&h.store, &q.q, dayu_domain::types::QueryId::new())
                .await
                .map_err(|e| anyhow::anyhow!("查询失败: {e}"))?;

            // 起始球 = 跳数为 0 的被点亮球。`lit_balls` 按到达顺序给出
            // 完整点亮路径，`hop == 0` 的那批就是起始球选中的结果。
            for lit in out.lit_balls.iter().filter(|b| b.depth == 0) {
                seed_total += 1;
                if topic_of.get(&lit.ball_id.0) == Some(&q.topic) {
                    seed_hit += 1;
                }
            }
            for blk in &out.injection_blocks {
                for bid in &blk.ball_ids {
                    total += 1;
                    if topic_of.get(&bid.0) == Some(&q.topic) {
                        hit += 1;
                    }
                }
            }
        }

        let rate = if total == 0 {
            None
        } else {
            Some(hit as f64 / total as f64)
        };
        let seed_rate = if seed_total == 0 {
            None
        } else {
            Some(seed_hit as f64 / seed_total as f64)
        };

        println!(
            "n={n:<6} 管道={pipe_count:<6} 注入={total:<6} 同话题率={:<7} 起始球命中率={}",
            rate.map(|v| format!("{:.3}", v * 100.0)).unwrap_or_else(|| "-".into()),
            seed_rate.map(|v| format!("{:.3}", v * 100.0)).unwrap_or_else(|| "-".into()),
        );

        rows.push(serde_json::json!({
            "balls": n,
            "topics": topics,
            "density": synth::density(n),
            "pipes": pipe_count,
            "injected": total,
            "topicHitRate": rate,
            "seedHitRate": seed_rate,
        }));
    }

    let report = serde_json::json!({
        "profile": profile,
        "budget": budget,
        "topics": topics,
        "rows": rows,
    });

    // 这里不做断言：scale-density 是**探测**，不是守门。
    // 「多大规模开始失效」是结论，不是错误——把结论写成断言会让
    // 阈值一变就红，而阈值本来就是这项实验要测的东西。
    paths::write_json(&run.result_path(), &report)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Bench,
        &timer,
        serde_json::json!({ "profile": profile, "sizes": sizes, "topics": topics }),
        &Checks::new(),
    )?;

    Ok(true)
}
