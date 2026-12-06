//! 端到端：语料 → 写入（含判别）→ 召回 → 校验
//!
//! ```powershell
//! ./build.ps1 corpus-eval
//! ```
//!
//! # 这个工具回答什么问题
//!
//! `docs/39` 生成的语料每条都带一个 `probe`：在 `at_turn` 时刻用 `query` 提问，
//! 期望召回（或明确期望不召回）某些 `evidence`。本工具把这条语料**真的灌进
//! 大禹**，然后**真的问一次**，看注入块里有没有那段证据。
//!
//! 与 `maxsim_eval` 的区别：那个用手写陷阱对，只看起始球排序；这个用生成语料，
//! 走完整链路（判别 → 建球/并球 → 流动 → 结算 → 注入块）。
//!
//! # 三档写入策略
//!
//! | `DAYU_JUDGE` | 写入路径 |
//! |:--|:--|
//! | `off`（默认） | 直接 `create_ball`，不判别 |
//! | `rule` | `judge_turn` → `Attach` 则 `absorb_into`，否则新建 |
//! | `decision_model` | 同上，但判别器换成 Jev-Style |
//!
//! # 匹配判据
//!
//! 证据是 `turns[source_turn].content` 的子串，但注入块是**切分后的片段**，
//! 所以不能要求整段相等。判据是：块文本与证据存在长度 ≥ 12 字符的公共子串
//! （证据短于 12 字符时取其全长）。对切分边界鲁棒，又不会因为几个常见字就误判。

use dayu_core::DayuCore;
use dayu_domain::traits::{EmbeddingBackend, JudgeBackend, MultiVectorBackend, StorageBackend};
use dayu_domain::types::*;
use dayu_embedding::{GgufConfig, GgufEmbeddingBackend, GgufMultiVectorBackend};
use dayu_lexical::LexicalStore;
use dayu_storage::TriviumStorage;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

// ============================================================
// 语料 schema（只反序列化本工具用到的字段）
// ============================================================

#[derive(Debug, Deserialize)]
struct CorpusFile {
    corpus_id: String,
    test_group: String,
    turns: Vec<TurnFile>,
    probe: ProbeFile,
    #[serde(default)]
    expected_chunks: Vec<ChunkExpectation>,
}

#[derive(Debug, Deserialize)]
struct ChunkExpectation {
    source_turn: usize,
    should_split_into: usize,
}

#[derive(Debug, Deserialize)]
struct TurnFile {
    content: String,
}

#[derive(Debug, Deserialize)]
struct ProbeFile {
    at_turn: usize,
    query: String,
    #[serde(default)]
    expected_recall: Vec<Expectation>,
    #[serde(default)]
    expected_not_recall: Vec<Expectation>,
}

#[derive(Debug, Deserialize)]
struct Expectation {
    evidence: String,
    #[serde(default)]
    reason: String,
}

// ============================================================
// 匹配
// ============================================================

/// 块文本与证据是否有长度 ≥ `min_len` 的公共子串。
///
/// 用 `chars` 而不是字节：中文一个字 3 字节，按字节切会切出半个字。
fn overlaps(block: &str, evidence: &str, min_len: usize) -> bool {
    if contains_window(block, evidence, min_len) {
        return true;
    }
    // 证据里可能带换行/空格（日志行、代码行），而块文本是切分器用空格重接的。
    // 两边都去掉空白再比一次——否则 `ERROR order-` 永远匹配不到 `ERROR\norder-`。
    let be: String = block
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let ee: String = evidence
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    contains_window(&be, &ee, min_len)
}

fn contains_window(block: &str, evidence: &str, min_len: usize) -> bool {
    let ev: Vec<char> = evidence.chars().collect();
    if ev.is_empty() {
        return false;
    }
    let need = ev.len().min(min_len);
    let bt: Vec<char> = block.chars().collect();
    if bt.len() < need {
        return false;
    }
    if ev.len() <= need {
        return block.contains(evidence);
    }
    ev.windows(need).any(|w| {
        let s: String = w.iter().collect();
        block.contains(&s)
    })
}

