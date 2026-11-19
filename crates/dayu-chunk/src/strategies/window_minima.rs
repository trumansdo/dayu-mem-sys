//! `julienne 0.1.0` 的 `SemanticChunker` 完整移植。
//!
//! 原实现在 `src/semantic.rs`：
//! - `split_chunks_with_batch_embedder`（182-268）：主编排
//! - `semantic_boundaries_batch`（269-312）：窗口嵌入 + 平滑 + 局部极小
//! - `chunk_spans_by_boundaries`（471-507）：按边界切
//! - `greedy_sentence_chunk_spans`（509-572）：贪心装填 + overlap
//! - `reconnect_skip_window_spans_batch`（574-624）：题外话重连
//! - `split_into_sentence_spans`（626-660）：按 delimiter 切句
//! - `merge_short_sentence_spans`（662-695）：合并短句
//! - `savgol_smooth`（796-816）：Savitzky-Golay 平滑
//! - `local_minima`（818-833）：局部极小
//!
//! # 算法（与原库一致）
//!
//! ```text
//! 1. 切句 → 合并 < min_characters_per_sentence 的短句
//! 2. 若 句数 <= window_size → 直接贪心装填
//! 3. windows[i] = sentences[i .. i+window_size] 拼接文本   ← 窗口而非单句
//! 4. 嵌入所有窗口
//! 5. sims[i] = cos(emb[i], emb[i+1])
//! 6. smoothed = savgol_smooth(sims)           ← 5 点二次多项式
//! 7. minima = local_minima(smoothed)
//! 8. boundaries = minima + window_size        ← 偏移回句子索引
//! 9. 按边界切 span
//! 10. skip_window > 0 时做题外话重连
//! 11. 超 chunk_size 的 span 贪心装填（带 overlap）
//! ```
//!
//! # 与原库的差异（四处，均为必要适配）
//!
//! | 环节 | 原库 | 本移植 | 原因 |
//! |:--|:--|:--|:--|
//! | 切句 | delimiter 逐个 `find` | `crate::sentence::split_sentences` | 原库 delimiter 不含中文标点 |
//! | 长度函数 | `char_len` / tokenizer 可插拔 | `ChunkConfig::is_oversized`（字符+token） | 复用本项目配置 |
//! | 索引 | `TextSpan` 直接持有字节偏移 | `Range<usize>` 指向**原始句索引** | 合并短句后仍要能回指原句，否则 段内聚度 算错 |
//! | 超长单句 | 直接放行（产生超限段） | 字符硬切 | 日志/URL 类文本单行超 300 字符，放行会产生 41% 超限段 |
//!
//! 其余逻辑逐行对应，包括 `savgol` 的系数 `[-3, 12, 17, 12, -3] / 35`。

use crate::config::ChunkConfig;
use crate::error::ChunkError;
use crate::merge::Segment;
use crate::sentence::Sentence;
use dayu_domain::traits::EmbeddingBackend;

/// `julienne::SemanticChunker` 的可调参数。默认值取自原库
/// `SemanticChunker::new`（`src/semantic.rs:39-50`）。
#[derive(Debug, Clone)]
pub struct WindowMinimaConfig {
    /// 窗口大小（句）。原库默认 3。
    pub window_size: usize,
    /// 题外话重连窗口。原库默认 0（关闭）。
    pub skip_window: usize,
    /// 重连相似度阈值。原库默认 0.75。
    pub reconnect_threshold: f32,
    /// 题外话最大字符数。原库默认 512。
    pub max_aside_length: usize,
    /// 短句合并阈值（字符）。原库默认 12。
    pub min_characters_per_sentence: usize,
    /// 超长段的句级 overlap（字符）。原库默认 200。
    pub chunk_overlap: usize,
    /// **非原库参数**：短区间合并阈值（字符）。
    ///
    /// 设为 0 时行为与原库完全一致（不合并）。
    ///
    /// 为什么需要：局部极小对噪声敏感，技术文本会产生大量 1–2 句的碎区间，
    /// 每个单独成段。实测代码语料 39 段，而 dayu-chunk 的绝对阈值只切 17 段。
    /// 合并规则：相邻两区间中任一个 < `min_span_chars`，且合并后不超 `max_chars`
    /// 时合并。只合并「小邻居」，不跨大边界。
    pub min_span_chars: usize,
}

