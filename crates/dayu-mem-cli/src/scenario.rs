//! 场景执行：把 `test/scenarios/*.json` 灌进内核，按场景时间推进，在查询点 recall。
//!
//! # 为什么执行层必须是 Rust
//!
//! 场景要测「记忆在 7 天 / 1 年 / 3 年后还准不准」，这要求内核的 `now()` 跟着场景走。
//! 内核所有时间相关逻辑（`size_effective` 衰减、`archive_sweep` 归档、`last_watered`）
//! 都读 `Core::now()`，而 `now()` 读注入的 `Clock`。
//!
//! `MockClock::set()` 是唯一能任意拨动时间的手段，但它只能通过
//! `DayuCore::with_clock()` 注入——`.node` 暴露的 `init(toml)` 没有时钟入口。
//! 所以 JS 侧做不到时间推进，这一层只能落在 CLI。
//!
//! # 流程
//!
//! ```text
//! 读场景 JSON
//!   → 构造 backend + core + MockClock
//!   → for turn in turns:
//!       clock.set(turn.at_ms)           ← 时间推进
//!       归档 user 文本（+ tool 结果摘要）
//!       若 turn 命中查询点：recall → 记录命中
//!   → 输出 result.json
//! ```
//!
//! 查询点当前由场景文件里的 `queries` 数组给出（`turn_idx` + `text` + `expect`）。
//! 生成器留空，人工或用后续脚本补。

use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dayu_domain::traits::{Clock, MockClock, StorageBackend};
use serde_json::Value;

/// 单条 tool_result 低于此字节数不入库：`ls` / `echo` / 状态码这类没信息量
const MIN_TOOL_RESULT_BYTES: usize = 200;
/// 每批 embed 条数。
///
/// 一开始试的 32 在 bge-m3 上会超时（单批 32 条文本最长的那条几万字，
/// 整批耗时可能超过 reqwest 默认超时）。降到 8 后稳定。
const EMBED_BATCH: usize = 8;

/// 单个查询点的结果
struct QueryOutcome {
    turn_idx: usize,
    query: String,
    expect: String,
    /// 注入块里是否出现了期望内容（子串匹配）
    hit: bool,
    /// 命中的球的文本（前 3 个，便于人工核对）
    top_texts: Vec<String>,
    /// 起始球命中 / 顺水命中
    hop_distribution: Vec<usize>,
    /// 注入块总数与总 token
    block_count: usize,
    token_count: usize,
    /// recall 耗时（毫秒）
    elapsed_ms: u128,
}

pub struct ScenarioOptions {
    pub input: PathBuf,
    pub out: PathBuf,
    pub config: PathBuf,
    pub store: PathBuf,
    /// 库已存在时是否删掉重建
    pub rebuild: bool,
}

pub fn run(opts: ScenarioOptions) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(run_async(opts))
}

