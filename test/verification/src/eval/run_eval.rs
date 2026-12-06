//! 数据集评测：在 `test/data/datasets/*.json` 上跑完整召回链路
//!
//! 三个指标，对应三种「算不算命中」：
//!
//! | 指标 | 口径 | 用途 |
//! |:--|:--|:--|
//! | `hitRate` | 注入球里含 `expect` 指定的那条 | 最严格，场景级 |
//! | `domainHitRate` | 注入球里有任意一条同 `domain` | 宽松，规模级 |
//! | `mrr` | 期望命中在注入序列里的倒数排名 | 看排序质量 |
//!
//! `hitRate` 和 `domainHitRate` 互斥使用：数据集里 `expect` 有值就算前者，
//! 只有 `domain` 就算后者。两者都空则跳过该条查询（不静默算作失败——
//! 那会把「数据集缺字段」伪装成「引擎不行」）。
//!
//! ```text
//! cargo xt eval run --profile onnx --dataset main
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
    let limit: usize = crate::smoke::probe::arg_num(args, "--limit").unwrap_or(0);
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);

    let decl = ScenarioDecl::find("eval-run")?;
    let ds = Dataset::load(&dataset_id)?;
    let n_mem = if limit == 0 { ds.memories.len() } else { limit };
    let mems = ds.memories(n_mem)?.to_vec();

    let timer = Timer::start();
    let run = paths::new_artifact("eval", Some(&format!("{profile}-{dataset_id}")))?;
    let h = Harness::init(&profile, run.clone(), |_| {}, false).await?;

    let mem_texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();
    let q_texts: Vec<&str> = ds.queries.iter().map(|q| q.q.as_str()).collect();
    let mut all: Vec<&str> = mem_texts.clone();
    all.extend(q_texts.iter().copied());

    let meta = CacheMeta::new(
        &profile,
        &profile,
        h.dim,
        ds.id.clone(),
        ds.source_hash.clone(),
    );
    let emb = h.embed_cached(&all, meta, chunk).await?;
    let (mem_vecs, _q) = emb.vectors.split_at(mems.len());

    let edges = corpus::build_edges(&mems);
    let (ids, _pipes) = h.seed_graph(&mems, mem_vecs, &edges).await?;
    let idx_of: std::collections::HashMap<u64, usize> =
        ids.iter().enumerate().map(|(i, id)| (id.0, i)).collect();

    let mut hit = 0usize;
    let mut domain_hit = 0usize;
    let mut mrr_sum = 0.0;
    let mut counted = 0usize;
    let mut skipped = 0usize;
    let mut details = Vec::new();

    for q in &ds.queries {
        let has_expect = !q.expect.trim().is_empty();
        let has_domain = !q.domain.trim().is_empty();
        if !has_expect && !has_domain {
            skipped += 1;
            continue;
        }
        counted += 1;

        let out = h
            .core
            .recall_with_text_qid(&h.store, &q.q, dayu_domain::types::QueryId::new())
            .await
            .map_err(|e| anyhow::anyhow!("查询失败: {e}"))?;

        // 注入顺序即排序，用于 MRR
        let mut order: Vec<usize> = Vec::new();
        for blk in &out.injection_blocks {
            for bid in &blk.ball_ids {
                if let Some(i) = idx_of.get(&bid.0) {
                    order.push(*i);
                }
            }
        }

        let expect_pos = if has_expect {
            order.iter().position(|i| mems[*i].text == q.expect)
        } else {
            None
        };
        let domain_pos = if has_domain {
            order.iter().position(|i| mems[*i].domain == q.domain)
        } else {
            None
        };

        if has_expect {
            if expect_pos.is_some() {
                hit += 1;
            }
        } else if domain_pos.is_some() {
            domain_hit += 1;
        }
        // MRR 用「该条查询实际采用的那个命中口径」
        let pos = if has_expect { expect_pos } else { domain_pos };
        if let Some(p) = pos {
            mrr_sum += 1.0 / (p + 1) as f64;
        }

        details.push(serde_json::json!({
            "q": q.q,
            "mode": if has_expect { "expect" } else { "domain" },
            "rank": pos.map(|p| p + 1),
            "injected": order.len(),
        }));
    }

    let expect_count = ds.queries.iter().filter(|q| !q.expect.trim().is_empty()).count();
    let domain_count = ds
        .queries
        .iter()
        .filter(|q| q.expect.trim().is_empty() && !q.domain.trim().is_empty())
        .count();

    let report = serde_json::json!({
        "profile": profile,
        "dataset": ds.summary(),
        "memoriesUsed": n_mem,
        "dim": h.dim,
        "hitRate": if expect_count == 0 { None } else { Some(hit as f64 / expect_count as f64) },
        "domainHitRate": if domain_count == 0 { None } else {
            Some(domain_hit as f64 / domain_count as f64)
        },
        "mrr": if counted == 0 { None } else { Some(mrr_sum / counted as f64) },
        "queries": { "counted": counted, "skipped": skipped,
                     "expect": expect_count, "domain": domain_count },
        "details": details,
    });

    let mut c = Checks::new();
    c.is_true("至少评测一条查询", counted > 0, format!("{counted} 条"));
    c.is_true(
        "未跳过任何查询",
        skipped == 0,
        format!("跳过 {skipped} 条（缺 expect 与 domain）"),
    );
    // 阈值定在 0.5：这是「有没有基本可用」的底线，不是质量目标。
    // 真要做质量门禁应看 trend（bench-relevance-rate），不是单次绝对值。
    if let Some(r) = report["hitRate"].as_f64() {
        c.is_true("精确命中率 ≥ 0.5", r >= 0.5, format!("{r:.3}"));
    }
    if let Some(r) = report["domainHitRate"].as_f64() {
        c.is_true("领域命中率 ≥ 0.7", r >= 0.7, format!("{r:.3}"));
    }

    c.print();
    paths::write_json(&run.result_path(), &report)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Eval,
        &timer,
        serde_json::json!({
            "profile": profile,
            "dataset": ds.id,
            "cache": emb.cache_path,
            "memories": n_mem,
        }),
        &c,
    )?;

    Ok(c.all_ok())
}
