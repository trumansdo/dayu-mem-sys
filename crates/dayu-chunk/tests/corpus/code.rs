//! 语义合并与长度截断。
//!
//! 流程：句级嵌入 → 边界检测 → 切段 → 合回 → 截断超长。
//!
//! 为什么切完还要合：边界检测是局部的（相邻两句），连续三个短句各自主题不同
//! 但整体属于同一件事时，会被切成三段。合并阶段用**段级嵌入**重新看整体相似度，
//! 把「切过头」的段合回去。
//!
//! 段的嵌入用句嵌入的归一化均值，不重新调嵌入后端：
//! - 重新嵌入成本高（一次网络/推理往返）
//! - 均值和「把这几个句子拼起来再嵌入」在语义重心上一致
//! - 与大禹球嵌入的 EMA 语义同源

use crate::boundary::{cosine, detect_boundaries};
use crate::config::ChunkConfig;
use crate::sentence::Sentence;

/// 一个切分结果：连续的若干句，带自己的嵌入。
#[derive(Debug, Clone)]
pub struct Segment {
    /// 句子用空格连接后的文本。
    pub text: String,
    /// 在句子列表中的范围（左闭右开）。
    pub sentences: std::ops::Range<usize>,
    /// 段的嵌入（句嵌入的归一化均值）。
    pub embedding: Vec<f32>,
}

impl Segment {
    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }
}

/// 完整流程：边界检测 → 切段 → 合并 → 截断。
///
/// `sentences` 与 `embeddings` 必须等长且一一对应；不等长时按较短的一侧处理，
/// 不 panic（调用方可能刚拿到部分嵌入）。
pub fn build_segments(
    sentences: &[Sentence],
    embeddings: &[Vec<f32>],
    cfg: &ChunkConfig,
) -> Vec<Segment> {
    let n = sentences.len().min(embeddings.len());
    if n == 0 {
        return Vec::new();
    }

    let sentences = &sentences[..n];
    let embeddings = &embeddings[..n];

    let cuts = detect_boundaries(embeddings, cfg.theta_break);
    let segments = cut_to_segments(sentences, embeddings, &cuts);
    let merged = merge_adjacent(segments, cfg);
    split_oversized(merged, sentences, embeddings, cfg)
}

/// 按切点把句子分组。
fn cut_to_segments(
    sentences: &[Sentence],
    embeddings: &[Vec<f32>],
    cuts: &[usize],
) -> Vec<Segment> {
    let n = sentences.len();
    let mut out = Vec::with_capacity(cuts.len() + 1);
    let mut start = 0usize;

    for &cut in cuts.iter().chain(std::iter::once(&n)) {
        let end = cut.min(n);
        if end > start {
            out.push(make_segment(sentences, embeddings, start..end));
        }
        start = end;
    }
    out
}

/// 相邻段余弦高于阈值时合回。
///
/// 只做一遍：合并后嵌入变了，再做第二遍会连锁吞并整段文本。
/// 若一遍不够，说明 `theta_merge` 定得太高——那是配置问题，不是算法问题。
///
/// 合并后仍须在上限内：两段都很长时即使余弦高也不能合，否则又超 300 字符。
fn merge_adjacent(mut segments: Vec<Segment>, cfg: &ChunkConfig) -> Vec<Segment> {
    if segments.len() <= 1 {
        return segments;
    }

    let mut out: Vec<Segment> = Vec::with_capacity(segments.len());
    for seg in segments.drain(..) {
        let Some(prev) = out.last_mut() else {
            out.push(seg);
            continue;
        };

        let similar = cosine(&prev.embedding, &seg.embedding) > cfg.theta_merge;

        if similar && cfg.can_combine(&prev.text, &seg.text) {
            let start = prev.sentences.start;
            let end = seg.sentences.end;
            prev.text = format!("{} {}", prev.text, seg.text);
            prev.sentences = start..end;
            // 合并后重算嵌入：两段的均值，而不是继续沿用 prev 的。
            prev.embedding = mean_embedding(&[&prev.embedding, &seg.embedding]);
        } else {
            out.push(seg);
        }
    }

    out
}

/// 超长段在最近的句边界切开。
///
/// 判定同时看字符数与 token 数：任一超限就切。
/// 单句就超长时无法再切（句已是最小语义单位），保留超长段——调用方应从
/// `cfg.is_oversized(&seg.text)` 判断并自行降级（如转 D4 索引）。
fn split_oversized(
    segments: Vec<Segment>,
    sentences: &[Sentence],
    embeddings: &[Vec<f32>],
    cfg: &ChunkConfig,
) -> Vec<Segment> {
    let mut out = Vec::with_capacity(segments.len());

    for seg in segments {
        if !cfg.is_oversized(&seg.text) {
            out.push(seg);
            continue;
        }

        let mut start = seg.sentences.start;
        let mut buf = String::new();

        for i in seg.sentences.clone() {
            let piece = &sentences[i].text;
            let candidate = if buf.is_empty() {
                piece.clone()
            } else {
                format!("{buf} {piece}")
            };

            if !buf.is_empty() && cfg.is_oversized(&candidate) {
                out.push(make_segment(sentences, embeddings, start..i));
                start = i;
                buf = piece.clone();
            } else {
                buf = candidate;
            }
        }

        if start < seg.sentences.end {
            out.push(make_segment(sentences, embeddings, start..seg.sentences.end));
        }
    }

    out
}