fn any_block_matches(blocks: &[InjectionBlock], evidence: &str) -> bool {
    blocks
        .iter()
        .any(|b| overlaps(&b.text, evidence, MIN_OVERLAP_CHARS) || overlaps(&b.rendered, evidence, MIN_OVERLAP_CHARS))
}

const MIN_OVERLAP_CHARS: usize = 12;

// ============================================================
// 评测配置
// ============================================================

struct EvalConfig {
    dense: Arc<dyn EmbeddingBackend>,
    mv: Arc<dyn MultiVectorBackend>,
    judge: Option<Arc<dyn JudgeBackend>>,
    base: Config,
}

/// 建一个内存词面索引。
///
/// `LexicalStore` 是落库实现，没有纯内存构造——`open_tempdir()` 把库文件
/// 放在临时目录，进程退出时随 `TempDir` 一起删。这里 `leak` 掉 `TempDir`：
/// example 是单次进程，不需要回收。
fn lexical_store() -> LexicalStore {
    let (store, dir) = LexicalStore::open_tempdir().expect("建临时词面索引失败");
    std::mem::forget(dir);
    store
}

fn base_config(judge_on: bool) -> Config {    let mut c = Config::default();
    c.embedding_dim = Some(1024);
    // 评测要看到「召回失败」而不是「阈值挡掉了所有候选」，
    // 所以起始球阈值放到 0，让流动与结算自己筛。
    c.start_ball_threshold = 0.0;
    c.start_ball_relative_threshold = 0.0;
    c.start_top_n = 5;
    c.create.new_pipe_top_k = 3;
    c.create.size_init_min = 1.0;
    // 关闭余弦兜底合并：本工具要测的是「判别器决定并哪」，不是「余弦高就并」
    c.merge.write_enabled = false;
    c.multivec.enabled = true;
    // 评测要看「召回」，不是看「内容列表淘汰」——淘汰会让证据沉进冷存储，
    // 那是另一个机制（`docs/01` 条目 2.11），不该混进召回率里。
    // 需要观察淘汰行为时用 `DAYU_CONTENT_MAX=5` 显式设小。
    c.create.content_list_max = std::env::var("DAYU_CONTENT_MAX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    c.lexical.enabled = true;
    if judge_on {
        c.judge_candidate_top_k = 8;
    }
    c
}

// ============================================================
// 单条语料
// ============================================================

struct CorpusOutcome {
    corpus_id: String,
    group: String,
    hit: usize,
    total: usize,
    false_positive: usize,
    blocks: usize,
    attach: usize,
    create: usize,
    discard: usize,
    /// 分块期望与实际段数不符的轮次数（T1 组才有意义）
    chunk_mismatch: usize,
    error: Option<String>,
}

async fn run_corpus(
    cfg: &EvalConfig,
    judge_mode: &str,
    file: &Path,
) -> CorpusOutcome {
    let mut out = CorpusOutcome {
        corpus_id: file
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
        group: "?".into(),
        hit: 0,
        total: 0,
        false_positive: 0,
        blocks: 0,
        attach: 0,
        create: 0,
        discard: 0,
        chunk_mismatch: 0,
        error: None,
    };

    let raw = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) => {
            out.error = Some(format!("读文件失败：{e}"));
            return out;
        }
    };
    let corpus: CorpusFile = match serde_json::from_str(&raw) {
        Ok(c) => c,
        Err(e) => {
            out.error = Some(format!("解析失败：{e}"));
            return out;
        }
    };
    out.corpus_id = corpus.corpus_id.clone();
    out.group = corpus.test_group.clone();
    out.total = corpus.probe.expected_recall.len();

    // 每条语料一套独立库：语料之间不该互相污染
    let tmp = std::env::temp_dir().join(format!(
        "dayu_corpus_{}_{}",
        std::process::id(),
        sanitize(&corpus.corpus_id)
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let store = match TriviumStorage::with_dim(&tmp.to_string_lossy(), 1024) {
        Ok(s) => s,
        Err(e) => {
            out.error = Some(format!("建库失败：{e}"));
            return out;
        }
    };

    let mut core = match DayuCore::new(Arc::new(cfg.base.clone()), Arc::clone(&cfg.dense)) {
        Ok(c) => c,
        Err(e) => {
            out.error = Some(format!("建 Core 失败：{e}"));
            return out;
        }
    };
    core = core
        .with_multivec(Arc::clone(&cfg.mv))
        .with_lexical(Arc::new(RwLock::new(lexical_store())));
    if let Some(j) = &cfg.judge {
        core = core.with_judge_backend(Arc::clone(j));
    }

    // ---- 写入：只灌 probe 之前的 turn ----
    //
    // 每个 turn 先切分再建球——这是生产路径（`dayu-mem-serve::archive` 就是这么做的）。
    // 不切分的话 T1（一轮多语义单元）必然漏：整段成一个球，无关内容跟着一起被注入，
    // 误召回会假性偏高。
    let visible = corpus
        .probe
        .at_turn
        .min(corpus.turns.len());
    let mut recent: Vec<String> = Vec::new();
    for (turn_idx, turn) in corpus.turns.iter().take(visible).enumerate() {
        let outcome = match dayu_chunk::chunk_text(
            &turn.content,
            cfg.dense.as_ref(),
            &dayu_chunk::ChunkConfig::default(),
            &dayu_chunk::TierConfig::default(),
            "turn",
        )
        .await
        {
            Ok(o) => o,
            Err(e) => {
                out.error = Some(format!("切分失败：{e}"));
                return out;
            }
        };
        let n_segments = outcome.segments.len();
        for exp in corpus
            .expected_chunks
            .iter()
            .filter(|e| e.source_turn == turn_idx)
        {
            if exp.should_split_into != n_segments {
                out.chunk_mismatch += 1;
                if std::env::var("DAYU_VERBOSE").is_ok() {
                    eprintln!(
                        "  [chunk] {} turn {} 期望 {} 段，实际 {} 段",
                        corpus.corpus_id, turn_idx, exp.should_split_into, n_segments
                    );
                }
            }
        }

        // 碎片档不建球（与生产路径一致：`Skipped::Fragment` 直接丢）
        if outcome.skipped.is_some() {
            out.discard += 1;
            continue;
        }

        for seg in &outcome.segments {
            let emb = seg.embedding.clone();
            let mut absorbed = false;
            if judge_mode != "off" && !recent.is_empty() {
                match judge_and_write(&core, &store, &seg.text, &emb, &recent).await {
                    Ok(Wrote::Attached) => {
                        out.attach += 1;
                        absorbed = true;
                    }
                    Ok(Wrote::Created) => out.create += 1,
                    Ok(Wrote::Discarded) => out.discard += 1,
                    Err(e) => {
                        out.error = Some(format!("判别失败：{e}"));
                        return out;
                    }
                }
            }
            if !absorbed {
                if judge_mode == "off" || recent.is_empty() {
                    out.create += 1;
                }
                if let Err(e) = core
                    .create_ball(&store, &seg.text, &emb)
                    .await
                {
                    out.error = Some(format!("建球失败：{e}"));
                    return out;
                }
            }
        }

        recent.push(turn.content.clone());
        if recent.len() > 4 {
            recent.remove(0);
        }
    }

    // ---- 召回 ----
    let blocks = match core
        .recall_with_text(&store, &corpus.probe.query)
        .await
    {
        Ok(b) => b,
        Err(e) => {
            out.error = Some(format!("召回失败：{e}"));
            return out;
        }
    };
    out.blocks = blocks.len();

    for exp in &corpus.probe.expected_recall {
        if any_block_matches(&blocks, &exp.evidence) {
            out.hit += 1;
        } else if std::env::var("DAYU_VERBOSE").is_ok() {
            eprintln!(
                "  [miss] {} 期望「{}」（{}）",
                corpus.corpus_id,
                truncate(&exp.evidence, 40),
                exp.reason
            );
        }
    }
    for exp in &corpus.probe.expected_not_recall {
        if any_block_matches(&blocks, &exp.evidence) {
            out.false_positive += 1;
            if std::env::var("DAYU_VERBOSE").is_ok() {
                let culprit = blocks
                    .iter()
                    .find(|b| {
                        overlaps(&b.text, &exp.evidence, MIN_OVERLAP_CHARS)
                            || overlaps(&b.rendered, &exp.evidence, MIN_OVERLAP_CHARS)
                    })
                    .map(|b| truncate(&b.text, 50))
                    .unwrap_or_default();
                eprintln!(
                    "  [fp] {} 不该召回「{}」（{}）← 命中块：{}",
                    corpus.corpus_id,
                    truncate(&exp.evidence, 30),
                    exp.reason,
                    culprit
                );
            }
        }
    }

    let _ = std::fs::remove_dir_all(&tmp);
    out
}

enum Wrote {
    Attached,
    Created,
    Discarded,
}

/// 判别 → 并球 或 新建
async fn judge_and_write(
    core: &DayuCore,
    store: &TriviumStorage,
    content: &str,
    emb: &[f32],
    recent: &[String],
) -> Result<Wrote, String> {
    let k = core
        .config()
        .judge_candidate_top_k
        .max(1);
    let hits: Vec<(BallId, f32)> = store
        .search_by_embedding(emb, k)
        .await
        .map_err(|e| e.to_string())?;

    let mut archetypes = Vec::with_capacity(hits.len());
    let mut summaries = Vec::with_capacity(hits.len());
    for (id, sim) in hits {
        archetypes.push((id, sim));
        // 摘要取球的第一条内容：判别器要「读成文本」再比较，
        // 而球的 embedding 无法反解成文字。
        if let Ok(Some(ball)) = core.get_ball(store, id).await
            && let Some(first) = ball.content_list.first()
        {
            summaries.push((id, first.text.clone()));
        }
    }

    let input = JudgeInput {
        candidate_text: content.to_string(),
        candidate_embedding: emb.to_vec(),
        recent_window: recent.to_vec(),
        candidate_archetypes: archetypes,
        candidate_summaries: summaries,
    };

    match core
        .judge_turn(&input)
        .await
        .map_err(|e| e.to_string())?
    {
        JudgeResult::Attach { ball_id, .. } => {
            let absorbed = core
                .absorb_into(store, ball_id, content, emb)
                .await
                .map_err(|e| e.to_string())?;
            if absorbed {
                Ok(Wrote::Attached)
            } else {
                // 目标球已不是 Active（被合并/归档）——退回新建
                core.create_ball(store, content, emb)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(Wrote::Created)
            }
        }
        JudgeResult::Create { .. } => {
            core.create_ball(store, content, emb)
                .await
                .map_err(|e| e.to_string())?;
            Ok(Wrote::Created)
        }
        JudgeResult::Discard { .. } => {
            // 评测不能真丢：丢了后面的召回必然失败，测的就不是召回而是闸门。
            // 这里记账后照建，让 `discard` 计数成为可见指标。
            core.create_ball(store, content, emb)
                .await
                .map_err(|e| e.to_string())?;
            Ok(Wrote::Discarded)
        }
    }
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

fn truncate(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        s.to_string()
    } else {
        format!("{}…", chars[..n].iter().collect::<String>())
    }
}

// ============================================================
// 入口
// ============================================================

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = std::env::var("DAYU_GGUF_MODEL")
        .unwrap_or_else(|_| r"E:\data\.lmstudio\gpustack\bge-m3-GGUF\bge-m3-FP16.gguf".into());
    let colbert = std::env::var("DAYU_COLBERT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("test/data/weights"));
    let judge_mode = std::env::var("DAYU_JUDGE").unwrap_or_else(|_| "off".into());
    let corpus_dir = std::env::var("DAYU_CORPUS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("test/corpus/l1"));
    let mv_max_tokens = std::env::var("DAYU_MV_MAX_TOKENS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(32);

    eprintln!("[load] {model}");
    let dense: Arc<dyn EmbeddingBackend> = Arc::new(GgufEmbeddingBackend::new(GgufConfig {
        model_path: PathBuf::from(&model),
        colbert_dir: None,
        ..Default::default()
    })?);
    let mv: Arc<dyn MultiVectorBackend> = Arc::new(GgufMultiVectorBackend::new(GgufConfig {
        model_path: PathBuf::from(&model),
        colbert_dir: Some(colbert),
        max_tokens: mv_max_tokens,
        ..Default::default()
    })?);
    eprintln!(
        "[dim] dense={} token={} max_tokens={mv_max_tokens}",
        dense.dimension(),
        mv.token_dim()
    );

    let judge: Option<Arc<dyn JudgeBackend>> = match judge_mode.as_str() {
        "off" => None,
        "rule" => Some(Arc::new(dayu_judge::RuleJudgeBackend::new())),
        "decision_model" => {
            #[cfg(feature = "judge-decision")]
            {
                let mut dc = Config::default().decision_model;
                dc.model_path = PathBuf::from(
                    std::env::var("DAYU_DECISION_MODEL").unwrap_or_else(|_| {
                        r"E:\dev_data\huggingface_models\chaoliangUNSW\Jev-Style-0.8B-Decision-v3-GGUF\Jev-Style-0.8B-Decision-v3-Q4_K_M.gguf".into()
                    }),
                );
                dc.enabled = true;
                Some(Arc::new(dayu_judge::DecisionModelBackend::from_config(&dc)?))
            }
            #[cfg(not(feature = "judge-decision"))]
            {
                return Err("DAYU_JUDGE=decision_model 需要 `judge-decision` feature".into());
            }
        }
        other => return Err(format!("未知 DAYU_JUDGE={other}，可选 off / rule / decision_model").into()),
    };
    eprintln!("[judge] {judge_mode}");

    let mut files: Vec<PathBuf> = std::fs::read_dir(&corpus_dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(format!("{} 下没有 json 语料", corpus_dir.display()).into());
    }
    eprintln!("[corpus] {} 条（{}）", files.len(), corpus_dir.display());

    let cfg = EvalConfig {
        dense,
        mv,
        judge,
        base: base_config(judge_mode != "off"),
    };

    let mut outcomes = Vec::with_capacity(files.len());
    for f in &files {
        let o = run_corpus(&cfg, &judge_mode, f).await;
        if let Some(e) = &o.error {
            eprintln!("  [error] {}：{e}", o.corpus_id);
        }
        outcomes.push(o);
    }

    // ---- 汇总 ----
    println!();
    println!(
        "{:<14} {:>4} {:>7} {:>7} {:>6} {:>6} {:>6} {:>6} {:>6}",
        "语料", "组", "命中", "误召回", "块数", "并球", "新建", "丢弃", "块不符"
    );
    println!("{}", "-".repeat(80));
    for o in &outcomes {
        println!(
            "{:<14} {:>4} {:>4}/{:<2} {:>7} {:>6} {:>6} {:>6} {:>6} {:>6}",
            o.corpus_id, o.group, o.hit, o.total, o.false_positive, o.blocks, o.attach, o.create,
            o.discard, o.chunk_mismatch
        );
    }

    let mut by_group: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    for o in &outcomes {
        let e = by_group.entry(o.group.clone()).or_default();
        e.0 += o.hit;
        e.1 += o.total;
        e.2 += o.false_positive;
    }
    println!("{}", "-".repeat(72));
    for (g, (h, t, fp)) in &by_group {
        let rate = if *t == 0 { 0.0 } else { *h as f64 / *t as f64 * 100.0 };
        println!("{g:<6} 召回 {h}/{t} = {rate:>5.1}%　误召回 {fp}");
    }
    let hit: usize = outcomes.iter().map(|o| o.hit).sum();
    let total: usize = outcomes.iter().map(|o| o.total).sum();
    let fp: usize = outcomes.iter().map(|o| o.false_positive).sum();
    let errors = outcomes.iter().filter(|o| o.error.is_some()).count();
    let chunk_bad: usize = outcomes.iter().map(|o| o.chunk_mismatch).sum();
    let rate = if total == 0 { 0.0 } else { hit as f64 / total as f64 * 100.0 };
    println!("{}", "-".repeat(72));
    println!(
        "总计 {hit}/{total} = {rate:.1}%　误召回 {fp}　块不符 {chunk_bad}　错误 {errors}　判别器 {judge_mode}"
    );

    if errors > 0 {
        return Err(format!("{errors} 条语料执行失败").into());
    }
    Ok(())
}
