//! 规模测量：几十 / 几百 / 几千 / 几万 / 十万球
//!
//! 这是**测量**不是测试：产出是一张规模 × 参数的表格（延迟、命中率、图规模），
//! 没有 pass/fail，跑完永远退出码 0。要「规模上不出错」的判定，用 `smoke` 的不变量。
//!
//! ```text
//! cargo xt bench scale --profile onnx --balls 100
//! cargo xt bench scale --profile onnx --ladder
//! cargo xt bench scale --profile onnx --ladder --skip 100000
//! cargo xt bench scale --profile onnx --balls 5000 --budgets 1.0,2.5,10
//! cargo xt bench scale --profile onnx --balls 5000 --tops 3,5,10
//! ```
//!
//! 产物：`test/artifacts/<时间戳>-scale-<tag>/{meta.json, result.json, db/, logs/}`

use std::time::Instant;

use anyhow::Result;

use crate::config::{Kind, ScenarioDecl};
use crate::corpus;
use crate::dataset::{Dataset, Memory};
use crate::harness::{write_meta, Harness, Timer};
use crate::paths;
use crate::stats::mean;

/// 单组的参数组合
#[derive(Debug, Clone)]
struct Cell {
    balls: usize,
    budget: f64,
    sig: f64,
    start_top_n: usize,
}

pub async fn run(args: &[String]) -> Result<bool> {
    let profile = crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "http".to_string());
    let dataset_id =
        crate::smoke::probe::arg_value(args, "--dataset").unwrap_or_else(|| "main".to_string());
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);
    let skip: usize = crate::smoke::probe::arg_num(args, "--skip").unwrap_or(0);
    let ladder = crate::smoke::probe::has_flag(args, "--ladder");

    let budgets = list_arg_f64(args, "--budgets").unwrap_or_else(|| vec![f64::NAN]);
    let tops = list_arg_usize(args, "--tops").unwrap_or_else(|| vec![0]);

    let ds = Dataset::load(&dataset_id)?;
    let decl = ScenarioDecl::find("bench-scale")?;

    let cells = build_cells(&ds, args, ladder, skip, &budgets, &tops);

    let mut rows = Vec::with_capacity(cells.len());
    for cell in &cells {
        match run_one(&profile, &ds, cell, chunk).await {
            Ok(r) => rows.push(r),
            Err(e) => {
                eprintln!("✗ balls={} budget={} topN={}: {e:#}", cell.balls, cell.budget, cell.start_top_n);
                rows.push(serde_json::json!({
                    "balls": cell.balls,
                    "budget": cell.budget,
                    "startTopN": cell.start_top_n,
                    "error": format!("{e:#}"),
                }));
            }
        }
    }

    print_table(&rows);
    let _ = decl;
    Ok(true)
}

fn build_cells(
    ds: &Dataset,
    args: &[String],
    ladder: bool,
    skip: usize,
    budgets: &[f64],
    tops: &[usize],
) -> Vec<Cell> {
    let base_budget: f64 = crate::smoke::probe::arg_num(args, "--budget").unwrap_or(2.5);
    let base_sig: f64 = crate::smoke::probe::arg_num(args, "--sig").unwrap_or(1.0);
    let base_top: usize = crate::smoke::probe::arg_num(args, "--top").unwrap_or(20);

    let balls_list: Vec<usize> = if ladder {
        [50, 500, 5000, 50_000, 100_000]
            .into_iter()
            .filter(|n| *n >= skip)
            .filter(|n| *n <= ds.memories.len())
            .collect()
    } else {
        vec![crate::smoke::probe::arg_num(args, "--balls").unwrap_or(100)]
    };

    let mut cells = Vec::new();
    for &balls in &balls_list {
        for &budget in budgets {
            for &top in tops {
                cells.push(Cell {
                    balls,
                    budget: if budget.is_nan() { base_budget } else { budget },
                    sig: base_sig,
                    start_top_n: if top == 0 { base_top } else { top },
                });
            }
        }
    }
    cells
}