impl Default for WindowMinimaConfig {
    fn default() -> Self {
        Self {
            window_size: 3,
            skip_window: 0,
            reconnect_threshold: 0.75,
            max_aside_length: 512,
            min_characters_per_sentence: 12,
            chunk_overlap: 200,
            min_span_chars: 0,
        }
    }
}

/// 合并短句后的一个单元。
///
/// `text` 是合并后的文本（可能是多句拼接），`original` 指向**原始句索引**。
/// 保留原始索引是必要的——下游 段内聚度 内聚度要用原始句嵌入算。
#[derive(Debug, Clone)]
struct Unit {
    text: String,
    original: std::ops::Range<usize>,
}

/// 按 julienne 的 `SemanticChunker` 切分。
///
/// 与 [`crate::strategies::percentile`] 不同，本函数**需要嵌入后端**——
/// 它嵌入的是窗口文本，不是单句。
///
/// 返回的 `Segment.sentences` 指向**原始 `sentences` 的索引**，
/// `Segment.embedding` 为空（调用方如需 段间区分度 应自行重算段嵌入）。
pub async fn split_by_window_minima(
    sentences: &[Sentence],
    embedder: &dyn EmbeddingBackend,
    cfg: &ChunkConfig,
    wm: &WindowMinimaConfig,
) -> Result<Vec<Segment>, ChunkError> {
    if sentences.is_empty() {
        return Ok(Vec::new());
    }

    // ① 合并短句（保留原始索引）
    let units = merge_short_sentences(sentences, wm.min_characters_per_sentence);
    let n = units.len();

    // ② 句数不足窗口：直接贪心装填
    if wm.window_size == 0 || n <= wm.window_size {
        return Ok(greedy_pack(&units, cfg, wm.chunk_overlap));
    }

    // ③ 构造窗口文本
    let windows: Vec<String> = (0..=n - wm.window_size)
        .map(|i| join_units(&units[i..i + wm.window_size]))
        .collect();

    if windows.len() < 2 {
        return Ok(greedy_pack(&units, cfg, wm.chunk_overlap));
    }

    // ④ 嵌入窗口
    let embeddings = embedder
        .embed_batch(&windows)
        .await
        .map_err(|e| ChunkError::Embedding(format!("窗口嵌入失败：{e}")))?;

    if embeddings.len() != windows.len() {
        return Err(ChunkError::Embedding(format!(
            "嵌入数量不匹配：期望 {}，实际 {}",
            windows.len(),
            embeddings.len()
        )));
    }
    validate_shapes(&embeddings)?;

    // ⑤ 相邻窗口相似度
    let sims: Vec<f32> = embeddings
        .windows(2)
        .map(|pair| crate::boundary::cosine(&pair[0], &pair[1]))
        .collect();

    // ⑥ 平滑 + ⑦ 局部极小
    let smoothed = savgol_smooth(&sims);
    let minima = local_minima(&smoothed);

    // ⑧ 偏移回单元索引
    let mut boundaries: Vec<usize> = minima
        .into_iter()
        .map(|i| i + wm.window_size)
        .filter(|&b| b > 0 && b < n)
        .collect();
    boundaries.sort_unstable();
    boundaries.dedup();

    // ⑨ 按边界切 span
    let mut spans: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0usize;
    for &b in &boundaries {
        if b <= start || b > n {
            continue;
        }
        spans.push(start..b);
        start = b;
    }
    if start < n {
        spans.push(start..n);
    }

    // ⑨′ 短区间合并（本移植新增，`min_span_chars = 0` 时等价于原库）
    let spans = merge_small_spans(spans, &units, cfg, wm.min_span_chars);

    // ⑩ 题外话重连（默认 skip_window=0，跳过）
    let spans = if wm.skip_window > 0 { reconnect_asides(&units, spans, embedder, wm).await? } else { spans };

    // ⑪ 拼 body，超长贪心装填
    let mut out = Vec::new();
    for span in spans {
        let text = join_units(&units[span.clone()]);
        if !cfg.is_oversized(&text) {
            out.push(make_segment(&units, span));
            continue;
        }
        out.extend(greedy_pack(&units[span], cfg, wm.chunk_overlap));
    }
    Ok(out)
}

