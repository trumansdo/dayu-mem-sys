//! 给场景补查询点
//!
//! ## 为什么单独一步
//!
//! 生成器只负责「把原始对话变成带时间的 turn 序列」，查询点是评测问题，
//! 和生成无关。分开之后，可以换不同的问题集跑同一个场景（消融实验）。
//!
//! ## 查询点怎么来的
//!
//! 不用 LLM 生成，避免引入主观性。做法是「从历史里挑稀有标识符」：
//!
//! 1. 扫所有 turn 的 user / assistant / tool_call input，抽出候选标识符
//!    （路径、函数名、错误码、版本号）
//! 2. 对每个查询点 `i`，只在 `turn < i` 的范围内统计出现次数
//! 3. 挑「在 `i` 之后不再出现、在 `i` 之前只出现少数几次」的标识符作为 expect
//!
//! 这样构造的问题有明确的时间边界：expect 一定在查询点之前出现过，后面没再提。
//! 如果模型在 1 年后还能召回它，说明是记忆不是运气。
//!
//! ## 一个踩过的坑
//!
//! 第一版用该 turn 的 user 原文当查询文本，结果 39 个查询 0 命中——因为
//! query 是「流经水管损失」，expect 是某个路径，两者语义无关，embedding
//! 根本不会把路径召回。所以查询文本必须取「包含 expect 的那句话」。
//!
//! ```text
//! cargo xt tools scenario-queries --input test/scenarios/pi-1-year.json \
//!     --out test/scenarios/pi-1-year.json --every 40 --per 2
//! ```

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use regex::Regex;

pub struct Opts {
    pub input: String,
    pub out: String,
    pub every: usize,
    pub per: usize,
    pub min_len: usize,
}

fn parse_opts(args: &[String]) -> Result<Opts> {
    let mut o = Opts {
        input: String::new(),
        out: String::new(),
        every: 40,
        per: 2,
        min_len: 6,
    };
    let mut i = 0;
    while i < args.len() {
        let key = args[i].clone();
        let mut val = || -> Result<String> {
            i += 1;
            args.get(i).cloned().with_context(|| format!("{key} 缺参数值"))
        };
        match key.as_str() {
            "--input" => o.input = val()?,
            "--out" => o.out = val()?,
            "--every" => o.every = val()?.parse().context("--every 必须是整数")?,
            "--per" => o.per = val()?.parse().context("--per 必须是整数")?,
            "--min-len" => o.min_len = val()?.parse().context("--min-len 必须是整数")?,
            other => anyhow::bail!("未知参数：{other}"),
        }
        i += 1;
    }
    anyhow::ensure!(!o.input.is_empty(), "缺少 --input");
    if o.out.is_empty() {
        o.out = o.input.clone();
    }
    anyhow::ensure!(o.every > 0, "--every 必须为正");
    Ok(o)
}

// ---------- 候选标识符抽取 ----------

