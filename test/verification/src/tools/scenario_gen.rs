//! 场景生成：把原始会话转成「带时间跨度」的场景 JSON
//!
//! ## 为什么需要重排时间
//!
//! 原始数据的跨度可能只有几天。要测「记忆一年后还准不准」，必须重新分配时间。
//! 但不能简单地把原始间隔乘以 N——真实数据里有「一天 500 条」的密集段，
//! 等比放大后会变成「每条间隔 10 小时」，反而抹掉了「突发 + 长静默」这个
//! dayu 必须面对的形态。
//!
//! 所以用 lognormal 重新采样间隔：保留「多数短、少数长」的统计特征，
//! 再整体缩放到目标跨度。
//!
//! ## 与旧 cjs 的等价性
//!
//! `Mulberry32` 与 `Math.imul` 的位运算逐字对齐，同 seed 同 span 同输入
//! 产出相同的时间轴。这不是洁癖——跨度不同的场景要能放在同一张表里比，
//! 前提是「同一个 seed 生成的是同一条曲线」。
//!
//! ```text
//! cargo xt tools scenario-gen --source pi-session \
//!     --input /path/to/session.jsonl --span 365 --out test/scenarios/pi-1-year.json
//! ```

use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

// ---------- 参数 ----------

pub struct Opts {
    pub source: String,
    pub input: String,
    pub span: f64,
    pub out: String,
    pub seed: u32,
    pub max_result_bytes: usize,
    pub max_turns: usize,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            source: "pi-session".into(),
            input: String::new(),
            span: 365.0,
            out: String::new(),
            seed: 20241106,
            max_result_bytes: 8 * 1024,
            max_turns: 0,
        }
    }
}

pub fn parse_opts(args: &[String]) -> Result<Opts> {
    let mut o = Opts::default();
    let mut i = 0;
    while i < args.len() {
        let key = args[i].as_str();
        let mut val = || -> Result<String> {
            i += 1;
            args.get(i)
                .cloned()
                .with_context(|| format!("{key} 缺参数值"))
        };
        match key {
            "--source" => o.source = val()?,
            "--input" => o.input = val()?,
            "--span" => o.span = val()?.parse().context("--span 必须是数字")?,
            "--out" => o.out = val()?,
            "--seed" => o.seed = val()?.parse().context("--seed 必须是整数")?,
            "--max-result-bytes" => {
                o.max_result_bytes = val()?.parse().context("--max-result-bytes 必须是整数")?
            }
            "--max-turns" => o.max_turns = val()?.parse().context("--max-turns 必须是整数")?,
            "-h" | "--help" => {
                println!("{}", HELP);
                std::process::exit(0);
            }
            other => anyhow::bail!("未知参数 {other}（--help 看用法）"),
        }
        i += 1;
    }
    anyhow::ensure!(!o.input.is_empty(), "缺 --input");
    anyhow::ensure!(!o.out.is_empty(), "缺 --out");
    anyhow::ensure!(o.span > 0.0, "--span 必须为正");
    Ok(o)
}

const HELP: &str = "\
scenario-gen：把原始会话转成带时间跨度的场景 JSON

  --source <pi-session>     目前只支持 pi-session
  --input <file.jsonl>      原始会话
  --span <days>             目标跨度（天）
  --out <file.json>         输出
  --seed <n>                重排随机种子（默认 20241106）
  --max-result-bytes <n>    单条 toolResult 截断阈值（默认 8192）
  --max-turns <n>           最多保留多少 turn（0 = 全留）";

// ---------- 输出 schema ----------

#[derive(Debug, Serialize)]
pub struct Scenario {
    pub meta: Meta,
    pub turns: Vec<Turn>,
}

#[derive(Debug, Serialize)]
pub struct Meta {
    pub source: String,
    pub span_days: f64,
    pub seed: u32,
    pub gap_model: String,
    pub turn_count: usize,
    pub tool_call_count: usize,
    pub max_result_bytes: usize,
    pub truncated_results: usize,
    /// 固定 2024-01-01T00:00:00Z：不同跨度的场景用同一个绝对基准，
    /// 这样「1 年档」和「3 年档」的同一位置可以对齐比较。
    pub base_epoch_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Turn {
    pub idx: usize,
    /// 相对上一条的间隔（毫秒），首条为 0
    pub elapsed_ms: i64,
    /// 绝对时间戳（毫秒）
    pub at_ms: i64,
    pub user: String,
    pub assistant_text: Vec<String>,
    pub tool_calls: Vec<ToolCall>,
    /// D1：thinking 保留但不归档，执行层忽略
    pub thinking: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolCall {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub input: serde_json::Value,
    pub result: String,
    pub truncated: bool,
    pub is_error: bool,
}

const BASE_EPOCH_MS: i64 = 1_704_067_200_000; // 2024-01-01T00:00:00Z

// ---------- RNG ----------

/// Mulberry32：与 cjs 版逐位一致
struct Mulberry32(u32);

impl Mulberry32 {
    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = self.0;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        ((t ^ (t >> 14)) as f64) / 4_294_967_296.0
    }
}

/// Box-Muller，带 spare 缓存
struct Gaussian {
    rng: Mulberry32,
    spare: Option<f64>,
}

impl Gaussian {
    fn new(seed: u32) -> Self {
        Self {
            rng: Mulberry32(seed),
            spare: None,
        }
    }

