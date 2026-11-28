//! LoCoMo 起始球 vs 端到端 归因评测（`docs/33` §16 的 P0）
//!
//! ```powershell
//! pwsh -NoProfile -File build.ps1 locomo-starts
//! ```
//!
//! # 为什么需要这个
//!
//! LoCoMo 的端到端 R@1 只有 26.5%，但这个数字混了两件事：
//!
//! | 阶段 | 代码 | 失败意味着 |
//! |:--|:--|:--|
//! | ① 起始球选择 | `probe_starts` | 嵌入 / 重排 / 阈值 |
//! | ② 关联球扩散 | `flow` 沿管道 | 管道权重 / 扩散深度 / 图密度 |
//!
//! 两者的优化手段完全不同。只看端到端，无法判断该改哪一边。
//!
//! 本 example 对每题同时跑两条路径，输出四格交叉表：
//!
//! | `start_hit` | `final_hit` | 含义 | 该改哪 |
//! |:--|:--|:--|:--|
//! | ✅ | ✅ | 全对 | — |
//! | ✅ | ❌ | **起始球对了，扩散没找到** | ② |
//! | ❌ | ✅ | 起始球错了，扩散碰巧救回来 | ①（被扩散掩盖） |
//! | ❌ | ❌ | 起始球就错了 | ① |
//!
//! # 数据
//!
//! `D:\code_space\other\locomo\data\locomo10.json`（10 个样本 × 199 题）。
//! 每个 turn 有 `dia_id`（`D1:3`），qa 的 `evidence` 就是这个格式。

use dayu_core::DayuCore;
use dayu_domain::traits::{EmbeddingBackend, StorageBackend};
use dayu_domain::types::*;
use dayu_embedding::{GgufConfig, GgufEmbeddingBackend};
use dayu_storage::TriviumStorage;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const DEFAULT_DATA: &str = r"D:\code_space\other\locomo\data\locomo10.json";
const DEFAULT_MODEL: &str = r"E:\data\.lmstudio\gpustack\bge-m3-GGUF\bge-m3-FP16.gguf";

