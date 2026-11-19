//! `chunkshop-rs 1.0.0-rc6` 的 `SemanticChunker` 完整移植。
//!
//! 原实现在 `src/chunker.rs:990-1080`（`impl SemanticChunker` 的 `chunk` 方法）
//! 与 `src/chunker.rs:1474-1501`（`merge_small_spans`）、
//! `src/chunker.rs:1451-1472`（`percentile_linear`）。
//!
//! # 算法
//!
//! ```text
//! 1. 切句
//! 2. 每句嵌入
//! 3. distances[i] = 1 - cos(e[i], e[i+1])      ← 余弦距离，不是相似度
//! 4. threshold = percentile_linear(distances, 95)
//! 5. breakpoints = [i | distances[i] >= threshold]
//! 6. spans = 按 breakpoints 切
//! 7. merge_small_spans(spans, min_sentences)   ← 小段向前合并
//! 8. 每 span 拼 body，超 max_chars 按句装填，无句则字符硬切
//! ```
//!
//! # 与自写实现的差异
//!
//! | 环节 | 本项目 `boundary.rs` | 本移植 |
//! |:--|:--|:--|
//! | 阈值 | 绝对 `cos < θ` | **P95 百分位** |
//! | 平滑 | 3 句滑动平均 | **无** |
//! | 最小段 | 无 | `min_sentences` |
//! | 超长兜底 | 无 | **字符硬切** |
//!
//! # 已知退化
//!
//! `percentile_linear(distances, 95)` 在句子数少时（< ~40）阈值接近最大值，
//! 会导致「几乎所有位置都 ≥ 阈值」→ 每句一段 → `merge_small_spans` 再全部
//! 合并回 1 段。这是原库的行为，本移植**如实保留**，不做修补——修补会掩盖
//! 对比实验的真实结论。

use crate::config::ChunkConfig;
use crate::error::ChunkError;
use crate::merge::{Segment, mean_embedding};
use crate::sentence::Sentence;

/// 默认百分位。对应 `chunkshop-rs` 的 `default_breakpoint_percentile() = 95`。
pub const DEFAULT_PERCENTILE: u32 = 95;

/// 默认最小句数。对应 `chunkshop-rs` 的 `default_min_sents_per_chunk()`。
pub const DEFAULT_MIN_SENTENCES: usize = 3;

/// 按 chunkshop-rs 的 `SemanticChunker` 切分。
///
/// `embeddings` 必须与 `sentences` 一一对应（调用方负责嵌入）。
pub fn split_by_percentile(
    sentences: &[Sentence],
    embeddings: &[Vec<f32>],
    cfg: &ChunkConfig,
    percentile: u32,
    min_sentences: usize,
) -> Result<Vec<Segment>, ChunkError> {
    let n = sentences
        .len()
        .min(embeddings.len());
    if n == 0 {
        return Ok(Vec::new());
    }
    let sentences = &sentences[..n];
    let embeddings = &embeddings[..n];

    if !(1..100).contains(&percentile) {
        return Err(ChunkError::Config(format!("percentile 必须在 [1, 99]，实际 {percentile}")));
    }

    // 单句无法切分：整句按 max_chars 硬切。
    if n == 1 {
        return Ok(hard_split(sentences, embeddings, 0..1, cfg));
    }

    // ③ 余弦距离
    let distances: Vec<f32> = embeddings
        .windows(2)
        .map(|pair| 1.0 - cosine(&pair[0], &pair[1]))
        .collect();

    // ④ P95 百分位阈值
    let threshold = percentile_linear(&distances, percentile);

    // ⑤ 断点：距离 >= 阈值
    let breakpoints: Vec<usize> = distances
        .iter()
        .enumerate()
        .filter_map(|(i, &d)| if d >= threshold { Some(i) } else { None })
        .collect();

    // ⑥ 转成 span
    let mut starts: Vec<usize> = vec![0];
    for &bp in &breakpoints {
        starts.push(bp + 1);
    }
    let mut spans: Vec<std::ops::Range<usize>> = Vec::with_capacity(starts.len());
    for i in 0..starts.len() {
        let s = starts[i];
        let e = starts
            .get(i + 1)
            .copied()
            .unwrap_or(n);
        if s < e {
            spans.push(s..e);
        }
    }

    // ⑦ 小段合并
    let spans = merge_small_spans(spans, min_sentences);

    // ⑧ 拼 body + 超长兜底
    let mut out = Vec::new();
    for span in spans {
        out.extend(pack_span(sentences, embeddings, span, cfg));
    }
    Ok(out)
}

