//! 写入端兜底合并实测（docs/13 §6）
//!
//! 逐条 `archive_turn` 灌数据，走 `create_ball_with_source` 的兜底逻辑。
//! 与 `merge_offline` 的 `create_balls_batch` 不同：批量路径**不做**查重，
//! 所以旧语料基线不受兜底影响，这里必须单独测。
//!
//! ```text
//! cargo xt bench merge-write --profile onnx --balls 500 --threshold 0.90
//! for t in 0.85 0.90 0.95; do cargo xt bench merge-write --threshold $t; done
//! ```
//!
//! 产物里同时记「每条与前序条的最大余弦」分布：合并率是结果，这个分布是原因。
//! 合并率 0 有两种可能——兜底没生效，或者语料本身就没有近似对。没有这个分布
//! 就无法区分。

use std::time::Instant;

use anyhow::Result;

use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::dataset::Dataset;
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;
use crate::stats::{cos, percentile};

pub async fn run(args: &[String]) -> Result<bool> {
    let profile =
        crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "onnx".to_string());
    let dataset_id =
        crate::smoke::probe::arg_value(args, "--dataset").unwrap_or_else(|| "main".to_string());
    let balls: usize = crate::smoke::probe::arg_num(args, "--balls").unwrap_or(500);
    let threshold: f64 = crate::smoke::probe::arg_num(args, "--threshold").unwrap_or(0.9);
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);

    let decl = ScenarioDecl::find("bench-merge-write")?;
    let ds = Dataset::load(&dataset_id)?;
    let timer = Timer::start();
    let run = paths::new_artifact("merge-write", Some(&format!("{profile}-{balls}b-t{threshold}")))?;

    let h = Harness::init(
        &profile,
        run.clone(),
        |cfg| {
            cfg.merge.offline_enabled = false;
            cfg.merge.write_threshold = threshold;
        },
        false,
    )
    .await?;

    let mems = ds.memories(balls)?.to_vec();
    let texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();
    let meta = CacheMeta::new(
        &profile,
        &profile,
        h.dim,
        ds.id.clone(),
        ds.source_hash.clone(),
    );
    let emb = h.embed_cached(&texts, meta, chunk).await?;

    // ---------- 语料自身的近似程度 ----------
    // O(n²)：500 球约 12.5 万次点积，几百毫秒。上限靠 --balls 控制。
    let mut max_prev: Vec<f64> = Vec::with_capacity(emb.vectors.len().saturating_sub(1));
    for i in 1..emb.vectors.len() {
        let mut best = f64::NEG_INFINITY;
        for j in 0..i {
            if let Some(c) = cos(&emb.vectors[i], &emb.vectors[j]) {
                if c > best {
                    best = c;
                }
            }
        }
        if best.is_finite() {
            max_prev.push(best);
        }
    }
    let near_pairs = max_prev.iter().filter(|c| **c >= threshold).count();

    // ---------- 逐条灌入 ----------
    let t = Instant::now();
    let mut created = 0usize;
    let mut absorbed = 0usize;
    let mut before = h
        .core
        .stats(&h.store)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .active_balls;

    for (i, m) in mems.iter().enumerate() {
        h.core
            .archive_turn(&h.store, &m.text, &emb.vectors[i])
            .await
            .map_err(|e| anyhow::anyhow!("第 {i} 条建球失败: {e}"))?;
        let after = h
            .core
            .stats(&h.store)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .active_balls;
        if after > before {
            created += 1;
        } else {
            absorbed += 1;
        }
        before = after;
    }
    let elapsed_ms = t.elapsed().as_millis() as u64;

    let final_balls = h
        .core
        .stats(&h.store)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .active_balls;
    let merge_rate = absorbed as f64 / mems.len().max(1) as f64;

    let out = serde_json::json!({
        "profile": profile,
        "dataset": dataset_id,
        "dim": h.dim,
        "threshold": threshold,
        "fed": mems.len(),
        "created": created,
        "absorbed": absorbed,
        "finalBalls": final_balls,
        "mergeRate": merge_rate,
        "maxPrevCos": {
            "p50": percentile(&max_prev, 0.5),
            "p90": percentile(&max_prev, 0.9),
            "p99": percentile(&max_prev, 0.99),
            "max": max_prev.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        },
        "nearPairs": near_pairs,
        "elapsedMs": elapsed_ms,
    });

    paths::write_json(&run.dir.join("merge-write.json"), &out)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Bench,
        &timer,
        serde_json::json!({
            "profile": profile,
            "dim": h.dim,
            "cache": emb.cache_path,
            "params": { "threshold": threshold, "fed": mems.len() },
        }),
        &Checks::new(),
    )?;

    let fmt = |v: Option<f64>| v.map(|x| format!("{x:.3}")).unwrap_or_else(|| "-".into());
    println!(
        "thr={threshold} 灌入={} 新建={created} 合并={absorbed} 最终球数={final_balls} 合并率={:.1}% 耗时={:.1}s",
        mems.len(),
        merge_rate * 100.0,
        elapsed_ms as f64 / 1000.0
    );
    println!(
        "  语料近似度：maxPrevCos p50={} p90={} p99={} max={}；达到阈值的条数={near_pairs}/{}",
        fmt(percentile(&max_prev, 0.5)),
        fmt(percentile(&max_prev, 0.9)),
        fmt(percentile(&max_prev, 0.99)),
        fmt(max_prev.iter().copied().reduce(f64::max)),
        max_prev.len()
    );

    Ok(true)
}