/// `--budgets 1.0,2.5,10` → `[1.0, 2.5, 10.0]`
fn list_arg_f64(args: &[String], key: &str) -> Option<Vec<f64>> {
    let raw = crate::smoke::probe::arg_value(args, key)?;
    Some(
        raw.split(',')
            .filter_map(|s| s.trim().parse::<f64>().ok())
            .collect(),
    )
}

/// `--tops 3,5,10` → `[3, 5, 10]`
fn list_arg_usize(args: &[String], key: &str) -> Option<Vec<usize>> {
    let raw = crate::smoke::probe::arg_value(args, key)?;
    Some(
        raw.split(',')
            .filter_map(|s| s.trim().parse::<usize>().ok())
            .collect(),
    )
}

async fn run_one(profile: &str, ds: &Dataset, cell: &Cell, chunk: usize) -> Result<serde_json::Value> {
    let tag = format!("{profile}-{}b-b{}-t{}", cell.balls, cell.budget, cell.start_top_n);
    let timer = Timer::start();
    let run = paths::new_artifact("scale", Some(&tag))?;

    let t_init = Instant::now();
    let h = Harness::init(
        profile,
        run.clone(),
        |cfg| {
            cfg.total_water_budget = cell.budget;
            cfg.start_top_n = cell.start_top_n;
        },
        false,
    )
    .await?;
    let init_ms = t_init.elapsed().as_millis() as u64;

    // ---------- 1. 嵌入（带缓存） ----------
    let mems: Vec<Memory> = ds.memories(cell.balls)?.to_vec();
    let texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();
    let meta = crate::cache::CacheMeta::new(
        profile,
        profile,
        h.dim,
        ds.id.clone(),
        ds.source_hash.clone(),
    );
    let t = Instant::now();
    let emb = h.embed_cached(&texts, meta, chunk).await?;
    let embed_ms = t.elapsed().as_millis() as u64;

    // ---------- 2. 建图 ----------
    let edges = corpus::build_edges(&mems);
    let t = Instant::now();
    let (ids, pipes) = h.seed_graph(&mems, &emb.vectors, &edges).await?;
    let create_ms = t.elapsed().as_millis() as u64;

    // ---------- 3. 查询 ----------
    let domain_of: std::collections::HashMap<_, _> = ids
        .iter()
        .zip(&mems)
        .map(|(id, m)| (*id, m.domain.clone()))
        .collect();

    let mut qrows = Vec::with_capacity(ds.queries.len());
    for q in &ds.queries {
        let t = Instant::now();
        let out = match h
            .core
            .recall_with_text_qid(&h.store, &q.q, dayu_domain::types::QueryId::new())
            .await
        {
            Ok(o) => o,
            Err(e) => {
                qrows.push(serde_json::json!({
                    "query": q.q,
                    "domain": q.domain,
                    "error": e.to_string(),
                    "elapsedMs": t.elapsed().as_millis() as u64,
                }));
                continue;
            }
        };
        let elapsed_ms = t.elapsed().as_millis() as u64;

        let mut hit = 0usize;
        let mut counted = 0usize;
        for blk in &out.injection_blocks {
            let doms: Vec<&String> = blk
                .ball_ids
                .iter()
                .filter_map(|id| domain_of.get(id))
                .collect();
            if doms.is_empty() {
                continue;
            }
            counted += 1;
            if doms.iter().any(|d| **d == q.domain) {
                hit += 1;
            }
        }

        qrows.push(serde_json::json!({
            "query": q.q,
            "domain": q.domain,
            "elapsedMs": elapsed_ms,
            "start": out.stats.start_count,
            "lit": out.stats.lit_count,
            "blocked": out.stats.blocked_pipe_count,
            "strengthened": out.stats.strengthened_count,
            "blocks": out.stats.block_count,
            "tokens": out.stats.token_count,
            "hitBlocks": hit,
            "countedBlocks": counted,
        }));
    }

    let stats = h.core.stats(&h.store).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    let db_mb = paths::db_bytes(&run.db_path())
        .map(|b| (b as f64 / 1_048_576.0 * 10.0).round() / 10.0)
        .unwrap_or(0.0);

    // ---------- 汇总 ----------
    let ok: Vec<&serde_json::Value> = qrows.iter().filter(|r| r.get("error").is_none()).collect();
    let avg = |key: &str| -> f64 {
        let xs: Vec<f64> = ok
            .iter()
            .filter_map(|r| r.get(key).and_then(|v| v.as_f64()))
            .collect();
        mean(&xs).unwrap_or(0.0)
    };
    let hit_total: u64 = ok
        .iter()
        .filter_map(|r| r.get("hitBlocks").and_then(|v| v.as_u64()))
        .sum();
    let cnt_total: u64 = ok
        .iter()
        .filter_map(|r| r.get("countedBlocks").and_then(|v| v.as_u64()))
        .sum();

    let result = serde_json::json!({
        "dataset": ds.id,
        "datasetSourceHash": &ds.source_hash[..ds.source_hash.len().min(8)],
        "balls": cell.balls,
        "pipes": pipes,
        "dim": h.dim,
        "budget": cell.budget,
        "sig": cell.sig,
        "startTopN": cell.start_top_n,
        "initMs": init_ms,
        "embedMs": embed_ms,
        "embedUnique": emb.unique,
        "embedMissing": emb.missing,
        "embedApiCalls": emb.api_calls,
        "createMs": create_ms,
        "dbSizeMB": db_mb,
        "avgStart": avg("start"),
        "avgLit": avg("lit"),
        "avgBlocked": avg("blocked"),
        "avgStrengthened": avg("strengthened"),
        "avgBlocks": avg("blocks"),
        "avgTokens": avg("tokens"),
        "avgRecallMs": avg("elapsedMs"),
        "domainHitRate": if cnt_total > 0 {
            Some((hit_total as f64 / cnt_total as f64 * 1000.0).round() / 1000.0)
        } else { None },
        "failedQueries": qrows.len() - ok.len(),
        "stats": {
            "activeBalls": stats.active_balls,
            "archivedBalls": stats.archived_balls,
            "embeddingDim": stats.embedding_dim,
        },
        "rows": qrows,
    });

    write_meta(
        &run,
        "bench-scale",
        Kind::Bench,
        &timer,
        serde_json::json!({
            "profile": profile,
            "params": {
                "balls": cell.balls,
                "budget": cell.budget,
                "sig": cell.sig,
                "startTopN": cell.start_top_n,
            },
            "dim": h.dim,
            "cache": emb.cache_path,
            "dataset": ds.summary(),
        }),
        &crate::harness::Checks::new(),
    )?;
    paths::write_json(&run.result_path(), &result)?;

    Ok(result)
}

