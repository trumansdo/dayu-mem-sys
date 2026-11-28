//! 长度分档与 超大档 索引球。
//!
//! 分档决定「这段文本该怎么处理」：
//! - 碎片档 碎片：不归档
//! - 短到长三档：切分后归档
//! - 超大档：正文不入图，只入「可回源的索引球」
//!
//! 超大档 的理由：大禹的球是「一件事」。20 万字的日志不是一件事，是一堆事实的容器。
//! 塞进一个球，嵌入会变成所有事实的平均值——语义上等于零。

use dayu_domain::types::FragmentConfig;
use std::collections::HashMap;

/// 长度档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// 0–20 字符：碎片（「好」「继续」「第2条」）。
    Fragment,
    /// 20–200：单一语义单元。
    Short,
    /// 200–2000：1–5 个语义单元。
    Medium,
    /// 2000–20000：多主题混合。
    Long,
    /// > 20000：不是「一件事」。
    Huge,
}

impl Tier {
    /// 是否需要切分。
    pub fn needs_split(self) -> bool {
        matches!(self, Tier::Medium | Tier::Long)
    }

    /// 是否应该只入索引球。
    pub fn index_only(self) -> bool {
        matches!(self, Tier::Huge)
    }
}

/// 分档阈值（字符数）。
#[derive(Debug, Clone)]
pub struct TierConfig {
    pub fragment_max_chars: usize,
    pub short_max_chars: usize,
    pub medium_max_chars: usize,
    pub long_max_chars: usize,
    /// 碎片判据（`crate::fragment`）。
    ///
    /// `fragment_max_chars` 只是「长度分档」的一个边界，**不是**「判碎片」
    /// 的充分条件——20 字符的「什么是 MVCC」该建球，16 字符的「好的，我
    /// 明白了」不该。真正的判据在这里。
    pub fragment: FragmentConfig,
}

impl Default for TierConfig {
    fn default() -> Self {
        Self {
            fragment_max_chars: 20,
            short_max_chars: 200,
            medium_max_chars: 2000,
            long_max_chars: 20000,
            fragment: FragmentConfig::default(),
        }
    }
}

impl TierConfig {
    pub fn validate(&self) -> Result<(), crate::error::ChunkError> {
        let ordered = [self.fragment_max_chars, self.short_max_chars, self.medium_max_chars, self.long_max_chars];
        if ordered
            .windows(2)
            .any(|w| w[0] >= w[1])
        {
            return Err(crate::error::ChunkError::Config(format!("分档阈值必须严格递增，实际 {ordered:?}")));
        }
        Ok(())
    }
}

/// 判定长度档位。
pub fn classify(text: &str, cfg: &TierConfig) -> Tier {
    let n = text.chars().count();
    if n <= cfg.fragment_max_chars {
        Tier::Fragment
    } else if n <= cfg.short_max_chars {
        Tier::Short
    } else if n <= cfg.medium_max_chars {
        Tier::Medium
    } else if n <= cfg.long_max_chars {
        Tier::Long
    } else {
        Tier::Huge
    }
}

/// 信息密度：实词占比。
///
/// 目的：过滤「我先看一下」「好的，我来」这类**长度合格但零信息**的过渡语。
/// 长度分档只能筛掉 20 字以下的碎片，筛不掉 20 字以上的废话。
///
/// 实现是规则版（无分词器）：去掉标点、空白、停用字后，剩余字符占比。
/// 停用字表刻意小——宁可放过，不可错杀。
pub fn information_density(text: &str) -> f32 {
    let total = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .count();
    if total == 0 {
        return 0.0;
    }
    let informative = text
        .chars()
        .filter(|c| !c.is_whitespace() && !is_stop_char(*c))
        .count();
    informative as f32 / total as f32
}

/// 停用字/标点。中文虚词 + 常见标点 + 英文功能词的单字母。
///
/// `pub(crate)` 是因为 `fragment` 模块要用同一张表——两处判据必须一致，
/// 否则会出现「密度说没信息、碎片判定说有内容」的矛盾。
pub(crate) fn is_stop_char(c: char) -> bool {
    if c.is_ascii_punctuation() {
        return true;
    }
    matches!(
        c,
        '。' | '，'
            | '、'
            | '；'
            | '：'
            | '？'
            | '！'
            | '“'
            | '”'
            | '‘'
            | '’'
            | '（'
            | '）'
            | '《'
            | '》'
            | '「'
            | '」'
            | '『'
            | '』'
            | '的'
            | '了'
            | '是'
            | '在'
            | '我'
            | '你'
            | '他'
            | '它'
            | '们'
            | '这'
            | '那'
            | '就'
            | '也'
            | '都'
            | '和'
            | '与'
            | '着'
            | '过'
            | '吧'
            | '呢'
            | '啊'
            | '哦'
            | '嗯'
            | '好'
            | '来'
            | '去'
            | '看'
            | '下'
            | '一'
            | '个'
    )
}

