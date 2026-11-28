//! 召回球的语义级相关率测量
//!
//! 不看「领域命中」这种粗粒度标签，直接算 query 与每个召回球的余弦。
//!
//! 四个指标：
//!
//! 1. **注入球余弦分布**（均值 / 中位 / P10 / P90 / 分档占比）
//! 2. **精确率**：注入球中落在「全库 Top-20 近邻」内的比例
//! 3. **召回率**：全库 Top-20 近邻中被注入的比例
//! 4. **随机基线**：确定性抽 5 球的平均余弦（噪音水位）
//!
//! ```text
//! cargo xt bench relevance --profile onnx --balls 5000 --budget 10 --top 5
//! cargo xt bench relevance --profile onnx --balls 5000 --inject 5    # 测预算截断
//! cargo xt bench relevance --profile onnx --merge                    # 测合并对召回的影响
//! ```
//!
//! `--merge` 只比 `meanCos` / `cos@K`：`precision@20` 依赖「全库真值集」，
//! 合并后集合变了，与未合并的跑不可比。

use anyhow::Result;

use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::corpus;
use crate::dataset::Dataset;
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;
use crate::stats::{cos, mean, percentile};

/// 强关联 / 印象球的两条余弦门槛，与引擎默认值对齐：
/// `strengthen_eligibility_threshold = 0.6`、`impression_threshold = 0.4`。
///
/// 写死在这里而不是读配置，是因为这两个数是**测量口径**而非可调参数——
/// 调了配置就该同时调口径，否则跨运行不可比。
const STRONG_COS: f64 = 0.6;
const IMPRESSION_COS: f64 = 0.4;