/// Savitzky-Golay 平滑（window=5, poly=2）。逐行对应原库 `savgol_smooth`。
///
/// 系数来自最小二乘拟合二次多项式在 5 点窗口上的卷积核：
/// `[-3, 12, 17, 12, -3] / 35`。
///
/// 输入 < 5 时原样返回（原库行为）。
fn savgol_smooth(values: &[f32]) -> Vec<f32> {
    if values.len() < 5 {
        return values.to_vec();
    }
    const COEFF: [f32; 5] = [-3.0 / 35.0, 12.0 / 35.0, 17.0 / 35.0, 12.0 / 35.0, -3.0 / 35.0];
    let mut out = values.to_vec();
    for i in 2..values.len() - 2 {
        let mut v = 0.0f32;
        for (j, c) in COEFF.iter().enumerate() {
            v += c * values[i + j - 2];
        }
        out[i] = v;
    }
    out
}

/// 局部极小。逐行对应原库 `local_minima`：`v[i] < v[i-1] && v[i] <= v[i+1]`。
///
/// 注意是**严格小于左边、小于等于右边**——这保证平台期只取最左一点。
fn local_minima(values: &[f32]) -> Vec<usize> {
    if values.len() < 3 {
        return Vec::new();
    }
    let mut mins = Vec::new();
    for i in 1..values.len() - 1 {
        if values[i] < values[i - 1] && values[i] <= values[i + 1] {
            mins.push(i);
        }
    }
    mins
}

/// 合并短句。对应原库 `merge_short_sentence_spans`。
///
/// 累积到 >= `min_chars` 才输出；末尾残余并入最后一个。
fn merge_short_sentences(sentences: &[Sentence], min_chars: usize) -> Vec<Unit> {
    if sentences.is_empty() {
        return Vec::new();
    }
    if min_chars == 0 {
        return sentences
            .iter()
            .enumerate()
            .map(|(i, s)| Unit {
                text: s.text.clone(),
                original: i..i + 1,
            })
            .collect();
    }

    let mut out: Vec<Unit> = Vec::new();
    let mut pending: Option<Unit> = None;

    for (i, s) in sentences.iter().enumerate() {
        let unit = match pending.take() {
            None => Unit {
                text: s.text.clone(),
                original: i..i + 1,
            },
            Some(prev) => Unit {
                text: format!("{} {}", prev.text, s.text),
                original: prev.original.start..i + 1,
            },
        };
        if unit.text.chars().count() >= min_chars {
            out.push(unit);
        } else {
            pending = Some(unit);
        }
    }

    if let Some(rest) = pending {
        match out.last_mut() {
            Some(last) => {
                last.text = format!("{} {}", last.text, rest.text);
                last.original.end = rest.original.end;
            }
            None => out.push(rest),
        }
    }
    out
}