/// 由句子范围构造 `Segment`。
fn make_segment(
    sentences: &[Sentence],
    embeddings: &[Vec<f32>],
    range: std::ops::Range<usize>,
) -> Segment {
    debug_assert!(range.start < range.end && range.end <= sentences.len());

    let text = sentences[range.clone()]
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");

    let embs: Vec<&Vec<f32>> = embeddings[range.clone()].iter().collect();

    Segment {
        text,
        sentences: range,
        embedding: mean_embedding(&embs),
    }
}

/// 多个向量的归一化均值。空输入返回空向量；全零输入返回零向量。
fn mean_embedding(vectors: &[&Vec<f32>]) -> Vec<f32> {
    let Some(first) = vectors.first() else {
        return Vec::new();
    };
    let dim = first.len();
    let mut acc = vec![0.0f32; dim];

    for v in vectors {
        if v.len() != dim {
            continue;
        }
        for (a, x) in acc.iter_mut().zip(v.iter()) {
            *a += x;
        }
    }

    let norm = acc.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for a in acc.iter_mut() {
            *a /= norm;
        }
    }
    acc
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

    fn unit(dim: usize, i: usize) -> Vec<f32> {
        let mut v = vec![0.0; dim];
        v[i] = 1.0;
        v
    }

    fn cfg() -> ChunkConfig {
        ChunkConfig::default()
    }

    #[test]
    fn empty_input_returns_empty() {
        assert!(build_segments(&[], &[], &cfg()).is_empty());
    }

    #[test]
    fn single_sentence_is_one_segment() {
        let s = vec![sent("这是一句话。", 0)];
        let e = vec![unit(4, 0)];
        let segs = build_segments(&s, &e, &cfg());
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].text, "这是一句话。");
    }

    #[test]
    fn topic_switch_produces_two_segments() {
        let s: Vec<Sentence> = (0..6).map(|i| sent(&format!("句子{i}。"), i * 20)).collect();
        let mut e: Vec<Vec<f32>> = (0..3).map(|_| unit(4, 0)).collect();
        e.extend((0..3).map(|_| unit(4, 1)));

        let segs = build_segments(&s, &e, &cfg());
        assert_eq!(segs.len(), 2, "话题切换未切成两段：{:?}", segs);
        assert_eq!(segs[0].sentences, 0..3);
        assert_eq!(segs[1].sentences, 3..6);
    }

    #[test]
    fn similar_neighbors_are_merged_back() {
        // 6 句同方向，边界检测不切，合并也不动 → 1 段
        let s: Vec<Sentence> = (0..6).map(|i| sent(&format!("句子{i}。"), i * 20)).collect();
        let e: Vec<Vec<f32>> = (0..6).map(|_| unit(4, 0)).collect();
        let segs = build_segments(&s, &e, &cfg());
        assert_eq!(segs.len(), 1);
    }

    #[test]
    fn oversized_segment_is_split_at_sentence_boundary() {
        // 每句约 20 字符 × 40 句 = 800 字符 > max_chars 300
        let s: Vec<Sentence> = (0..40)
            .map(|i| sent(&format!("这是第{i:02}句用于测试长度截断的句子。"), i * 60))
            .collect();
        let e: Vec<Vec<f32>> = (0..40).map(|_| unit(4, 0)).collect();

        let segs = build_segments(&s, &e, &cfg());
        assert!(segs.len() > 1, "超长段未切分");
        for seg in &segs {
            assert!(
                !cfg().is_oversized(&seg.text),
                "段超限：{} 字符",
                seg.char_len()
            );
        }
    }

    #[test]
    fn segments_cover_all_sentences_without_gap() {
        let s: Vec<Sentence> = (0..10).map(|i| sent(&format!("句子{i}。"), i * 20)).collect();
        let mut e: Vec<Vec<f32>> = (0..4).map(|_| unit(4, 0)).collect();
        e.extend((0..3).map(|_| unit(4, 1)));
        e.extend((0..3).map(|_| unit(4, 2)));

        let segs = build_segments(&s, &e, &cfg());
        let mut cursor = 0;
        for seg in &segs {
            assert_eq!(seg.sentences.start, cursor, "段间有空隙");
            cursor = seg.sentences.end;
        }
        assert_eq!(cursor, s.len(), "末段未覆盖到结尾");
    }

    #[test]
    fn mean_embedding_is_normalized() {
        let a = vec![1.0, 0.0];
        let b = vec![1.0, 0.0];
        let m = mean_embedding(&[&a, &b]);
        let norm = m.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5, "均值未归一化，norm={norm}");
    }

    #[test]
    fn mean_embedding_handles_zero_vectors() {
        let z = vec![0.0, 0.0];
        let m = mean_embedding(&[&z, &z]);
        assert_eq!(m, vec![0.0, 0.0], "零向量应返回零向量而不是 NaN");
    }
}