fn base_config() -> Config {
    let mut c = Config::default();
    c.embedding_dim = Some(1024);
    c.start_ball_threshold = 0.0;
    c.start_ball_relative_threshold = 0.0;
    c.start_top_n = std::env::var("DAYU_TOP_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    // 与 `run-eval.cjs` 的 LoCoMo 配置对齐：相邻回合连管道
    c.create.new_pipe_top_k = 2;
    c.create.size_init_min = 1.0;
    c.merge.write_enabled = false;
    c
}

/// 一个 turn
struct Turn {
    dia_id: String,
    text: String,
    session: String,
}

/// 一道题
struct Qa {
    question: String,
    evidence: Vec<String>,
    category: i64,
}

/// 四格统计
#[derive(Default)]
struct Grid {
    both_hit: usize,
    start_only: usize,
    final_only: usize,
    both_miss: usize,
    /// 起始球排名分布（命中时）
    start_rank_sum: f64,
    start_rank_n: usize,
}

impl Grid {
    fn total(&self) -> usize {
        self.both_hit + self.start_only + self.final_only + self.both_miss
    }

    fn report(&self, label: &str) {
        let n = self.total();
        if n == 0 {
            println!("{label}: 无样本");
            return;
        }
        let pct = |x: usize| x as f64 / n as f64 * 100.0;
        let start_hit = self.both_hit + self.start_only;
        let final_hit = self.both_hit + self.final_only;
        println!(
            "{label:<10} n={n:<5} start_hit={:>6.2}%  final_hit={:>6.2}%  \
             两中都中={:>6.2}%  只中起始={:>6.2}%  只中最终={:>6.2}%  都不中={:>6.2}%",
            pct(start_hit),
            pct(final_hit),
            pct(self.both_hit),
            pct(self.start_only),
            pct(self.final_only),
            pct(self.both_miss),
        );
        if self.start_rank_n > 0 {
            println!(
                "{:<10} 起始球命中时的平均排名 = {:.2}",
                "",
                self.start_rank_sum / self.start_rank_n as f64
            );
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data_path = std::env::var("DAYU_LOCOMO").unwrap_or_else(|_| DEFAULT_DATA.into());
    let model = std::env::var("DAYU_GGUF_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.into());
    let sample_limit: usize = std::env::var("DAYU_LOCOMO_SAMPLES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    // 每题要 3 次嵌入（query + probe_starts 内部可能重算）+ 一次完整 recall，
    // 199 题在 CPU 上要几分钟。默认只跑 50 题，够看趋势。
    let qa_limit: usize = std::env::var("DAYU_LOCOMO_QA_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(50);

    eprintln!("[load] {model}");
    let dense: Arc<dyn EmbeddingBackend> = Arc::new(GgufEmbeddingBackend::new(GgufConfig {
        model_path: PathBuf::from(&model),
        colbert_dir: None,
        ..Default::default()
    })?);
    eprintln!("[dim] {}", dense.dimension());

    let raw = std::fs::read_to_string(&data_path)?;
    let samples: Vec<serde_json::Value> = serde_json::from_str(&raw)?;
    eprintln!("[data] {} 个样本", samples.len());

    let mut overall = Grid::default();
    let mut by_cat: HashMap<i64, Grid> = HashMap::new();

    for (si, sample) in samples.iter().take(sample_limit).enumerate() {
        let sid = sample["sample_id"]
            .as_str()
            .unwrap_or("?")
            .to_string();
        eprintln!("\n=== 样本 {si} ({sid}) ===");

        // 1. 收集所有 turn
        let turns = collect_turns(sample);
        eprintln!("[turns] {}", turns.len());

        // 2. 建库
        let tmp = std::env::temp_dir().join(format!("dayu_locomo_{}_{}", std::process::id(), si));
        let _ = std::fs::remove_dir_all(&tmp);
        let store = TriviumStorage::with_dim(&tmp.to_string_lossy(), 1024)?;
        let core = DayuCore::new(Arc::new(base_config()), Arc::clone(&dense))?;

        // ball_id -> dia_id
        let mut id2dia: HashMap<BallId, String> = HashMap::new();
        // dia_id -> ball_id（evidence 可能命中多条）
        let mut dia2id: HashMap<String, BallId> = HashMap::new();
        // session -> 该 session 的全部球（mceval 的召回是 session 粒度）
        let mut sess2ids: HashMap<String, Vec<BallId>> = HashMap::new();

        for (i, t) in turns.iter().enumerate() {
            let emb = dense.embed(&t.text).await?;
            let id = core
                .create_ball_with_source(&store, &t.text, &emb, TurnId(format!("turn-{i}")))
                .await?;
            id2dia.insert(id, t.dia_id.clone());
            dia2id.insert(t.dia_id.clone(), id);
            sess2ids.entry(t.session.clone()).or_default().push(id);
            // 相邻回合连管道：模拟 `run-eval.cjs` 的 link_weight
            if i > 0
                && let Some(prev) = turns
                    .get(i - 1)
                    .and_then(|p| dia2id.get(&p.dia_id))
            {
                let _ = core.link_balls(&store, *prev, id, 0.8).await;
            }
        }
        eprintln!("[seed] {} 球", id2dia.len());

        // 3. 逐题评测
        let mut qas = collect_qas(sample);
        qas.truncate(qa_limit);
        eprintln!("[qa] {} 题（上限 {qa_limit}）", qas.len());
        for qa in &qas {
            // mceval 的 LoCoMo 召回是 **session 粒度**：只要召回了正确 session 的
            // 任意 turn 就算命中（结果 JSON 里是 `evidence_sessions` vs
            // `retrieved_sessions`）。turn 粒度的余弦天然很低——LoCoMo 的答案
            // 往往要跨多轮组合，单轮文本与问题的余弦只有 0.2–0.6。
            //
            // 所以这里也按 session 粒度算 `wants`；turn 级只做诊断打印。
            let want_turns: Vec<BallId> = qa
                .evidence
                .iter()
                .filter_map(|d| dia2id.get(d).copied())
                .collect();
            let want_sessions: Vec<String> = qa
                .evidence
                .iter()
                .filter_map(|d| d.split(':').next().map(|n| format!("session_{}", n.trim_start_matches('D'))))
                .collect();
            let wants: Vec<BallId> = want_sessions
                .iter()
                .filter_map(|s| sess2ids.get(s))
                .flatten()
                .copied()
                .collect();
            if wants.is_empty() {
                eprintln!("  [skip] evidence={:?} 无对应球", qa.evidence);
                continue;
            }
            if std::env::var("DAYU_LOCOMO_VERBOSE").is_ok() {
                eprintln!("  [want] {:?} -> {:?}", qa.evidence, wants.iter().map(|b| b.0).collect::<Vec<_>>());
            }

            // 诊断：正确球在纯余弦里的排名（排除 probe_starts 的候选池/去重干扰）
            if std::env::var("DAYU_LOCOMO_VERBOSE").is_ok() {
                let emb_dbg = dense.embed(&qa.question).await?;
                let hits = store.search_by_embedding(&emb_dbg, 500).await?;
                let cos_rank = hits.iter().position(|(id, _)| wants.contains(id));
                let cos_top = hits.first().map(|(_, c)| *c).unwrap_or(0.0);
                let want_cos = hits
                    .iter()
                    .find(|(id, _)| wants.contains(id))
                    .map(|(_, c)| *c)
                    .unwrap_or(f32::NAN);
                let turn_rank = hits.iter().position(|(id, _)| want_turns.contains(id));
                eprintln!(
                    "    cos_rank(session)={:?} turn_rank={:?} top1={:.3} want={:.3}",
                    cos_rank, turn_rank, cos_top, want_cos
                );
            }

            // ① 起始球（`probe_starts` 内部自己嵌入，不吃外部向量）
            let starts = core
                .probe_starts(&store, &qa.question)
                .await
                .unwrap_or_default();
            let start_ids: Vec<BallId> = starts.iter().map(|(id, _)| *id).collect();
            let start_rank = start_ids
                .iter()
                .position(|id| wants.contains(id));
            let start_hit = start_rank.is_some();

            // ② 端到端（需要外部向量）
            let emb = dense.embed(&qa.question).await?;
            let output = core
                .recall_with_qid(&store, &emb, QueryId::new(), Some(&qa.question))
                .await
                .ok();
            let final_hit = output
                .as_ref()
                .map(|o| {
                    o.injection_blocks
                        .iter()
                        .any(|b| b.ball_ids.iter().any(|id| wants.contains(id)))
                })
                .unwrap_or(false);

            if std::env::var("DAYU_LOCOMO_VERBOSE").is_ok() {
                eprintln!(
                    "  [{}] start={} final={} rank={:?} q={}",
                    qa.category, start_hit, final_hit, start_rank,
                    &qa.question.chars().take(24).collect::<String>()
                );
            }
            let g = by_cat.entry(qa.category).or_default();
            for grid in [&mut overall, g] {
                match (start_hit, final_hit) {
                    (true, true) => grid.both_hit += 1,
                    (true, false) => grid.start_only += 1,
                    (false, true) => grid.final_only += 1,
                    (false, false) => grid.both_miss += 1,
                }
                if let Some(r) = start_rank {
                    grid.start_rank_sum += r as f64 + 1.0;
                    grid.start_rank_n += 1;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    println!("\n===== 起始球 vs 端到端（start_top_n={}）=====", base_config().start_top_n);
    overall.report("总体");
    println!();
    let mut cats: Vec<_> = by_cat.iter().collect();
    cats.sort_by_key(|(k, _)| **k);
    for (cat, g) in cats {
        g.report(&format!("category_{cat}"));
    }
    println!(
        "\n读法：\n\
         - 「只中起始」高 → 起始球选对了但扩散没找到，该改 ② 管道权重 / 扩散深度\n\
         - 「只中最终」高 → 起始球错了但扩散救回来，① 的问题被掩盖\n\
         - 「都不中」高 → 起始球就错了，该改 ① 嵌入 / 重排"
    );
    Ok(())
}

fn collect_turns(sample: &serde_json::Value) -> Vec<Turn> {
    let mut out = Vec::new();
    let conv = &sample["conversation"];
    let Some(obj) = conv.as_object() else {
        return out;
    };
    // session_N 键按数字排序，保证时间顺序
    let mut keys: Vec<(&String, i64)> = obj
        .keys()
        .filter_map(|k| k.strip_prefix("session_").and_then(|n| n.parse::<i64>().ok()).map(|n| (k, n)))
        .collect();
    keys.sort_by_key(|(_, n)| *n);
    for (key, _) in keys {
        let Some(arr) = obj[key].as_array() else { continue };
        for t in arr {
            let dia = t["dia_id"].as_str().unwrap_or_default();
            let text = t["text"].as_str().unwrap_or_default();
            if dia.is_empty() || text.is_empty() {
                continue;
            }
            out.push(Turn {
                dia_id: dia.to_string(),
                text: text.to_string(),
                session: key.clone(),
            });
        }
    }
    out
}

fn collect_qas(sample: &serde_json::Value) -> Vec<Qa> {
    let mut out = Vec::new();
    let Some(arr) = sample["qa"].as_array() else {
        return out;
    };
    for q in arr {
        let Some(question) = q["question"].as_str() else { continue };
        let evidence: Vec<String> = q["evidence"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        // adversarial 类没有 evidence，跳过
        if evidence.is_empty() {
            continue;
        }
        out.push(Qa {
            question: question.to_string(),
            evidence,
            category: q["category"].as_i64().unwrap_or(0),
        });
    }
    out
}