    fn next(&mut self) -> f64 {
        if let Some(v) = self.spare.take() {
            return v;
        }
        loop {
            let u = self.rng.next_f64() * 2.0 - 1.0;
            let v = self.rng.next_f64() * 2.0 - 1.0;
            let s = u * u + v * v;
            if s < 1.0 && s != 0.0 {
                let m = ((-2.0 * s.ln()) / s).sqrt();
                self.spare = Some(v * m);
                return u * m;
            }
        }
    }
}

// ---------- 文本清洗 ----------

/// 去掉用户拼接的 `[消息时间 2026-11-06 23:50:04]` 前缀
fn strip_time_prefix(s: &str) -> String {
    let t = s.trim_start();
    if !t.starts_with("[消息时间") {
        return s.trim().to_string();
    }
    match t.find(']') {
        Some(i) => t[i + 1..].trim().to_string(),
        None => s.trim().to_string(),
    }
}

/// 截断超长文本，保留头尾
fn truncate(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_string(), false);
    }
    let head_budget = max_bytes * 7 / 10;
    let tail_budget = max_bytes.saturating_sub(head_budget).saturating_sub(40);
    // 按字符边界回退，避免切碎 UTF-8
    let head = floor_char_boundary(s, head_budget);
    let tail = ceil_char_boundary(s, s.len().saturating_sub(tail_budget));
    let omitted = s[head..tail].chars().count();
    (
        format!("{}\n…[截断 {omitted} 字]…\n{}", &s[..head], &s[tail..]),
        true,
    )
}

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

// ---------- pi-session 解析 ----------

/// 把 jsonl 事件流还原成 turn
///
/// 一条 user 消息后面可能跟多个 assistant 消息（每次工具调用一轮），
/// 直到下一条 user 消息，才算这个 turn 结束。
fn parse_pi_session(file: &Path, max_bytes: usize) -> Result<Vec<Turn>> {
    let f = std::fs::File::open(file)
        .with_context(|| format!("打不开会话文件 {}", file.display()))?;
    let reader = BufReader::new(f);

    let mut turns: Vec<Turn> = Vec::new();
    let mut cur: Option<Turn> = None;
    let mut results: std::collections::HashMap<String, (String, bool)> =
        std::collections::HashMap::new();
    let mut bad_lines = 0usize;

    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => continue, // 编码坏行，跳过
        };
        if line.trim().is_empty() {
            continue;
        }
        let ev: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => {
                bad_lines += 1;
                continue; // 坏行跳过，不中断整个文件
            }
        };
        let Some(msg) = ev.get("message") else { continue };
        let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");

        match role {
            "user" => {
                if let Some(t) = cur.take() {
                    if !t.user.is_empty() || !t.tool_calls.is_empty() {
                        turns.push(t);
                    }
                }
                cur = Some(Turn {
                    idx: turns.len(),
                    elapsed_ms: 0,
                    at_ms: 0,
                    user: strip_time_prefix(&extract_text(msg.get("content"))),
                    assistant_text: Vec::new(),
                    tool_calls: Vec::new(),
                    thinking: Vec::new(),
                });
            }
            "assistant" => {
                let Some(t) = cur.as_mut() else { continue };
                let Some(parts) = msg.get("content").and_then(|c| c.as_array()) else {
                    continue;
                };
                for part in parts {
                    match part.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                        "text" => {
                            let s = strip_time_prefix(
                                part.get("text").and_then(|t| t.as_str()).unwrap_or(""),
                            );
                            if !s.is_empty() {
                                t.assistant_text.push(s);
                            }
                        }
                        // D1：保留但标记，执行层忽略
                        "thinking" => {
                            let s = part.get("thinking").and_then(|t| t.as_str()).unwrap_or("");
                            t.thinking.push(s.chars().take(2000).collect());
                        }
                        "toolCall" => {
                            t.tool_calls.push(ToolCall {
                                id: part
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string),
                                name: part
                                    .get("name")
                                    .and_then(|n| n.as_str())
                                    .unwrap_or("unknown")
                                    .to_string(),
                                input: part
                                    .get("arguments")
                                    .or_else(|| part.get("input"))
                                    .cloned()
                                    .unwrap_or(serde_json::json!({})),
                                result: String::new(),
                                truncated: false,
                                is_error: false,
                            });
                        }
                        _ => {}
                    }
                }
            }
            "toolResult" => {
                let id = msg
                    .get("toolCallId")
                    .or_else(|| msg.get("tool_call_id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                results.insert(
                    id,
                    (
                        extract_text(msg.get("content")),
                        msg.get("isError").and_then(|v| v.as_bool()).unwrap_or(false),
                    ),
                );
            }
            _ => {}
        }
    }
    if let Some(t) = cur.take() {
        if !t.user.is_empty() || !t.tool_calls.is_empty() {
            turns.push(t);
        }
    }
    if bad_lines > 0 {
        eprintln!("⚠️ 跳过 {bad_lines} 个无法解析的行");
    }

    // toolResult 按 toolCallId 回填。pi-session 里 toolResult 事件总是
    // 跟在对应 toolCall 之后，但可能跨 turn 边界（工具调用与结果之间夹了
    // 新的 user 消息）。所以先全量收集，最后统一回填。
    for turn in &mut turns {
        for call in &mut turn.tool_calls {
            let Some(id) = call.id.as_deref() else { continue };
            let Some((text, is_err)) = results.get(id) else {
                continue;
            };
            // D2：tool_result > 8 KB 截断
            let (t, was_truncated) = truncate(text, max_bytes);
            call.result = t;
            call.truncated = was_truncated;
            call.is_error = *is_err;
        }
    }

    Ok(turns)
}

