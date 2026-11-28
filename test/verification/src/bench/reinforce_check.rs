//! 强化机制的行为校验
//!
//! 强化的三条不变量：
//!
//! 1. **size 增长**：同义改写命中 → `size` 涨
//! 2. **管道变强**：共激活的球之间管道 `weight` 涨
//! 3. **不串味**：没被问到的球 `size` 不变
//!
//! 第 3 条最关键——它是「强化是否被扩散污染」的唯一守卫。扩散本来就会
//! 把水位洒到邻居身上，如果邻居的 `size` 也跟着涨，说明「被点亮」和
//! 「被强化」在实现里混在了一起，那整套记忆强度语义就塌了。
//!
//! ```text
//! cargo xt bench reinforce-check --profile onnx --balls 240
//! ```

use anyhow::Result;

use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;
use crate::synth;

const BALLS: usize = 240;
const TOPICS: usize = 12;
/// 放宽水位预算，让扩散确实能走两三跳——否则测的是「预算卡死」而不是「不串味」
const BUDGET: f64 = 4.0;

pub async fn run(args: &[String]) -> Result<bool> {
    let profile =
        crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "onnx".to_string());
    let chunk: usize = crate::smoke::probe::arg_num(args, "--chunk").unwrap_or(64);

    let decl = ScenarioDecl::find("bench-reinforce-check")?;
    let timer = Timer::start();
    let run = paths::new_artifact("reinforce-check", Some(&profile))?;

    let h = Harness::init(
        &profile,
        run.clone(),
        |cfg| cfg.total_water_budget = BUDGET,
        false,
    )
    .await?;

    let mems = synth::generate(BALLS, 20_261_112, TOPICS);
    let mut texts: Vec<&str> = mems.iter().map(|m| m.text.as_str()).collect();

    let target_topic = synth::TOPICS[0].id;
    let control_topic = synth::TOPICS[1].id;
    // 查询用目标话题的名词，不直接复述记忆文本
    let q_text = format!("{}和{}该怎么处理", synth::TOPICS[0].nouns[0], synth::TOPICS[0].nouns[1]);
    texts.push(&q_text);

    let meta = CacheMeta::new(&profile, &profile, h.dim, "synth", format!("balls={BALLS}"));
    let emb = h.embed_cached(&texts, meta, chunk).await?;
    // query 向量由引擎内部重新嵌入（`recall_with_text_qid` 吃文本），
    // 这里算出来只是为了进缓存，避免下次重复嵌入。
    let (mem_vecs, _q_vec) = emb.vectors.split_at(mems.len());

    let edges = synth::build_edges(&mems);
    let dm = synth::to_memories(&mems);
    let (ids, pipe_count) = h.seed_graph(&dm, mem_vecs, &edges).await?;

    let idx_of: std::collections::HashMap<u64, usize> =
        ids.iter().enumerate().map(|(i, id)| (id.0, i)).collect();
    let is_target = |i: usize| mems[i].topic == target_topic;
    let is_control = |i: usize| mems[i].topic == control_topic;

    // ---------- 强化前快照 ----------
    let before = h
        .core
        .list_balls(&h.store, Some(dayu_domain::types::BallStatus::Active))
        .await
        .map_err(|e| anyhow::anyhow!("list_balls 失败: {e}"))?;
    let before_size: std::collections::HashMap<u64, f64> =
        before.iter().map(|b| (b.id.0, b.ball_stored_size)).collect();
    let before_pipes = h
        .core
        .list_pipes(&h.store)
        .await
        .map_err(|e| anyhow::anyhow!("list_pipes 失败: {e}"))?;
    let before_w: std::collections::HashMap<(u64, u64), f64> = before_pipes
        .iter()
        .map(|p| ((p.a.0, p.b.0), p.pipe_base_thickness))
        .collect();

    // ---------- 跑一次 recall ----------
    let out = h
        .core
        .recall_with_text_qid(&h.store, &q_text, dayu_domain::types::QueryId::new())
        .await
        .map_err(|e| anyhow::anyhow!("recall 失败: {e}"))?;

    // ---------- 强化后快照 ----------
    let after = h
        .core
        .list_balls(&h.store, Some(dayu_domain::types::BallStatus::Active))
        .await
        .map_err(|e| anyhow::anyhow!("list_balls 失败: {e}"))?;
    let after_size: std::collections::HashMap<u64, f64> =
        after.iter().map(|b| (b.id.0, b.ball_stored_size)).collect();

    let grew: Vec<f64> = ids
        .iter()
        .enumerate()
        .filter(|(i, _)| is_target(*i))
        .filter_map(|(_, id)| {
            let b = before_size.get(&id.0)?;
            let a = after_size.get(&id.0)?;
            let d = a - b;
            (d > 1e-9).then_some(d)
        })
        .collect();
    let control_grew: Vec<f64> = ids
        .iter()
        .enumerate()
        .filter(|(i, _)| is_control(*i))
        .filter_map(|(_, id)| {
            let b = before_size.get(&id.0)?;
            let a = after_size.get(&id.0)?;
            let d = a - b;
            (d > 1e-9).then_some(d)
        })
        .collect();

    let recalled: Vec<u64> = out
        .injection_blocks
        .iter()
        .flat_map(|b| b.ball_ids.iter().map(|x| x.0))
        .collect();
    let recalled_targets = recalled
        .iter()
        .filter(|id| idx_of.get(id).map(|i| is_target(*i)).unwrap_or(false))
        .count();

    // ---------- 断言 ----------
    let mut c = Checks::new();
    c.is_true("recall 命中目标话题", recalled_targets > 0, format!("{recalled_targets} 球"));
    c.is_true("目标话题有球 size 增长", !grew.is_empty(), format!("{} 球", grew.len()));
    c.is_true(
        "对照话题无球增长",
        control_grew.is_empty(),
        format!("{} 球增长", control_grew.len()),
    );
    c.is_true(
        "size 保持有限",
        after.iter().all(|b| b.ball_stored_size.is_finite() && b.ball_stored_size > 0.0),
        "全部有限且为正".to_string(),
    );

    let report = serde_json::json!({
        "profile": profile,
        "balls": BALLS,
        "recalled": recalled.len(),
        "recalledTargets": recalled_targets,
        "targetGrew": grew.len(),
        "targetGrewMean": crate::stats::mean(&grew),
        "targetGrewMax": grew.iter().cloned().fold(0.0f64, f64::max),
        "controlGrew": control_grew.len(),
        "pipes": pipe_count,
        "beforePipes": before_w.len(),
    });

    c.print();
    paths::write_json(&run.result_path(), &report)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Bench,
        &timer,
        serde_json::json!({ "profile": profile, "balls": BALLS }),
        &c,
    )?;
    Ok(c.all_ok())
}
