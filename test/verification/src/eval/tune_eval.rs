//! 评测层的参数扫描：在固定数据集上扫配置，看命中率怎么动
//!
//! 与 `bench tune` 的区别：`tune` 用合成语料扫「召回能力」，这里用真实
//! 数据集扫「命中率」。两者结论常常不一致——合成语料测的是语义分层，
//! 真实数据测的是「这条具体记忆有没有被捞出来」。参数该看后者定。
//!
//! ```text
//! cargo xt eval tune --profile onnx --dataset main --param total_water_budget --from 2 --to 10 --steps 5
//! ```

use anyhow::Result;

use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::corpus;
use crate::dataset::Dataset;
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;

pub async fn run(args: &[String]) -> Result<bool> {
    let profile =
        crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "gguf".to_string());
    let dataset_id =
        crate::smoke::probe::arg_value(args, "--dataset").unwrap_or_else(|| "main".to_string());
    let param =
        crate::smoke::probe::arg_value(args, "--param").unwrap_or_else(|| "total_water_budget".into());
    let from: f64 = crate::smoke::probe::arg_num(args, "--from").unwrap_or(2.0);
    let to: f64 = crate::smoke::probe::arg_num(args, "--to").unwrap_or(10.0);
    let steps: usize = crate::smoke::probe::arg_num(args, "--steps").unwrap_or(5);
    let limit: usize = crate::smoke::probe::arg_num(args, "--limit").unwrap_or(2000);
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);

    anyhow::ensure!(steps >= 2, "--steps 至少 2");
    anyhow::ensure!(to > from, "--to 必须大于 --from");

    let decl = ScenarioDecl::find("eval-tune")?;
    let ds = Dataset::load(&dataset_id)?;
    let mems = ds.memories(limit.min(ds.memories.len()))?.to_vec();

    let timer = Timer::start();
    let run = paths::new_artifact(
        "tune-eval",
        Some(&format!("{profile}-{dataset_id}-{param}")),
    )?;

    // 向量只算一次：参数扫描不改变嵌入，缓存键里也不含被扫的参数
    let probe = Harness::init(
        &profile,
        paths::new_artifact("tune-eval-probe", Some(&profile))?,
        |_| {},
        false,
    )
    .await?;
    let mem_texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();
    let q_texts: Vec<&str> = ds.queries.iter().map(|q| q.q.as_str()).collect();
    let mut all: Vec<&str> = mem_texts.clone();
    all.extend(q_texts.iter().copied());
    let meta = CacheMeta::new(
        &profile,
        &profile,
        probe.dim,
        ds.id.clone(),
        ds.source_hash.clone(),
    );
    let emb = probe.embed_cached(&all, meta, chunk).await?;
    let (mem_vecs, _q) = emb.vectors.split_at(mems.len());
    let edges = corpus::build_edges(&mems);

    let mut rows = Vec::new();
    for k in 0..steps {
        let v = from + (to - from) * k as f64 / (steps - 1) as f64;
        let cell = paths::new_artifact("tune-eval-cell", Some(&format!("{k:02}")))?;
        let h = Harness::init(
            &profile,
            cell,
            |cfg| apply(cfg, &param, v),
            false,
        )
        .await?;
        let (ids, _p) = h.seed_graph(&mems, mem_vecs, &edges).await?;
        let idx_of: std::collections::HashMap<u64, usize> =
            ids.iter().enumerate().map(|(i, id)| (id.0, i)).collect();

        let mut hit = 0usize;
        let mut counted = 0usize;
        for q in &ds.queries {
            let has_expect = !q.expect.trim().is_empty();
            let has_domain = !q.domain.trim().is_empty();
            if !has_expect && !has_domain {
                continue;
            }
            counted += 1;
            let out = h
                .core
                .recall_with_text_qid(&h.store, &q.q, dayu_domain::types::QueryId::new())
                .await
                .map_err(|e| anyhow::anyhow!("查询失败: {e}"))?;
            let found = out.injection_blocks.iter().any(|blk| {
                blk.ball_ids.iter().any(|bid| {
                    idx_of.get(&bid.0).is_some_and(|i| {
                        if has_expect {
                            mems[*i].text == q.expect
                        } else {
                            mems[*i].domain == q.domain
                        }
                    })
                })
            });
            if found {
                hit += 1;
            }
        }

        let rate = if counted == 0 {
            None
        } else {
            Some(hit as f64 / counted as f64)
        };
        println!(
            "{param}={v:<8.3} 命中 {hit}/{counted} = {}",
            rate.map(|r| format!("{r:.3}")).unwrap_or_else(|| "-".into())
        );
        rows.push(serde_json::json!({ "value": v, "hit": hit, "counted": counted, "hitRate": rate }));
    }

    let report = serde_json::json!({
        "profile": profile,
        "dataset": ds.id,
        "param": param,
        "memories": mems.len(),
        "rows": rows,
    });
    paths::write_json(&run.result_path(), &report)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Eval,
        &timer,
        serde_json::json!({ "profile": profile, "param": param, "steps": steps }),
        &Checks::new(),
    )?;
    Ok(true)
}

/// 与 `bench::sweep::apply_param` 同一张表，但这里只覆盖「影响召回面」的参数。
///
/// 不直接复用 sweep 的实现：sweep 扫 20 个参数（含写入侧），eval-tune 只关心
/// 召回侧。共用一张表会让 eval-tune 能设一些它根本不该碰的写入参数。
fn apply(cfg: &mut dayu_domain::Config, name: &str, v: f64) {
    match name {
        "total_water_budget" => cfg.total_water_budget = v,
        "max_flow_depth" => cfg.max_flow_depth = v as usize,
        "max_lit_ball_count" => cfg.max_lit_ball_count = v as usize,
        "start_top_n" => cfg.start_top_n = v as usize,
        "start_ball_threshold" => cfg.start_ball_threshold = v,
        "start_ball_relative_threshold" => cfg.start_ball_relative_threshold = v,
        "min_water_threshold" => cfg.min_water_threshold = v,
        "supplement_ratio" => cfg.supplement_ratio = v,
        other => eprintln!("⚠️ eval-tune 不支持参数 {other}，已忽略"),
    }
}