/// 超大档 索引球：正文不入图，只存「能回源的索引」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexBall {
    /// 用于生成嵌入的索引文本。
    pub text: String,
    /// 冷存储回源键。
    pub cold_key: String,
}

/// 从超长正文构造索引球。
///
/// 索引只保留**可检索的特征**，不保留正文：
/// - 来源（工具名/路径）
/// - 规模（字符数、行数）
/// - 重复最多的行（日志场景的核心信号）
/// - 时间范围（日志场景）
/// - 错误级别计数
///
/// 嵌入用这段索引文本，所以「nginx 日志 connection reset」能召回它，
/// 而日志里某一行的具体内容召回不到——这是正确的，因为那一行不是「一件事」。
pub fn build_index_ball(source: &str, raw: &str, cold_key: &str) -> IndexBall {
    let lines: Vec<&str> = raw.lines().collect();
    let mut parts = Vec::with_capacity(6);

    parts.push(format!("[工具 {source} 的输出索引]"));
    parts.push(format!("规模：{} 字符，{} 行", raw.chars().count(), lines.len()));

    if let Some(range) = time_range(&lines) {
        parts.push(format!("时间范围：{range}"));
    }

    let repeats = top_repeated_lines(&lines, 3);
    if !repeats.is_empty() {
        let desc = repeats
            .iter()
            .map(|(line, n)| format!("{line} × {n}"))
            .collect::<Vec<_>>()
            .join("；");
        parts.push(format!("高频行：{desc}"));
    }

    let levels = error_level_counts(raw);
    if !levels.is_empty() {
        parts.push(format!("级别计数：{levels}"));
    }

    parts.push(format!("回源键：{cold_key}"));

    IndexBall {
        text: parts.join("\n"),
        cold_key: cold_key.to_string(),
    }
}

/// 首尾时间戳。只认 `HH:MM:SS`。
fn time_range(lines: &[&str]) -> Option<String> {
    let first = lines
        .iter()
        .find_map(|l| extract_timestamp(l))?;
    let last = lines
        .iter()
        .rev()
        .find_map(|l| extract_timestamp(l))?;
    if first == last { Some(first) } else { Some(format!("{first} – {last}")) }
}

fn extract_timestamp(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    // `HH:MM:SS` 至少 8 字节
    if bytes.len() < 8 {
        return None;
    }
    for start in 0..=line.len().saturating_sub(8) {
        if !line.is_char_boundary(start) {
            continue;
        }
        let s = &line[start..];
        let b = s.as_bytes();
        if b.len() >= 8
            && b[2] == b':'
            && b[5] == b':'
            && b[0].is_ascii_digit()
            && b[1].is_ascii_digit()
            && b[3].is_ascii_digit()
            && b[4].is_ascii_digit()
            && b[6].is_ascii_digit()
            && b[7].is_ascii_digit()
        {
            return Some(s[..8].to_string());
        }
    }
    None
}

/// 出现次数最多的行（去重后按次数降序，取前 n）。
///
/// **先归一化再统计**：日志行普遍带 `HH:MM:SS` 前缀，不归一化的话
/// 「14:23:01 ERROR reset」和「14:23:02 ERROR reset」会被当成两行，
/// 高频行永远统计不出来——而这正是日志场景最核心的信号。
///
/// 只统计长度 ≥ 8 的行：太短的行（空行、`}`）重复没有信息量。
fn top_repeated_lines(lines: &[&str], n: usize) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, (String, usize)> = HashMap::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.chars().count() < 8 {
            continue;
        }
        let key = normalize_line(trimmed);
        let entry = counts
            .entry(key)
            .or_insert_with(|| (trimmed.to_string(), 0));
        entry.1 += 1;
    }

    let mut items: Vec<(String, usize)> = counts
        .into_iter()
        .filter(|(_, (_, c))| *c > 1)
        .map(|(_, (sample, c))| (sample, c))
        .collect();

    items.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.cmp(&b.0))
    });
    items.truncate(n);
    items
}

