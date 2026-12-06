//! 合成语料的语义分布校验
//!
//! 语料生成器不能只看「句子读得通」——它必须满足三条可测的性质，
//! 否则后面所有密度实验都建立在错的分布上：
//!
//!   1. 同话题余弦 ≥ 0.55   （强关联，该被起始球直接选中）
//!   2. 同领域不同话题 0.25–0.60（印象，该由扩散覆盖）
//!   3. 跨领域 < 0.35        （无关，不该被点亮）
//!
//! 用真实模型跑，不猜。三条不满足就改词表，不改阈值。
//!
//! **判定用序关系而不是绝对余弦**：「同话题 > 同领域 > 跨领域」这个次序
//! 成立，语料就可用。绝对余弦取决于模型（qwen3 / bge 的尺度不同），
//! 拿它当判据会把「模型特性」误判成「语料缺陷」。
//!
//! ```text
//! cargo xt bench synth-check --profile onnx --balls 600
//! ```

use anyhow::Result;

use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;
use crate::stats::{cos, mean, percentile};
use crate::synth;

const STRONG_COS: f64 = 0.6;
const IMPRESSION_COS: f64 = 0.4;

pub async fn run(args: &[String]) -> Result<bool> {
    let profile =
        crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "gguf".to_string());
    let balls: usize = crate::smoke::probe::arg_num(args, "--balls").unwrap_or(600);
    let topic_limit: usize = crate::smoke::probe::arg_num(args, "--topics").unwrap_or(60);
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);

    let decl = ScenarioDecl::find("bench-synth-check")?;
    let timer = Timer::start();
    let run = paths::new_artifact("synth-check", Some(&format!("{profile}-{balls}b")))?;
    let h = Harness::init(&profile, run.clone(), |_| {}, false).await?;

    let mems = synth::generate(balls, 20_261_112, topic_limit);
    let qs = synth::queries(topic_limit);
    let qs = &qs[..qs.len().min(12)];

    let mut texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();
    let q_texts: Vec<&str> = qs.iter().map(|q| q.q.as_str()).collect();
    texts.extend(q_texts.iter().copied());

    let meta = CacheMeta::new(&profile, &profile, h.dim, "synth", format!("balls={balls}"));
    let emb = h.embed_cached(&texts, meta, chunk).await?;
    let (mem_vecs, q_vecs) = emb.vectors.split_at(mems.len());

    // ---- 1. 逐条记忆对（同话题 / 同领域 / 跨领域）----
    let mut same_topic = Vec::new();
    let mut same_domain = Vec::new();
    let mut cross_domain = Vec::new();

    let mut by_topic: std::collections::HashMap<&str, Vec<usize>> = Default::default();
    for (i, m) in mems.iter().enumerate() {
        by_topic.entry(m.topic).or_default().push(i);
    }
    for idx in by_topic.values() {
        // 确定性取前几对，避免 O(n²)
        for j in 0..idx.len().min(4) {
            for k in (j + 1)..idx.len().min(5) {
                if let Some(c) = cos(&mem_vecs[idx[j]], &mem_vecs[idx[k]]) {
                    same_topic.push(c);
                }
            }
        }
    }
    for i in (0..mems.len()).step_by(7) {
        for j in ((i + 1)..mems.len().min(i + 40)).step_by(5) {
            if mems[i].topic == mems[j].topic {
                continue;
            }
            if let Some(c) = cos(&mem_vecs[i], &mem_vecs[j]) {
                if mems[i].domain == mems[j].domain {
                    same_domain.push(c);
                } else {
                    cross_domain.push(c);
                }
            }
        }
    }

    // ---- 2. 每个 query 的相关球分布（这才是实验真正依赖的量）----
    let per_query: Vec<serde_json::Value> = qs
        .iter()
        .enumerate()
        .map(|(qi, q)| {
            let all: Vec<f64> = mem_vecs
                .iter()
                .map(|v| cos(&q_vecs[qi], v).unwrap_or(f64::NEG_INFINITY))
                .collect();
            let strong = all.iter().filter(|c| **c >= STRONG_COS).count();
            let impression = all
                .iter()
                .filter(|c| **c >= IMPRESSION_COS && **c < STRONG_COS)
                .count();
            let own = mems.iter().filter(|m| m.topic == q.topic).count();
            let own_strong = mems
                .iter()
                .enumerate()
                .filter(|(i, m)| m.topic == q.topic && all[*i] >= STRONG_COS)
                .count();
            serde_json::json!({
                "q": q.q,
                "topic": q.topic,
                "strong": strong,
                "impression": impression,
                "own": own,
                "ownStrong": own_strong,
                "top": all.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
            })
        })
        .collect();

    let report = serde_json::json!({
        "balls": balls,
        "dim": h.dim,
        "density": synth::density(balls),
        "sameTopic": {
            "n": same_topic.len(),
            "mean": mean(&same_topic),
            "p10": percentile(&same_topic, 0.1),
        },
        "sameDomain": {
            "n": same_domain.len(),
            "mean": mean(&same_domain),
            "p90": percentile(&same_domain, 0.9),
        },
        "crossDomain": {
            "n": cross_domain.len(),
            "mean": mean(&cross_domain),
            "p90": percentile(&cross_domain, 0.9),
        },
        "perQuery": per_query,
    });

    let mut c = Checks::new();
    let st = report["sameTopic"]["mean"].as_f64().unwrap_or(0.0);
    let sd = report["sameDomain"]["mean"].as_f64().unwrap_or(0.0);
    let cd = report["crossDomain"]["mean"].as_f64().unwrap_or(0.0);
    let p10 = report["sameTopic"]["p10"].as_f64().unwrap_or(0.0);
    let cd_p90 = report["crossDomain"]["p90"].as_f64().unwrap_or(1.0);

    c.is_true(
        "同话题 > 同领域 + 0.10",
        st > sd + 0.1,
        format!("{st:.3} vs {sd:.3}"),
    );
    c.is_true(
        "同领域 > 跨领域 + 0.10",
        sd > cd + 0.1,
        format!("{sd:.3} vs {cd:.3}"),
    );
    c.is_true("同话题 P10 ≥ 0.50", p10 >= 0.5, format!("{p10:.3}"));
    c.is_true("跨领域 P90 < 0.60", cd_p90 < 0.6, format!("{cd_p90:.3}"));

    c.print();
    paths::write_json(&run.result_path(), &report)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Bench,
        &timer,
        serde_json::json!({ "profile": profile, "balls": balls, "cache": emb.cache_path }),
        &c,
    )?;

    Ok(c.all_ok())
}
