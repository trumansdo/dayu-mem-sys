//! 离线合并实测（docs/13 §6）
//!
//! 与 `merge_smoke` 互补：那边测写入端兜底（逐条 archive_turn），
//! 这边先用 `create_balls_batch` 绕过兜底灌满全库，再跑一轮 `merge_sweep`。
//!
//! ```text
//! cargo xt bench merge-offline --profile onnx --balls 500 --threshold 0.88
//! cargo xt bench merge-offline --profile onnx --dry-run    # 只统计不落库
//! ```
//!
//! 关键在 `write_enabled = false`：关掉写入端兜底才能保证灌入的是原始条数，
//! 否则「灌 500 条得到 320 个球」会让收缩率失去基准。

use std::time::Instant;

use anyhow::Result;

use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::corpus;
use crate::dataset::Dataset;
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;

pub async fn run(args: &[String]) -> Result<bool> {
    let profile =
        crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "onnx".to_string());
    let dataset_id =
        crate::smoke::probe::arg_value(args, "--dataset").unwrap_or_else(|| "main".to_string());
    let balls: usize = crate::smoke::probe::arg_num(args, "--balls").unwrap_or(500);
    let threshold: f64 = crate::smoke::probe::arg_num(args, "--threshold").unwrap_or(0.88);
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);
    let dry_run = crate::smoke::probe::has_flag(args, "--dry-run");

    let decl = ScenarioDecl::find("bench-merge-offline")?;
    let ds = Dataset::load(&dataset_id)?;
    let timer = Timer::start();
    let tag = format!(
        "{profile}-{balls}b-t{threshold}{}",
        if dry_run { "-dry" } else { "" }
    );
    let run = paths::new_artifact("merge-offline", Some(&tag))?;

    let h = Harness::init(
        &profile,
        run.clone(),
        |cfg| {
            cfg.merge.write_enabled = false;
            cfg.merge.offline_threshold = threshold;
            cfg.merge.dry_run = dry_run;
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

    let edges = corpus::build_edges(&mems);
    h.seed_graph(&mems, &emb.vectors, &edges).await?;

    let before = h
        .core
        .stats(&h.store)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .active_balls;

    let t = Instant::now();
    let report = h
        .core
        .merge_sweep(&h.store)
        .await
        .map_err(|e| anyhow::anyhow!("merge_sweep 失败: {e}"))?;
    let elapsed_ms = t.elapsed().as_millis() as u64;

    let after = h
        .core
        .stats(&h.store)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .active_balls;

    let shrink = if before > 0 {
        (before - after) as f64 / before as f64
    } else {
        0.0
    };

    let out = serde_json::json!({
        "profile": profile,
        "dataset": dataset_id,
        "dim": h.dim,
        "threshold": threshold,
        "dryRun": dry_run,
        "fed": mems.len(),
        "ballsBefore": before,
        "ballsAfter": after,
        "report": {
            "scanned": report.scanned,
            "clusters": report.clusters,
            "merged": report.merged,
            "ballsRemoved": report.balls_removed,
            "maxClusterSize": report.max_cluster_size,
            "clusterSizeP90": report.cluster_size_p90,
            "clusterSizeP50": report.cluster_size_p50,
        },
        "shrinkRate": shrink,
        "elapsedMs": elapsed_ms,
    });

    paths::write_json(&run.dir.join("merge-offline.json"), &out)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Bench,
        &timer,
        serde_json::json!({
            "profile": profile,
            "dim": h.dim,
            "cache": emb.cache_path,
            "params": { "threshold": threshold, "dryRun": dry_run, "balls": balls },
        }),
        &Checks::new(),
    )?;

    println!(
        "thr={threshold}{} 灌入={before} → {after} 扫描={} 簇={} 合并={} 删除={} 收缩率={:.1}% 耗时={:.1}s",
        if dry_run { " (dry-run)" } else { "" },
        report.scanned,
        report.clusters,
        report.merged,
        report.balls_removed,
        shrink * 100.0,
        elapsed_ms as f64 / 1000.0
    );
    println!(
        "  簇大小：max={} p90={} p50={}",
        report.max_cluster_size, report.cluster_size_p90, report.cluster_size_p50
    );

    Ok(true)
}