pub async fn run(args: &[String]) -> Result<bool> {
    let profile =
        crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "http".to_string());
    let dataset_id =
        crate::smoke::probe::arg_value(args, "--dataset").unwrap_or_else(|| "main".to_string());
    let balls: usize = crate::smoke::probe::arg_num(args, "--balls").unwrap_or(5000);
    let budget: f64 = crate::smoke::probe::arg_num(args, "--budget").unwrap_or(10.0);
    let top: usize = crate::smoke::probe::arg_num(args, "--top").unwrap_or(5);
    // 起始球的相对阈值：`cos >= 最佳命中 × RELATIVE`。
    // 0.85 是默认值，但实测它会挡住大部分「强关联但非最佳」的球——
    // best 约 0.75 时阈值就是 0.64，cos 在 0.60~0.64 的强关联球全部出局。
    let relative: f64 = crate::smoke::probe::arg_num(args, "--relative").unwrap_or(0.85);
    let inject: usize = crate::smoke::probe::arg_num(args, "--inject").unwrap_or(5000);
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);
    let do_merge = crate::smoke::probe::has_flag(args, "--merge");

    let decl = ScenarioDecl::find("bench-relevance")?;
    let ds = Dataset::load(&dataset_id)?;
    let timer = Timer::start();
    // 目录名必须带 budget / top：只带球数的话，同规模不同预算会互相覆盖，
    // 「一次运行 = 一个自描述目录」就失效了
    let tag = format!(
        "{profile}-{balls}b-b{budget}-t{top}-r{relative}-i{inject}{}",
        if do_merge { "-merged" } else { "" }
    );
    let run = paths::new_artifact("relevance", Some(&tag))?;

    // 放宽注入预算：让尽可能多的点亮球都渲染出来，测的是「召回」而不是「预算截断」
    let h = Harness::init(
        &profile,
        run.clone(),
        |cfg| {
            cfg.total_water_budget = budget;
            cfg.start_top_n = top;
            cfg.start_ball_relative_threshold = relative;
            cfg.token_budget = 1_000_000;
            cfg.max_balls_per_inject = inject;
        },
        false,
    )
    .await?;

    let mems = ds.memories(balls)?.to_vec();
    let mem_texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();
    let query_texts: Vec<&str> = ds.queries.iter().map(|q| q.q.as_str()).collect();
    let mut all_texts = mem_texts.clone();
    all_texts.extend(query_texts.iter().copied());

    let meta = CacheMeta::new(
        &profile,
        &profile,
        h.dim,
        ds.id.clone(),
        ds.source_hash.clone(),
    );
    let emb = h.embed_cached(&all_texts, meta, chunk).await?;
    let (mem_vecs, query_vecs) = emb.vectors.split_at(mem_texts.len());

    let edges = corpus::build_edges(&mems);
    let (ids, _pipes) = h.seed_graph(&mems, mem_vecs, &edges).await?;

    let merge_report = if do_merge {
        let r = h
            .core
            .merge_sweep(&h.store)
            .await
            .map_err(|e| anyhow::anyhow!("merge_sweep 失败: {e}"))?;
        println!(
            "\n[merge] 扫描={} 簇={} 合并={} 删除={} 最大簇={}",
            r.scanned, r.clusters, r.merged, r.balls_removed, r.max_cluster_size
        );
        Some(r)
    } else {
        None
    };

    let id_to_idx: std::collections::HashMap<_, _> =
        ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();

    let mut per_query = Vec::with_capacity(ds.queries.len());
    let mut all_cos: Vec<f64> = Vec::new();
    let mut all_hit20 = 0usize;
    let mut all_recalled = 0usize;
    let mut all_gt20 = 0usize;
    let mut rnd_cos: Vec<f64> = Vec::new();

    for (qi, q) in ds.queries.iter().enumerate() {
        let qv = &query_vecs[qi];

        // 全库余弦 → 真值排序
        let all: Vec<f64> = mem_vecs
            .iter()
            .map(|v| cos(qv, v).unwrap_or(f64::NEG_INFINITY))
            .collect();
        let mut order: Vec<usize> = (0..all.len()).collect();
        order.sort_by(|a, b| all[*b].partial_cmp(&all[*a]).unwrap_or(std::cmp::Ordering::Equal));
        let gt_top20: std::collections::HashSet<u64> =
            order.iter().take(20).map(|i| ids[*i].0).collect();

        let out = h
            .core
            .recall_with_text_qid(&h.store, &q.q, dayu_domain::types::QueryId::new())
            .await
            .map_err(|e| anyhow::anyhow!("查询 `{}` 失败: {e}", q.q))?;

        let mut recalled: Vec<(u64, f64, String, String, String)> = Vec::new();
        for blk in &out.injection_blocks {
            for bid in &blk.ball_ids {
                let Some(idx) = id_to_idx.get(bid) else {
                    continue;
                };
                recalled.push((
                    bid.0,
                    all[*idx],
                    mems[*idx].domain.clone(),
                    mems[*idx].text.clone(),
                    format!("{:?}", blk.confidence),
                ));
            }
        }

        let cosines: Vec<f64> = recalled.iter().map(|r| r.1).collect();
        let hit_top20 = recalled.iter().filter(|r| gt_top20.contains(&r.0)).count();
        // 随机基线：确定性抽 5 球（不用 RNG，保证同一 qi 每次都抽同一批）
        for k in 0..5usize {
            rnd_cos.push(all[(qi * 977 + k * 131) % balls]);
        }

        all_cos.extend(&cosines);
        all_hit20 += hit_top20;
        all_recalled += recalled.len();
        all_gt20 += gt_top20.len();

        per_query.push(serde_json::json!({
            "query": q.q,
            "domain": q.domain,
            "recalled": recalled.len(),
            "meanCos": mean(&cosines),
            "cosP10": percentile(&cosines, 0.1),
            "cosP50": percentile(&cosines, 0.5),
            "cosP90": percentile(&cosines, 0.9),
            "strongRate": if cosines.is_empty() { None } else {
                Some(cosines.iter().filter(|c| **c >= STRONG_COS).count() as f64 / cosines.len() as f64)
            },
            "impressionRate": if cosines.is_empty() { None } else {
                Some(cosines.iter().filter(|c| **c >= IMPRESSION_COS).count() as f64 / cosines.len() as f64)
            },
            "hitTop20": hit_top20,
            "precision20": if recalled.is_empty() { None } else {
                Some(hit_top20 as f64 / recalled.len() as f64)
            },
            "recall20": Some(hit_top20 as f64 / gt_top20.len().max(1) as f64),
        }));
    }

    let result = serde_json::json!({
        "profile": profile,
        "dataset": ds.id,
        "dim": h.dim,
        "balls": balls,
        "budget": budget,
        "top": top,
        "relative": relative,
        "inject": inject,
        "merged": do_merge,
        "mergeReport": merge_report.as_ref().map(|r| serde_json::json!({
            "scanned": r.scanned,
            "clusters": r.clusters,
            "merged": r.merged,
            "ballsRemoved": r.balls_removed,
            "maxClusterSize": r.max_cluster_size,
        })),
        "overall": {
            "recalled": all_recalled,
            "meanCos": mean(&all_cos),
            "cosP10": percentile(&all_cos, 0.1),
            "cosP50": percentile(&all_cos, 0.5),
            "cosP90": percentile(&all_cos, 0.9),
            "strongRate": if all_cos.is_empty() { None } else {
                Some(all_cos.iter().filter(|c| **c >= STRONG_COS).count() as f64 / all_cos.len() as f64)
            },
            "impressionRate": if all_cos.is_empty() { None } else {
                Some(all_cos.iter().filter(|c| **c >= IMPRESSION_COS).count() as f64 / all_cos.len() as f64)
            },
            "precision20": if all_recalled == 0 { None } else {
                Some(all_hit20 as f64 / all_recalled as f64)
            },
            "recall20": Some(all_hit20 as f64 / all_gt20.max(1) as f64),
            "randomBaselineCos": mean(&rnd_cos),
        },
        "queries": per_query,
    });

    paths::write_json(&run.result_path(), &result)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Bench,
        &timer,
        serde_json::json!({
            "profile": profile,
            "dim": h.dim,
            "cache": emb.cache_path,
            "params": {
                "balls": balls, "budget": budget, "top": top,
                "relative": relative, "inject": inject, "merge": do_merge,
            },
        }),
        &Checks::new(),
    )?;

    let o = &result["overall"];
    let f = |k: &str| o[k].as_f64().map(|v| format!("{v:.3}")).unwrap_or_else(|| "-".into());
    println!(
        "\n注入 {} 球：meanCos={} p10={} p50={} p90={}",
        all_recalled,
        f("meanCos"),
        f("cosP10"),
        f("cosP50"),
        f("cosP90")
    );
    println!(
        "  强关联占比={} 印象球占比={} precision@20={} recall@20={} 随机基线={}",
        f("strongRate"),
        f("impressionRate"),
        f("precision20"),
        f("recall20"),
        f("randomBaselineCos")
    );

    Ok(true)
}