/// numpy.percentile 的线性插值版本。对应 `chunkshop-rs` 的 `percentile_linear`。
fn percentile_linear(values: &[f32], p: u32) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| {
        a.partial_cmp(b)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let n = sorted.len();
    if n == 1 {
        return sorted[0];
    }
    let idx = (n as f64 - 1.0) * (p as f64) / 100.0;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    if lo == hi {
        return sorted[lo];
    }
    let frac = (idx - lo as f64) as f32;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

/// 小段向前合并。对应 `chunkshop-rs` 的 `merge_small_spans`。
///
/// 顺序：正向前合并 → 首段太小则拉入第二段 → 末段太小则并入前一段。
fn merge_small_spans(spans: Vec<std::ops::Range<usize>>, min: usize) -> Vec<std::ops::Range<usize>> {
    if spans.is_empty() || min == 0 {
        return spans;
    }
    let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
    for span in spans {
        if let Some(last) = merged
            .last_mut()
            .filter(|_| span.len() < min)
        {
            last.end = span.end;
            continue;
        }
        merged.push(span);
    }

    if merged.len() > 1 && merged[0].len() < min {
        merged[0].end = merged[1].end;
        merged.remove(1);
    }
    if merged.len() > 1 {
        let last = merged.len() - 1;
        if merged[last].len() < min {
            merged[last - 1].end = merged[last].end;
            merged.pop();
        }
    }
    merged
}

/// 一个 span 内按 `max_chars` 装填；单句超长则字符硬切。
fn pack_span(
    sentences: &[Sentence],
    embeddings: &[Vec<f32>],
    span: std::ops::Range<usize>,
    cfg: &ChunkConfig,
) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut start = span.start;

    for i in span.clone() {
        // 单句超长：先收口前面的，再硬切这一句。
        if cfg.is_oversized(&sentences[i].text) {
            if start < i {
                out.push(make_segment(sentences, embeddings, start..i));
            }
            out.extend(hard_split(sentences, embeddings, i..i + 1, cfg));
            start = i + 1;
            continue;
        }

        // 加上这一句会超限：收口。
        if start < i {
            let candidate: String = sentences[start..=i]
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            if cfg.is_oversized(&candidate) {
                out.push(make_segment(sentences, embeddings, start..i));
                start = i;
            }
        }
    }

    if start < span.end {
        out.push(make_segment(sentences, embeddings, start..span.end));
    }
    out
}

/// 按字符硬切。对应 `chunkshop-rs` 的 `split_if_too_large` 里
/// 「无句可切 → `chars.chunks(max_chunk_chars)`」分支。
///
/// 切出来的片段沿用原句嵌入。
fn hard_split(
    sentences: &[Sentence],
    embeddings: &[Vec<f32>],
    span: std::ops::Range<usize>,
    cfg: &ChunkConfig,
) -> Vec<Segment> {
    let text: String = sentences[span.clone()]
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");

    if !cfg.is_oversized(&text) {
        return vec![make_segment(sentences, embeddings, span)];
    }

    let embs: Vec<&Vec<f32>> = embeddings[span.clone()]
        .iter()
        .collect();
    let embedding = mean_embedding(&embs);

    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    for chunk in chars.chunks(cfg.max_chars.max(1)) {
        out.push(Segment {
            text: chunk.iter().collect(),
            embed_text: None,
            sentences: span.clone(),
            embedding: embedding.clone(),
            fragment: true,
        });
    }
    out
}