/// 把行首的时间戳替换成占位符，让「同一事件的不同时刻」归一成一行。
fn normalize_line(line: &str) -> String {
    match extract_timestamp(line) {
        Some(ts) => {
            // 时间戳可能不在开头（前面有进程名等），直接替换首次出现处。
            line.replacen(&ts, "<TS>", 1)
        }
        None => line.to_string(),
    }
}

/// 错误级别计数：`ERROR` / `WARN` / `INFO` / `DEBUG` 各出现多少次。
fn error_level_counts(raw: &str) -> String {
    let levels = ["ERROR", "WARN", "INFO", "DEBUG"];
    let mut parts = Vec::new();
    for level in levels {
        let n = raw.matches(level).count();
        if n > 0 {
            parts.push(format!("{level} {n}"));
        }
    }
    parts.join("，")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_boundaries() {
        let cfg = TierConfig::default();
        assert_eq!(classify("短", &cfg), Tier::Fragment);
        assert_eq!(classify(&"字".repeat(20), &cfg), Tier::Fragment);
        assert_eq!(classify(&"字".repeat(21), &cfg), Tier::Short);
        assert_eq!(classify(&"字".repeat(200), &cfg), Tier::Short);
        assert_eq!(classify(&"字".repeat(201), &cfg), Tier::Medium);
        assert_eq!(classify(&"字".repeat(2000), &cfg), Tier::Medium);
        assert_eq!(classify(&"字".repeat(2001), &cfg), Tier::Long);
        assert_eq!(classify(&"字".repeat(20000), &cfg), Tier::Long);
        assert_eq!(classify(&"字".repeat(20001), &cfg), Tier::Huge);
    }

    #[test]
    fn tier_config_must_be_increasing() {
        let cfg = TierConfig {
            fragment_max_chars: 100,
            short_max_chars: 50,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn density_of_filler_is_low() {
        // 「好的，我先看一下。」几乎全是停用字/标点
        let d = information_density("好的，我先看一下。");
        assert!(d < 0.5, "过渡语密度应低于 0.5，实际 {d}");
    }

    #[test]
    fn density_of_real_content_is_high() {
        let d = information_density("连接池配置导致 502 错误，需要调整 pool_max_idle_per_host");
        assert!(d > 0.7, "实质内容密度应高于 0.7，实际 {d}");
    }

    #[test]
    fn density_of_empty_is_zero() {
        assert_eq!(information_density(""), 0.0);
        assert_eq!(information_density("   \n\t "), 0.0);
    }

    #[test]
    fn index_ball_extracts_log_features() {
        let mut raw = String::new();
        for i in 0..47 {
            raw.push_str(&format!("14:23:{:02} ERROR connection reset by peer\n", i % 60));
        }
        for i in 0..3 {
            raw.push_str(&format!("14:31:{:02} WARN upstream timeout\n", i));
        }

        let ball = build_index_ball("read_file", &raw, "cold://tool/abc");

        assert!(ball.text.contains("read_file"), "缺来源：{}", ball.text);
        assert!(ball.text.contains("ERROR 47"), "缺 ERROR 计数：{}", ball.text);
        assert!(ball.text.contains("WARN 3"), "缺 WARN 计数：{}", ball.text);
        assert!(
            ball.text
                .contains("connection reset by peer"),
            "缺高频行：{}",
            ball.text
        );
        assert!(ball.text.contains("14:23:00"), "缺时间范围：{}", ball.text);
        assert!(
            ball.text
                .contains("cold://tool/abc"),
            "缺回源键：{}",
            ball.text
        );
    }

    #[test]
    fn index_ball_of_plain_text_has_no_fake_features() {
        let raw = "这是一段没有时间戳也没有重复行的普通文本。".repeat(1000);
        let ball = build_index_ball("tool", &raw, "cold://x");
        assert!(ball.text.contains("回源键"), "{}", ball.text);
        assert!(!ball.text.contains("时间范围"), "不该凭空造时间：{}", ball.text);
    }

    #[test]
    fn timestamp_extraction() {
        assert_eq!(extract_timestamp("14:23:01 ERROR foo"), Some("14:23:01".to_string()));
        assert_eq!(extract_timestamp("no time here"), None);
        assert_eq!(extract_timestamp("短"), None);
    }
}