// ---------- 时间重排 ----------

/// 重新分配间隔
///
/// 1. 用 lognormal 采样 n-1 个间隔（首条为 0）
/// 2. 整体缩放到目标跨度
/// 3. 从固定基准时间起累加
fn reflow(turns: &mut [Turn], span_days: f64, seed: u32) {
    let n = turns.len();
    if n == 0 {
        return;
    }

    // μ = ln(30min)，中位数约 30 分钟；σ = 1.8，长尾能到几天
    let mu = (30.0 * 60.0 * 1000.0f64).ln();
    let sigma = 1.8;

    let mut g = Gaussian::new(seed);
    let mut raw = Vec::with_capacity(n);
    raw.push(0.0);
    for _ in 1..n {
        let v = (mu + sigma * g.next()).exp();
        raw.push(v.max(1000.0)); // 最小 1 秒
    }

    let target_ms = span_days * 24.0 * 3600.0 * 1000.0;
    let sum: f64 = raw.iter().sum();
    let scale = if sum > 0.0 { target_ms / sum } else { 1.0 };

    let mut acc = 0.0f64;
    for (i, turn) in turns.iter_mut().enumerate() {
        if i > 0 {
            acc += raw[i] * scale;
        }
        turn.idx = i;
        turn.elapsed_ms = if i == 0 { 0 } else { (raw[i] * scale).round() as i64 };
        turn.at_ms = BASE_EPOCH_MS + acc.round() as i64;
    }
}

// ---------- 主流程 ----------

pub fn run(args: &[String]) -> Result<()> {
    let opts = parse_opts(args)?;

    anyhow::ensure!(
        opts.source == "pi-session",
        "暂只支持 pi-session（D3）。locomo / longmem 的解析器待补，\
         它们的 tool_calls 为空，schema 是 pi-session 的子集。"
    );

    eprintln!("读取 {} …", opts.input);
    let mut turns = parse_pi_session(Path::new(&opts.input), opts.max_result_bytes)?;
    let total = turns.len();

    if opts.max_turns > 0 && turns.len() > opts.max_turns {
        // 均匀抽样，保留首尾
        let step = turns.len() as f64 / opts.max_turns as f64;
        turns = (0..opts.max_turns)
            .map(|i| turns[(i as f64 * step) as usize].clone())
            .collect();
    }

    reflow(&mut turns, opts.span, opts.seed);

    let tool_count: usize = turns.iter().map(|t| t.tool_calls.len()).sum();
    let truncated: usize = turns
        .iter()
        .flat_map(|t| &t.tool_calls)
        .filter(|c| c.truncated)
        .count();

    let sc = Scenario {
        meta: Meta {
            source: opts.source.clone(),
            span_days: opts.span,
            seed: opts.seed,
            gap_model: "lognormal".into(),
            turn_count: turns.len(),
            tool_call_count: tool_count,
            max_result_bytes: opts.max_result_bytes,
            truncated_results: truncated,
            base_epoch_ms: BASE_EPOCH_MS,
        },
        turns,
    };

    let out = Path::new(&opts.out);
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    crate::paths::write_json(out, &sc)?;

    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    eprintln!(
        "已写 {}：{} turn（原 {total}）/ {} toolCall / {:.1} MB / 跨度 {} 天",
        out.display(),
        sc.meta.turn_count,
        tool_count,
        bytes as f64 / 1_048_576.0,
        opts.span,
    );
    Ok(())
}

fn extract_text(content: Option<&serde_json::Value>) -> String {
    match content {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(parts)) => parts
            .iter()
            .filter(|p| p.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}