async fn run_async(opts: ScenarioOptions) -> Result<()> {
    // ---------- 1. 读场景 ----------

    let raw = std::fs::read_to_string(&opts.input)
        .with_context(|| format!("读取场景失败：{}", opts.input.display()))?;
    let scenario: Value =
        serde_json::from_str(&raw).with_context(|| "场景 JSON 解析失败")?;

    let meta = scenario
        .get("meta")
        .ok_or_else(|| anyhow!("场景缺少 meta 段"))?;
    let name = meta
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("unnamed");
    let span_days = meta.get("span_days").and_then(Value::as_f64).unwrap_or(0.0);

    let turns = scenario
        .get("turns")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("场景缺少 turns 数组"))?;

    let queries = scenario
        .get("queries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    eprintln!(
        "[scenario] {} · {} 天 · {} turns · {} 查询点",
        name,
        span_days,
        turns.len(),
        queries.len()
    );

    // ---------- 2. 构造内核 ----------

    let config = dayu_config::ConfigManager::from_file_or_default(&opts.config)
        .with_context(|| format!("读取配置失败：{}", opts.config.display()))?
        .snapshot();

    let backend = dayu_core::load_embedding_backend(&config)
        .await
        .map_err(|e| anyhow!("嵌入后端加载失败: {e}"))?;

    let store_path = opts
        .store
        .to_str()
        .ok_or_else(|| anyhow!("非法存储路径"))?;

    // 场景库是「一次运行的状态快照」，不跨运行复用。
    //
    // 默认行为：库不存在就新建；已存在就报错——而不是静默删除。
    // 删错一次就是丢掉整次实验的全部中间状态（3 年库要 30 分钟重建）。
    if opts.store.exists() {
        if opts.rebuild {
            std::fs::remove_file(&opts.store).with_context(|| {
                format!("清理旧库失败：{}", opts.store.display())
            })?;
            eprintln!("[scenario] --rebuild：已删除旧库");
        } else {
            anyhow::bail!(
                "库已存在：{}\n\
                 场景库是单次运行的产物，不复用。\n\
                 要重建就加 --rebuild，要保留就换一个 --store 路径。",
                opts.store.display()
            );
        }
    }

    let store = dayu_core::store::open_store(store_path, &config, backend.as_ref())?;

    let clock = Arc::new(MockClock::new());
    let core = dayu_core::DayuCore::new(config.clone(), backend.clone())?
        .with_clock(clock.clone() as Arc<dyn Clock>);

    // ---------- 3. 建查询点索引 ----------

    // turn_idx → 该 turn 之后要执行的查询
    let mut query_at: std::collections::HashMap<usize, Vec<(String, String)>> =
        std::collections::HashMap::new();
    for q in &queries {
        let idx = q.get("turn_idx").and_then(Value::as_u64).unwrap_or(0) as usize;
        let text = q
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let expect = q
            .get("expect")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if text.is_empty() {
            continue;
        }
        query_at.entry(idx).or_default().push((text, expect));
    }

    // ---------- 4. 主循环 ----------

    let mut outcomes: Vec<QueryOutcome> = Vec::new();
    let started_at = std::time::Instant::now();
    let mut archived_turns = 0usize;
    let mut archived_bytes = 0usize;
    let mut archive_errors = 0usize;
    let mut sweep_reports: Vec<(usize, usize, usize)> = Vec::new(); // (turn_idx, archived, revived)

    for (i, turn) in turns.iter().enumerate() {
        let at_ms = turn.get("at_ms").and_then(Value::as_i64).unwrap_or(0);
        let at = chrono::DateTime::from_timestamp_millis(at_ms)
            .ok_or_else(|| anyhow!("turn {i} 的 at_ms 非法：{at_ms}"))?;

        // 时间推进：所有下游的衰减/归档判断都读这个
        clock.set(at);

        // 进度：每 10 turn 一行，含已归档数 / 错误数 / 已耗时
        if i % 10 == 0 {
            let elapsed = started_at.elapsed().as_secs();
            eprintln!(
                "[scenario] turn {i}/{} · 归档 {archived_turns} · 错误 {archive_errors} · {elapsed}s",
                turns.len()
            );
        }

        // 归档用户文本
        let user = turn.get("user").and_then(Value::as_str).unwrap_or("");
        if !user.is_empty() {
            match backend.embed(user).await {
                Ok(emb) => match core.archive_turn(&store, user, &emb).await {
                    Ok(_) => {
                        archived_turns += 1;
                        archived_bytes += user.len();
                    }
                    Err(e) => {
                        archive_errors += 1;
                        if archive_errors <= 5 {
                            eprintln!("[scenario] turn {i} 归档失败: {e}");
                        }
                    }
                },
                Err(e) => {
                    archive_errors += 1;
                    if archive_errors <= 5 {
                        eprintln!("[scenario] turn {i} 嵌入失败: {e}");
                    }
                }
            }
        }

        // 归档工具结果：这是「记忆负担」的主体
        //
        // 批量 embed 而不是逐条：12944 条 tool_call 逐条 HTTP 请求要 60+ 分钟，
        // 32 条一批能压到 3 分钟左右。后端内部会分批，这里只负责攒批。
        if let Some(calls) = turn.get("tool_calls").and_then(Value::as_array) {
            let mut batch: Vec<(String, String)> = Vec::new(); // (文本, 工具名)
            for call in calls {
                let result = call.get("result").and_then(Value::as_str).unwrap_or("");
                // 跳过短结果：`ls` / `echo` / 状态码这类没信息量，归档只会稀释球库
                if result.len() < MIN_TOOL_RESULT_BYTES {
                    continue;
                }
                let tool_name = call.get("name").and_then(Value::as_str).unwrap_or("tool");
                batch.push((format!("[{tool_name}] {result}"), tool_name.to_string()));
            }

            for chunk in batch.chunks(EMBED_BATCH) {
                let texts: Vec<String> = chunk.iter().map(|(t, _)| t.clone()).collect();
                match backend.embed_batch(&texts).await {
                    Ok(embs) => {
                        for ((text, _), emb) in chunk.iter().zip(embs.iter()) {
                            match core.archive_turn(&store, text, emb).await {
                                Ok(_) => {
                                    archived_turns += 1;
                                    archived_bytes += text.len();
                                }
                                Err(e) => {
                                    archive_errors += 1;
                                    if archive_errors <= 5 {
                                        eprintln!("[scenario] turn {i} 工具归档失败: {e}");
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        archive_errors += chunk.len();
                        if archive_errors <= 5 {
                            eprintln!("[scenario] turn {i} 批量嵌入失败: {e}");
                        }
                    }
                }
            }
        }

        // 每 100 turn 跑一次归档扫描，模拟离线巩固
        if i > 0 && i % 100 == 0 {
            match core.archive_sweep(&store).await {
                Ok(r) => {
                    let archived = r.archived;
                    let revived = r.woken;
                    sweep_reports.push((i, archived, revived));
                    eprintln!(
                        "[scenario] turn {i} sweep: 归档 {archived} 唤醒 {revived}"
                    );
                }
                Err(e) => eprintln!("[scenario] turn {i} sweep 失败: {e}"),
            }
        }

        // 查询点
        if let Some(qs) = query_at.get(&i) {
            for (qtext, expect) in qs {
                let t0 = std::time::Instant::now();
                let emb = match backend.embed(qtext).await {
                    Ok(e) => e,
                    Err(e) => {
                        eprintln!("[scenario] 查询嵌入失败: {e}");
                        continue;
                    }
                };
                let blocks = match core.recall(&store, &emb).await {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("[scenario] turn {i} recall 失败: {e}");
                        continue;
                    }
                };
                let elapsed_ms = t0.elapsed().as_millis();

                let mut hit = false;
                let mut top_texts = Vec::new();
                let mut hops = Vec::new();
                let mut token_count = 0usize;
                for b in &blocks {
                    token_count += b.token_count;
                    for (bi, bid) in b.ball_ids.iter().enumerate() {
                        if top_texts.len() < 3 {
                            // 球文本从 storage 取，失败就只记 id
                            match store.get_ball(*bid).await {
                                Ok(Some(ball)) => {
                                    let text = ball
                                        .content_list
                                        .iter()
                                        .map(|c| c.text.as_str())
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    top_texts.push(text)
                                }
                                _ => top_texts.push(format!("{bid:?}")),
                            }
                        }
                        if !expect.is_empty() && b.text.contains(expect.as_str()) {
                            hit = true;
                        }
                        if let Some(h) = b.hops.get(bi) {
                            hops.push(*h);
                        }
                    }
                }

                outcomes.push(QueryOutcome {
                    turn_idx: i,
                    query: qtext.clone(),
                    expect: expect.clone(),
                    hit,
                    top_texts,
                    hop_distribution: hops,
                    block_count: blocks.len(),
                    token_count,
                    elapsed_ms,
                });
            }
        }
    }

    // ---------- 5. 输出 ----------

    let total_queries = outcomes.len();
    let hits = outcomes.iter().filter(|o| o.hit).count();
    let hit_rate = if total_queries > 0 {
        hits as f64 / total_queries as f64
    } else {
        0.0
    };
    let avg_ms = if total_queries > 0 {
        outcomes.iter().map(|o| o.elapsed_ms).sum::<u128>() as f64 / total_queries as f64
    } else {
        0.0
    };

    let result = serde_json::json!({
        "meta": {
            "scenario": name,
            "span_days": span_days,
            "turn_count": turns.len(),
            // 库是本次运行的产物，不是缓存——记下它在哪，方便事后查证。
            // `db_bytes` 为 0 通常意味着 TriviumDB 还在内存里没落盘。
            "db_path": opts.store.display().to_string(),
            "db_bytes": store_bytes(&opts.store),
            "archived_turns": archived_turns,
            "archived_bytes": archived_bytes,
            "archive_errors": archive_errors,
            "sweeps": sweep_reports.iter().map(|(i, a, r)| serde_json::json!({
                "turn_idx": i, "archived": a, "revived": r
            })).collect::<Vec<_>>(),
            "query_count": total_queries,
            "hit_count": hits,
            "hit_rate": hit_rate,
            "avg_recall_ms": avg_ms,
            "finished_at": chrono::Utc::now().to_rfc3339(),
        },
        "queries": outcomes.iter().map(|o| serde_json::json!({
            "turn_idx": o.turn_idx,
            "query": o.query,
            "expect": o.expect,
            "hit": o.hit,
            "top_texts": o.top_texts,
            "hops": o.hop_distribution,
            "block_count": o.block_count,
            "token_count": o.token_count,
            "elapsed_ms": o.elapsed_ms,
        })).collect::<Vec<_>>(),
    });

    if let Some(parent) = opts.out.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(&opts.out, serde_json::to_string_pretty(&result)?)
        .with_context(|| format!("写入结果失败：{}", opts.out.display()))?;

    eprintln!(
        "\n[scenario] 完成 · 归档 {archived_turns} 条 · 错误 {archive_errors} · \
         查询 {total_queries} 命中 {hits} ({:.1}%) · 平均 recall {avg_ms:.1}ms",
        hit_rate * 100.0
    );
    eprintln!("[scenario] 结果 → {}", opts.out.display());

    Ok(())
}

/// 供 main.rs 调用的便捷入口
pub fn run_from_paths(
    input: PathBuf,
    out: PathBuf,
    config: PathBuf,
    store: PathBuf,
    rebuild: bool,
) -> Result<()> {
    run(ScenarioOptions {
        input,
        out,
        config,
        store,
        rebuild,
    })
}

#[allow(dead_code)]
fn _assert_path(_: &Path) {}

/// 库文件总字节数（TriviumDB 是多分片，按前缀统计）
fn store_bytes(store: &Path) -> u64 {
    let Some(dir) = store.parent() else {
        return 0;
    };
    let Some(prefix) = store.file_name().map(|n| n.to_string_lossy().to_string()) else {
        return 0;
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}