fn extract_candidates(text: &str, min_len: usize) -> Vec<String> {
    let re_win = Regex::new(r#"[A-Za-z]:[\\/][^\s'"`)\]|,;]{1,120}"#).unwrap();
    let re_posix = Regex::new(r"/(?:[\w.-]+/){2,}[\w.-]+").unwrap();
    let re_ident = Regex::new(r"\b[a-zA-Z_][a-zA-Z0-9_]{3,40}(?:\.[a-zA-Z0-9_]+)?\b").unwrap();
    let re_code = Regex::new(r"\b(?:E\d{4}|TS\d{4}|HTTP \d{3})\b").unwrap();
    // 工具输出被截断时路径会以单字母结尾（`D:/a/b/c/d`），库里存的是完整
    // 路径，拿截断版做 expect 永远匹配不上
    let re_trunc_tail = Regex::new(r"[\\/][A-Za-z]$").unwrap();

    let mut found: HashSet<String> = HashSet::new();
    let mut windows_paths: Vec<String> = Vec::new();

    for m in re_win.find_iter(text) {
        push_candidate(&mut found, m.as_str(), min_len, &re_trunc_tail);
        windows_paths.push(m.as_str().to_string());
    }
    for m in re_code.find_iter(text) {
        push_candidate(&mut found, m.as_str(), min_len, &re_trunc_tail);
    }
    // POSIX 路径：跳过那些其实是 Windows 路径尾巴的匹配。
    //
    // 旧 cjs 版不跳，于是 `D:/code/space/a.rs` 会同时产出
    // `D:/code/space/a.rs` 和 `/code/space/a.rs` 两个候选。后者永远匹配
    // 不上库里存的完整路径，却会占掉一个 `--per` 名额，白白拉低命中率。
    for m in re_posix.find_iter(text) {
        let s = m.as_str();
        if windows_paths.iter().any(|w| w.ends_with(s)) {
            continue;
        }
        push_candidate(&mut found, s, min_len, &re_trunc_tail);
    }
    // 标识符只保留「看起来是专名」的：含下划线、含点、或全大写
    for m in re_ident.find_iter(text) {
        let s = m.as_str();
        let is_proper = s.contains('_')
            || s.contains('.')
            || (s.chars().count() >= 3 && s.chars().all(|c| c.is_ascii_uppercase()));
        if is_proper {
            push_candidate(&mut found, s, min_len, &re_trunc_tail);
        }
    }

    found.into_iter().collect()
}

fn push_candidate(found: &mut HashSet<String>, raw: &str, min_len: usize, trunc_tail: &Regex) {
    let t = raw.trim();
    let n = t.chars().count();
    if n < min_len || n > 100 {
        return;
    }
    let is_path = t.starts_with('/') || (t.len() > 2 && t.as_bytes()[1] == b':');
    if is_path && trunc_tail.is_match(t) {
        return;
    }
    found.insert(t.to_string());
}

/// 从 `turn < limit` 的范围内找一句包含 `needle` 的话
///
/// 优先级：user 原话 > assistant 文本 > tool 结果。user 原话最像「真人会
/// 再问一次的问题」，tool 结果里的路径很难构成自然句子。
fn find_context_sentence(turns: &[serde_json::Value], limit: usize, needle: &str) -> Option<String> {
    fn try_text(text: &str, needle: &str) -> Option<String> {
        if text.is_empty() || !text.contains(needle) {
            return None;
        }
        // 按句末标点 + 换行切，取包含 needle 的那一句
        for p in text.split_inclusive(['。', '！', '？', '.', '!', '?', '\n']) {
            if p.contains(needle) && p.trim().chars().count() >= 10 {
                return Some(p.trim().to_string());
            }
        }
        // 切不开就取 needle 前后各 80 字
        let idx = text.find(needle)?;
        let start = text[..idx].char_indices().rev().nth(79).map(|(i, _)| i).unwrap_or(0);
        let end = text[idx..]
            .char_indices()
            .nth(needle.chars().count() + 80)
            .map(|(i, _)| idx + i)
            .unwrap_or(text.len());
        Some(text[start..end].trim().to_string())
    }

    let field = |t: &serde_json::Value, k: &str| -> String {
        t.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
    };

    for j in (0..limit).rev() {
        if let Some(x) = try_text(&field(&turns[j], "user"), needle) {
            return Some(x);
        }
    }
    for j in (0..limit).rev() {
        let asst = turns[j]
            .get("assistant_text")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if let Some(x) = try_text(&asst, needle) {
            return Some(x);
        }
    }
    // 退到工具结果：大部分稀有标识符（路径 / 函数名）只在工具输出里出现
    for j in (0..limit).rev() {
        let Some(calls) = turns[j].get("tool_calls").and_then(|v| v.as_array()) else {
            continue;
        };
        for c in calls {
            if let Some(x) = try_text(&field(c, "result"), needle) {
                return Some(x);
            }
        }
    }
    None
}

pub fn run(args: &[String]) -> Result<()> {
    let opts = parse_opts(args)?;

    let raw = std::fs::read_to_string(&opts.input)
        .with_context(|| format!("读不到 {}", opts.input))?;
    let mut scenario: serde_json::Value =
        serde_json::from_str(&raw).with_context(|| format!("{} 解析失败", opts.input))?;

    let turns = scenario
        .get("turns")
        .and_then(|v| v.as_array())
        .context("场景缺 turns 数组")?
        .clone();
    anyhow::ensure!(!turns.is_empty(), "场景 turns 为空");

    // 预扫：每个 turn 的候选集
    let per_turn: Vec<HashSet<String>> = turns
        .iter()
        .map(|t| {
            let mut parts = vec![
                t.get("user").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                t.get("assistant_text")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default(),
            ];
            if let Some(calls) = t.get("tool_calls").and_then(|v| v.as_array()) {
                for c in calls {
                    parts.push(
                        c.get("input")
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "{}".into()),
                    );
                    parts.push(c.get("result").and_then(|v| v.as_str()).unwrap_or("").to_string());
                }
            }
            extract_candidates(&parts.join("\n"), opts.min_len)
                .into_iter()
                .collect()
        })
        .collect();

    let mut queries = Vec::new();
    // 同一个 expect 只用一个：它在多个查询点都「之后不再出现」，会重复构造同一题
    let mut used: HashSet<String> = HashSet::new();

    let mut i = opts.every;
    while i < turns.len() {
        let mut before: HashMap<&str, usize> = HashMap::new();
        let mut after: HashSet<&str> = HashSet::new();
        for set in per_turn.iter().take(i) {
            for c in set {
                *before.entry(c.as_str()).or_insert(0) += 1;
            }
        }
        for set in per_turn.iter().skip(i) {
            for c in set {
                after.insert(c.as_str());
            }
        }

        // 只保留「i 之后不再出现」的候选 —— 保证它是被遗忘的那批
        let mut forgotten: Vec<(&str, usize)> = before
            .into_iter()
            .filter(|(c, _)| !after.contains(*c))
            .collect();
        // 优先选「出现次数少」的；候选池开大，因为 find_context_sentence 可能找不到上下文
        forgotten.sort_by_key(|(_, n)| *n);
        let pool: Vec<String> = forgotten
            .into_iter()
            .filter(|(c, n)| *n >= 1 && *n <= 4 && !used.contains(*c))
            .take(opts.per * 8)
            .map(|(c, _)| c.to_string())
            .collect();

        if !pool.is_empty() {
            let mut added = 0usize;
            for expect in pool {
                if added >= opts.per {
                    break;
                }
                let Some(ctx) = find_context_sentence(&turns, i, &expect) else {
                    continue;
                };
                let qtext: String = ctx.chars().take(300).collect();
                used.insert(expect.clone());
                added += 1;
                queries.push(serde_json::json!({
                    "turn_idx": i,
                    "text": qtext,
                    "expect": expect,
                    "is_forgotten": true,
                }));
            }
        }
        i += opts.every;
    }

    let n = queries.len();
    scenario["queries"] = serde_json::Value::Array(queries);
    if let Some(meta) = scenario.get_mut("meta") {
        meta["query_count"] = serde_json::json!(n);
        meta["query_every"] = serde_json::json!(opts.every);
    }

    let out = Path::new(&opts.out);
    crate::paths::write_json(out, &scenario)?;

    let span = scenario
        .pointer("/meta/span_days")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    eprintln!(
        "写入 {}\n  查询点 {n}（每 {} turn 取一组，每组 {} 个）\n  跨度 {span} 天",
        out.display(),
        opts.every,
        opts.per,
    );
    Ok(())
}