/// 合并相邻的短区间。本移植新增，`min_chars = 0` 时原样返回。
///
/// 规则：相邻两区间中任一个 < `min_chars`，且合并后不超 `max_chars` → 合并。
/// 只合并「小邻居」，不跨大边界——所以不会破坏局部极小找到的真实边界。
fn merge_small_spans(
    spans: Vec<std::ops::Range<usize>>,
    units: &[Unit],
    cfg: &ChunkConfig,
    min_chars: usize,
) -> Vec<std::ops::Range<usize>> {
    if min_chars == 0 || spans.len() < 2 {
        return spans;
    }
    let len = |r: &std::ops::Range<usize>| {
        join_units(&units[r.clone()])
            .chars()
            .count()
    };

    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for span in spans {
        if let Some(last) = out.last_mut() {
            let last_len = len(last);
            let span_len = len(&span);
            let small = last_len < min_chars || span_len < min_chars;
            let combined = last_len + span_len + 1;
            if small && combined <= cfg.max_chars {
                last.end = span.end;
                continue;
            }
        }
        out.push(span);
    }
    out
}

/// 把若干单元拼成文本。
fn join_units(units: &[Unit]) -> String {
    units
        .iter()
        .map(|u| u.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// 贪心装填 + overlap。对应原库 `greedy_sentence_chunk_spans`。
///
/// 用 `cfg.is_oversized`（字符 + token 双重）判断，不用裸字符数——
/// 日志类文本 token 密度高，274 字符就可能超 512 token。
fn greedy_pack(units: &[Unit], cfg: &ChunkConfig, overlap: usize) -> Vec<Segment> {
    if units.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let mut current_text = String::new();

    for (i, u) in units.iter().enumerate() {
        // 当前句本身超限：先收口，再硬切。必须在最前面判断，否则
        // 「current 非空 → candidate 超限 → 切 → push(i)」这条路径会
        // 把超长单句直接放进新段（代码块 3327 字符就是这么漏的）。
        if cfg.is_oversized(&u.text) {
            if !current.is_empty() {
                out.push(seg_from_indices(units, &current));
                current.clear();
                current_text.clear();
            }
            out.extend(hard_split_unit(u, cfg));
            continue;
        }

        if current.is_empty() {
            current.push(i);
            current_text = u.text.clone();
            continue;
        }

        let candidate = format!("{current_text} {}", u.text);
        if cfg.is_oversized(&candidate) {
            out.push(seg_from_indices(units, &current));
            current.clear();
            current_text.clear();

            if overlap > 0 {
                // 回溯时同时限制 overlap 大小和「overlap + 当前句」总长，
                // 否则 2 个 155 字符的日志行会被拼成 311 字符的超限段。
                let mut ov_start = i;
                let mut ov_text = String::new();
                while ov_start > 0 {
                    let cand = ov_start - 1;
                    let cand_text = &units[cand].text;
                    let candidate =
                        if ov_text.is_empty() { cand_text.clone() } else { format!("{cand_text} {ov_text}") };
                    if candidate.chars().count() > overlap {
                        break;
                    }
                    if cfg.is_oversized(&format!("{candidate} {}", u.text)) {
                        break;
                    }
                    ov_text = candidate;
                    ov_start = cand;
                }
                current.extend(ov_start..i);
                current_text = ov_text;
            }
            current.push(i);
            current_text = if current_text.is_empty() { u.text.clone() } else { format!("{current_text} {}", u.text) };
        } else {
            current.push(i);
            current_text = candidate;
        }
    }

    if !current.is_empty() {
        out.push(seg_from_indices(units, &current));
    }
    out
}

/// 题外话重连。对应原库 `reconnect_skip_window_spans_batch`。
async fn reconnect_asides(
    units: &[Unit],
    spans: Vec<std::ops::Range<usize>>,
    embedder: &dyn EmbeddingBackend,
    wm: &WindowMinimaConfig,
) -> Result<Vec<std::ops::Range<usize>>, ChunkError> {
    if spans.len() < 3 {
        return Ok(spans);
    }

    let mut out = Vec::new();
    let mut i = 0usize;
    while i < spans.len() {
        let mut best_end: Option<usize> = None;
        let max_gap = wm.skip_window.min(
            spans
                .len()
                .saturating_sub(i + 2),
        );

        for gap in 1..=max_gap {
            let j = i + gap + 1;
            let aside_len: usize = spans[i + 1..j]
                .iter()
                .map(|r| {
                    join_units(&units[r.clone()])
                        .chars()
                        .count()
                })
                .sum();
            if aside_len > wm.max_aside_length {
                continue;
            }
            let pair = vec![join_units(&units[spans[i].clone()]), join_units(&units[spans[j].clone()])];
            let embs = embedder
                .embed_batch(&pair)
                .await
                .map_err(|e| ChunkError::Embedding(format!("重连嵌入失败：{e}")))?;
            if embs.len() == 2 && crate::boundary::cosine(&embs[0], &embs[1]) >= wm.reconnect_threshold {
                best_end = Some(j);
            }
        }

        match best_end {
            Some(end) => {
                out.push(spans[i].start..spans[end].end);
                i = end + 1;
            }
            None => {
                out.push(spans[i].clone());
                i += 1;
            }
        }
    }
    Ok(out)
}

/// 把单元范围映射回**原始句索引范围**。
fn to_original(units: &[Unit], unit_range: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let start = units
        .get(unit_range.start)
        .map(|u| u.original.start)
        .unwrap_or(0);
    let end = units
        .get(unit_range.end.saturating_sub(1))
        .map(|u| u.original.end)
        .unwrap_or(start);
    start..end
}

fn seg_from_indices(units: &[Unit], indices: &[usize]) -> Segment {
    let unit_range = indices
        .first()
        .copied()
        .unwrap_or(0)
        ..indices
            .last()
            .map(|i| i + 1)
            .unwrap_or(0);
    make_segment(units, unit_range)
}

fn make_segment(units: &[Unit], unit_range: std::ops::Range<usize>) -> Segment {
    Segment {
        text: join_units(&units[unit_range.clone()]),
        embed_text: None,
        sentences: to_original(units, unit_range),
        embedding: Vec::new(),
        fragment: false,
    }
}

/// 单句超限时的字符硬切。对应原库「无句可切 → `chars.chunks`」的兜底，
/// 但原库只在 `split_if_too_large` 里用，本移植在 `greedy_pack` 单句分支也用。
fn hard_split_unit(u: &Unit, cfg: &ChunkConfig) -> Vec<Segment> {
    let chars: Vec<char> = u.text.chars().collect();
    chars
        .chunks(cfg.max_chars.max(1))
        .map(|c| Segment {
            text: c.iter().collect(),
            embed_text: None,
            sentences: u.original.clone(),
            embedding: Vec::new(),
            fragment: true,
        })
        .collect()
}

fn validate_shapes(embeddings: &[Vec<f32>]) -> Result<(), ChunkError> {
    let Some(first) = embeddings.first() else {
        return Ok(());
    };
    if first.is_empty() {
        return Err(ChunkError::Embedding("嵌入为空向量".into()));
    }
    let dim = first.len();
    for (i, e) in embeddings.iter().enumerate() {
        if e.len() != dim {
            return Err(ChunkError::Embedding(format!("第 {i} 个嵌入维度不一致：期望 {dim}，实际 {}", e.len())));
        }
        if e.iter().any(|v| !v.is_finite()) {
            return Err(ChunkError::Embedding(format!("第 {i} 个嵌入含非有限值")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(text: &str, start: usize) -> Sentence {
        Sentence {
            text: text.to_string(),
            start_byte: start,
            end_byte: start + text.len(),
        }
    }

    #[test]
    fn savgol_preserves_length_and_endpoints() {
        let v = vec![0.1, 0.5, 0.9, 0.5, 0.1, 0.5, 0.9];
        let s = savgol_smooth(&v);
        assert_eq!(s.len(), v.len());
        assert_eq!(s[0], v[0], "左端点应原样保留");
        assert_eq!(s[6], v[6], "右端点应原样保留");
    }

    #[test]
    fn savgol_short_input_is_identity() {
        let v = vec![0.3, 0.1, 0.9];
        assert_eq!(savgol_smooth(&v), v);
    }

    #[test]
    fn savgol_coefficients_sum_to_one() {
        let v = vec![0.7f32; 7];
        let s = savgol_smooth(&v);
        for x in &s {
            assert!((x - 0.7).abs() < 1e-6, "常数序列被改变：{x}");
        }
    }

    #[test]
    fn local_minima_finds_valley() {
        let v = vec![0.9, 0.5, 0.1, 0.5, 0.9];
        assert_eq!(local_minima(&v), vec![2]);
    }

    #[test]
    fn local_minima_plateau_takes_leftmost() {
        let v = vec![0.9, 0.5, 0.5, 0.9];
        assert_eq!(local_minima(&v), vec![1]);
    }

    #[test]
    fn local_minima_needs_three_points() {
        assert!(local_minima(&[0.5, 0.1]).is_empty());
    }

    #[test]
    fn merge_short_sentences_accumulates() {
        let s = vec![sent("短。", 0), sent("也短。", 5), sent("这句足够长了吧。", 12)];
        let m = merge_short_sentences(&s, 8);
        assert_eq!(m.len(), 1, "全部应合并成一句：{m:?}");
        assert!(m[0].text.contains("短。"));
        assert_eq!(m[0].original, 0..3, "原始索引应覆盖三句");
    }

    #[test]
    fn merge_short_sentences_keeps_long_ones() {
        let s = vec![sent("这是一句足够长的句子内容。", 0), sent("短。", 30)];
        let m = merge_short_sentences(&s, 8);
        assert_eq!(m.len(), 1, "末尾短句应并入前句");
        assert!(
            m[0].text
                .starts_with("这是一句")
        );
        assert_eq!(m[0].original, 0..2);
    }

    #[test]
    fn merge_short_sentences_preserves_all_original_indices() {
        let s: Vec<Sentence> = (0..10)
            .map(|i| sent("短句。", i * 10))
            .collect();
        let m = merge_short_sentences(&s, 8);
        let covered: usize = m
            .iter()
            .map(|u| u.original.len())
            .sum();
        assert_eq!(covered, 10, "原始索引必须无重叠无遗漏");
    }

    #[test]
    fn greedy_pack_respects_limit() {
        let cfg = ChunkConfig::default();
        let units: Vec<Unit> = (0..20)
            .map(|i| Unit {
                text: "这是用于测试贪心装填的句子，需要足够长才能触发切分。".into(),
                original: i..i + 1,
            })
            .collect();
        let segs = greedy_pack(&units, &cfg, 0);
        assert!(segs.len() > 1, "未触发切分：{} 段", segs.len());
        for seg in &segs {
            assert!(!cfg.is_oversized(&seg.text), "超限：{}", seg.text.chars().count());
        }
    }

    #[test]
    fn greedy_pack_with_overlap_produces_more_segments() {
        let cfg = ChunkConfig::default();
        // 40 句 × 26 字符 = 1040 字符，足够多段
        let units: Vec<Unit> = (0..40)
            .map(|i| Unit {
                text: "这是用于测试重叠装填的句子，需要足够长才能触发切分。".into(),
                original: i..i + 1,
            })
            .collect();
        let no_ov = greedy_pack(&units, &cfg, 0);
        let with_ov = greedy_pack(&units, &cfg, 60);
        assert!(with_ov.len() > no_ov.len(), "overlap 应产生更多段：无={}, 有={}", no_ov.len(), with_ov.len());
    }

    #[test]
    fn to_original_maps_merged_units() {
        let units = vec![
            Unit {
                text: "a b".into(),
                original: 0..2,
            },
            Unit {
                text: "c".into(),
                original: 2..3,
            },
        ];
        assert_eq!(to_original(&units, 0..2), 0..3);
        assert_eq!(to_original(&units, 1..2), 2..3);
    }
}