fn print_table(rows: &[serde_json::Value]) {
    println!();
    println!(
        "{:>8} {:>7} {:>6} {:>9} {:>9} {:>9} {:>8} {:>8} {:>7}",
        "balls", "budget", "topN", "recallMs", "hitRate", "tokens", "blocks", "dbMB", "pipes"
    );
    println!("{}", "-".repeat(84));
    for r in rows {
        let g = |k: &str| r.get(k).cloned().unwrap_or(serde_json::Value::Null);
        if let Some(err) = r.get("error").and_then(|v| v.as_str()) {
            println!("{:>8} {:>7} {:>6}  ✗ {err}", g("balls"), g("budget"), g("startTopN"));
            continue;
        }
        println!(
            "{:>8} {:>7} {:>6} {:>9.0} {:>9} {:>9.0} {:>8.1} {:>8.1} {:>7}",
            g("balls"),
            g("budget"),
            g("startTopN"),
            g("avgRecallMs").as_f64().unwrap_or(0.0),
            g("domainHitRate")
                .as_f64()
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "-".into()),
            g("avgTokens").as_f64().unwrap_or(0.0),
            g("avgBlocks").as_f64().unwrap_or(0.0),
            g("dbSizeMB").as_f64().unwrap_or(0.0),
            g("pipes"),
        );
    }
    println!();
}