fn make_segment(sentences: &[Sentence], embeddings: &[Vec<f32>], span: std::ops::Range<usize>) -> Segment {
    let text = sentences[span.clone()]
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let embs: Vec<&Vec<f32>> = embeddings[span.clone()]
        .iter()
        .collect();
    Segment {
        text,
        embed_text: None,
        sentences: span,
        embedding: mean_embedding(&embs),
        fragment: false,
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    crate::boundary::cosine(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(text: &str) -> Sentence {
        Sentence {
            text: text.to_string(),
            start_byte: 0,
            end_byte: text.len(),
        }
    }

    fn unit(dim: usize, i: usize) -> Vec<f32> {
        let mut v = vec![0.0; dim];
        v[i] = 1.0;
        v
    }

    fn cfg() -> ChunkConfig {
        ChunkConfig::default()
    }

    #[test]
    fn percentile_matches_numpy() {
        // numpy.percentile([1,2,3,4,5], 95) = 4.8
        assert!((percentile_linear(&[1.0, 2.0, 3.0, 4.0, 5.0], 95) - 4.8).abs() < 1e-5);
        // numpy.percentile([1,2,3,4], 50) = 2.5
        assert!((percentile_linear(&[1.0, 2.0, 3.0, 4.0], 50) - 2.5).abs() < 1e-5);
        assert_eq!(percentile_linear(&[7.0], 95), 7.0);
        assert_eq!(percentile_linear(&[], 95), 0.0);
    }

    #[test]
    fn merge_small_spans_forward() {
        // [0..5)=5, [5..6)=1(too small), [6..10)=4 → 前向合并
        let m = merge_small_spans(vec![0..5, 5..6, 6..10], 3);
        assert_eq!(m, vec![0..6, 6..10]);
    }

    #[test]
    fn merge_small_spans_pulls_second_into_first() {
        // 首段 1 < 3 → 拉入第二段
        let m = merge_small_spans(vec![0..1, 1..6, 6..10], 3);
        assert_eq!(m, vec![0..6, 6..10]);
    }

    #[test]
    fn merge_small_spans_back_merges_last() {
        // 末段 1 < 3 → 并入前一段
        let m = merge_small_spans(vec![0..5, 5..10, 10..11], 3);
        assert_eq!(m, vec![0..5, 5..11]);
    }

    #[test]
    fn empty_input_is_empty() {
        assert!(
            split_by_percentile(&[], &[], &cfg(), 95, 3)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn single_sentence_is_one_segment() {
        let s = vec![sent("只有一句话。")];
        let e = vec![unit(4, 0)];
        let segs = split_by_percentile(&s, &e, &cfg(), 95, 3).unwrap();
        assert_eq!(segs.len(), 1);
    }

    #[test]
    fn distinct_topics_produce_multiple_segments() {
        // 12 句：每 3 句一个方向，共 4 个方向
        let s: Vec<Sentence> = (0..12)
            .map(|i| sent(&format!("句子{i}。")))
            .collect();
        let mut e: Vec<Vec<f32>> = Vec::new();
        for dir in 0..4 {
            for _ in 0..3 {
                e.push(unit(4, dir));
            }
        }
        let segs = split_by_percentile(&s, &e, &cfg(), 95, 1).unwrap();
        assert!(segs.len() >= 2, "明显的话题切换未切：{:?}", segs.len());
    }

    #[test]
    fn invalid_percentile_is_rejected() {
        let s = vec![sent("a。"), sent("b。")];
        let e = vec![unit(4, 0), unit(4, 1)];
        assert!(split_by_percentile(&s, &e, &cfg(), 0, 1).is_err());
        assert!(split_by_percentile(&s, &e, &cfg(), 100, 1).is_err());
    }

    #[test]
    fn oversized_sentence_is_hard_split() {
        let long = "字".repeat(800);
        let s = vec![sent(&long)];
        let e = vec![unit(4, 0)];
        let segs = split_by_percentile(&s, &e, &cfg(), 95, 1).unwrap();
        assert!(segs.len() > 1, "超长单句未硬切");
        for seg in &segs {
            assert!(!cfg().is_oversized(&seg.text), "硬切后仍超限");
        }
    }
}
