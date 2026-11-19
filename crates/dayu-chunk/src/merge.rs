//! 语义边界分组 + 组内长度装填。
//!
//! # 为什么不是「密集边界 + 合并」
//!
//! 早期实现是「用 `theta_break` 密集切段，再把相似段合回来」。实测（2026-11-14，
//! bge-m3，4 类语料）证明这条路走不通：
//!
//! | 语料 | 密集边界+合并 | text-splitter（纯长度） |
//! |:--|--:|--:|
//! | 对话 | 5 段 / 段内聚度 60% / 段长 213 | 4 段 / 段内聚度 100% / 段长 267 |
//! | 文档 | 5 段 / 段内聚度 80% / 段长 245 | 5 段 / 段内聚度 100% / 段长 244 |
//! | 代码 | 23 段 / 段内聚度 87% / 段长 372 | 38 段 / 段内聚度 95% / 段长 220 |
//!
//! 合并阶段的 `theta_merge` / `merge_cohesion` 两个门都几乎不起作用——真正的
//! 约束是 300 字符上限和句子粒度。切碎再合，等于用两次有损操作换一次无损操作。
//!
//! # 当前架构
//!
//! ```text
//! 句子嵌入 → 语义边界（稀疏，theta_break 低）→ 大区间
//!          → 每个大区间内按 max_chars 贪心装填 → 段
//! ```
//!
//! 语义边界在这里是**硬约束**：装填不跨区间。它的价值是「不让两件不同的事
//! 装进同一段」，而不是「决定每段多长」。长度由 `max_chars` 决定。

use crate::boundary::{cohesion, detect_boundaries};
use crate::config::ChunkConfig;
use crate::sentence::Sentence;

/// 一个切分结果：连续的若干句，带自己的嵌入。
#[derive(Debug, Clone)]
pub struct Segment {
    /// 句子用空格连接后的文本。
    pub text: String,
    /// 嵌入用文本。`None` 表示与 `text` 相同。
    ///
    /// 开了 `overlap_chars` 后，这里是「上一段尾部 N 字符 + 本段文本」。
    /// 与 `text` 分离的原因：
    /// 1. `text` 要满足 `max_chars` 不变量（存进内容列表、渲染注入）；
    /// 2. overlap 后的文本必然变长，只能用于嵌入（模型窗口比 `max_chars` 宽）。
    pub embed_text: Option<String>,
    /// 在句子列表中的范围（左闭右开）。
    pub sentences: std::ops::Range<usize>,
    /// 段的嵌入（句嵌入的归一化均值）。
    ///
    /// [`Segment::fragment`] 为 `true` 时，这里存的是**原句**的嵌入，
    /// 不是切片自己的语义——切片是长度控制产物，没有独立嵌入。
    pub embedding: Vec<f32>,
    /// 是否是超长句被切开后的碎片。
    ///
    /// 碎片的嵌入沿用原句，所以相邻碎片之间的余弦恒为 1.0。下游算
    /// 「段间区分度」这类指标时必须跳过碎片对，否则指标会被系统性拉低。
    pub fragment: bool,
}

impl Segment {
    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    /// 嵌入用文本：有 overlap 时是「上段尾 + 本段」，否则同 `text`。
    pub fn embed_input(&self) -> &str {
        self.embed_text
            .as_deref()
            .unwrap_or(&self.text)
    }
}

/// 完整流程：语义边界分组 → 组内按长度装填。
///
/// `sentences` 与 `embeddings` 必须等长且一一对应；不等长时按较短的一侧处理，
/// 不 panic（调用方可能刚拿到部分嵌入）。
pub fn build_segments(sentences: &[Sentence], embeddings: &[Vec<f32>], cfg: &ChunkConfig) -> Vec<Segment> {
    let n = sentences
        .len()
        .min(embeddings.len());
    if n == 0 {
        return Vec::new();
    }
    let cuts = detect_boundaries(&embeddings[..n], cfg.theta_break);
    build_segments_from_cuts(sentences, embeddings, &cuts, cfg)
}

/// 用外部给定的切点构造段。
///
/// `cuts` 语义与 [`detect_boundaries`] 一致：`cut` 表示「区间在句 `cut` 处结束」，
/// 即切点在句 `cut-1` 之后。这让调用方可以先按任意策略（绝对阈值 / z-score /
/// 百分位）算边界，再复用同一套装填逻辑。
pub fn build_segments_from_cuts(
    sentences: &[Sentence],
    embeddings: &[Vec<f32>],
    cuts: &[usize],
    cfg: &ChunkConfig,
) -> Vec<Segment> {
    let n = sentences
        .len()
        .min(embeddings.len());
    if n == 0 {
        return Vec::new();
    }

    let sentences = &sentences[..n];
    let embeddings = &embeddings[..n];

    let mut out = Vec::with_capacity(cuts.len() + 1);
    let mut start = 0usize;
    for &cut in cuts
        .iter()
        .chain(std::iter::once(&n))
    {
        let end = cut.min(n);
        if end > start {
            out.extend(pack_range(sentences, embeddings, start..end, cfg));
        }
        start = end;
    }
    apply_overlap(&mut out, cfg.overlap_chars);
    out
}

/// 给每个非首段前置上一段尾部 `chars` 个字符，写入 `embed_text`。
///
/// 只影响嵌入，不改 `text`：`text` 必须满足 `max_chars` 不变量。
fn apply_overlap(segments: &mut [Segment], chars: usize) {
    if chars == 0 || segments.len() < 2 {
        return;
    }
    for i in 1..segments.len() {
        let prev: Vec<char> = segments[i - 1]
            .text
            .chars()
            .collect();
        let from = prev.len().saturating_sub(chars);
        if from == prev.len() {
            continue;
        }
        let tail: String = prev[from..].iter().collect();
        segments[i].embed_text = Some(format!("{tail}{}", segments[i].text));
    }
}

/// 在一个语义区间内按 `max_chars` 贪心装填。
///
/// 不跨区间——这是语义边界作为硬约束的体现。
///
/// 单句超长时按行切（典型：代码块被当成一个不可切单元）。单行也超长时
/// 保留原样并返回——产生非法碎片比超限更糟。
fn pack_range(
    sentences: &[Sentence],
    embeddings: &[Vec<f32>],
    range: std::ops::Range<usize>,
    cfg: &ChunkConfig,
) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut start = range.start;
    let mut buf = String::new();

    for i in range.clone() {
        let piece = &sentences[i].text;

        // 单句本身超限：先收口当前 buf，再切这一句。
        //
        // 必须放在「装不下」判断之前。否则当超长句出现在区间中间时，
        // 「装不下」分支会把 `buf` 换成它然后 `continue`，下一轮再被
        // `make_segment(start..i)` 原样收进段里——超限段就是这么来的。
        if cfg.is_oversized(piece) {
            if !buf.is_empty() {
                out.push(make_segment(sentences, embeddings, start..i));
                buf.clear();
            }
            out.extend(split_long_sentence(sentences, embeddings, i, cfg));
            start = i + 1;
            continue;
        }

        let candidate = if buf.is_empty() { piece.clone() } else { format!("{buf} {piece}") };

        // 装不下了：先收口，再从这一句重新开始装。
        if !buf.is_empty() && cfg.is_oversized(&candidate) {
            out.push(make_segment(sentences, embeddings, start..i));
            start = i;
            buf = piece.clone();
            continue;
        }

        buf = candidate;
    }

    if start < range.end {
        out.push(make_segment(sentences, embeddings, start..range.end));
    }

    out
}

/// 单句超长时按行切。
///
/// 切出来的行沿用原句嵌入：单句内的行没有独立嵌入，均值也无从谈起。
/// 这是有意的近似——切出来的行只用于长度控制，语义仍由原句嵌入代表。
fn split_long_sentence(sentences: &[Sentence], embeddings: &[Vec<f32>], idx: usize, cfg: &ChunkConfig) -> Vec<Segment> {
    let text = &sentences[idx].text;
    let lines: Vec<&str> = text.lines().collect();
    let embedding = embeddings
        .get(idx)
        .cloned()
        .unwrap_or_default();

    // 单行超长：先试次级标点/连词，实在没切点才硬切。
    //
    // 中医典籍的「气味辛温无毒主治…」经常 200+ 字才一个句号，
    // 硬切会把药性和它的主治拦腰截断；逗号切分能保住语义单元。
    if lines.len() < 2 {
        return match split_by_secondary(text, cfg, idx, &embedding) {
            Some(parts) => parts,
            None => split_by_chars(text, cfg, idx, embedding),
        };
    }

    // 表格：按行切，但每段重复表头。否则后半截表格没有列名，
    // 单看「| 甘草 | 甘平 |」不知道每列是什么。
    if let Some(parts) = split_table_rows(&lines, cfg, idx, &embedding) {
        return parts;
    }

    let mut out = Vec::new();
    let mut buf = String::new();

    for line in lines {
        let candidate = if buf.is_empty() { line.to_string() } else { format!("{buf}\n{line}") };
        if !buf.is_empty() && cfg.is_oversized(&candidate) {
            out.push(Segment {
                text: buf,
                sentences: idx..idx + 1,
                embedding: embedding.clone(),
                fragment: true,
                embed_text: None,
            });
            buf = line.to_string();
        } else {
            buf = candidate;
        }
    }
    if !buf.is_empty() {
        out.push(Segment {
            text: buf,
            sentences: idx..idx + 1,
            embedding: embedding.clone(),
            fragment: true,
            embed_text: None,
        });
    }

    // 按行切完仍是单段（某一行自己就超长），字符兜底。
    if out.len() < 2 {
        return split_by_chars(text, cfg, idx, embedding);
    }
    out
}

/// 表格超长时按行切，每段前置表头（前两行：列名行 + 分隔行）。
///
/// 返回 `None` 表示「不适用」：不是表格、行数不够、或表头自己就超限。
/// 调用方应继续走普通按行装填。
fn split_table_rows(lines: &[&str], cfg: &ChunkConfig, idx: usize, embedding: &[f32]) -> Option<Vec<Segment>> {
    // 至少要有：列名行 + 分隔行 + 一行数据。
    if lines.len() < 3
        || !lines[0]
            .trim_start()
            .starts_with('|')
    {
        return None;
    }

    let header = format!("{}\n{}", lines[0], lines[1]);
    if cfg.is_oversized(&header) {
        return None;
    }

    let mut out = Vec::new();
    let mut buf = header.clone();

    for line in &lines[2..] {
        let candidate = format!("{buf}\n{line}");
        if cfg.is_oversized(&candidate) {
            out.push(Segment {
                text: std::mem::replace(&mut buf, format!("{header}\n{line}")),
                embed_text: None,
                sentences: idx..idx + 1,
                embedding: embedding.to_vec(),
                fragment: true,
            });
        } else {
            buf = candidate;
        }
    }

    if !buf.is_empty() {
        out.push(Segment {
            text: buf,
            embed_text: None,
            sentences: idx..idx + 1,
            embedding: embedding.to_vec(),
            fragment: true,
        });
    }

    Some(out)
}

/// 次级切分标点，按优先级从高到低。
///
/// 它们不是句界（句界由 `delimiters` 决定），但当一句话太长必须切时，
/// 在这些位置切比硬切破坏小得多。
const SECONDARY_PUNCT: &[char] = &['，', '、', '：', '；', ','];

/// 连词。在它们**之前**切分，比在字中间切断更保语义。
const CONJUNCTIONS: &[char] = &['而', '则', '故', '若', '且', '然', '乃', '但', '又'];

/// 在 `text` 的前 `limit_chars` 个字符内找次级切点，返回字节偏移。
///
/// 优先标点（切在标点之后，标点归前段），其次连词（切在连词之前）。
/// 都没有返回 `None`，由调用方硬切兜底。
fn find_secondary_cut(text: &str, cfg: &ChunkConfig) -> Option<usize> {
    let mut best: Option<usize> = None;

    for (i, (byte, ch)) in text.char_indices().enumerate() {
        // 切点最多落在 max_chars 处，再往后必然超字符上限。
        if i > cfg.max_chars {
            break;
        }
        let cand = if SECONDARY_PUNCT.contains(&ch) {
            Some(byte + ch.len_utf8())
        } else if i > 0 && CONJUNCTIONS.contains(&ch) {
            Some(byte)
        } else {
            None
        };
        // 「合格」= 切出来的前缀不超限。只看字符位置不够，
        // `max_tokens` 可能比 `max_chars` 更紧（日志 JSON 的英文逗号踩过这个坑）。
        if let Some(c) = cand
            && c > 0
            && !cfg.is_oversized(&text[..c])
        {
            best = Some(c);
        }
    }

    best
}

/// 按次级标点/连词切超长单句。
///
/// 返回 `None` 表示全文找不到任何切点（如无标点的长数字串），
/// 调用方应退回 [`split_by_chars`]。
///
/// 切出来的每片沿用原句嵌入，理由同按行切。
fn split_by_secondary(text: &str, cfg: &ChunkConfig, idx: usize, embedding: &[f32]) -> Option<Vec<Segment>> {
    let mut out = Vec::new();
    let mut rest = text;

    while cfg.is_oversized(rest) {
        let cut = find_secondary_cut(rest, cfg)?;
        out.push(Segment {
            text: rest[..cut].to_string(),
            sentences: idx..idx + 1,
            embedding: embedding.to_vec(),
            fragment: true,
            embed_text: None,
        });
        rest = &rest[cut..];
    }

    if !rest.is_empty() {
        out.push(Segment {
            text: rest.to_string(),
            sentences: idx..idx + 1,
            embedding: embedding.to_vec(),
            fragment: true,
            embed_text: None,
        });
    }

    Some(out)
}

/// 按字符硬切超长单行。
///
/// 只在 [`split_long_sentence`] 遇到「没有换行可切」时调用。切出来的每片
/// 都沿用原句嵌入——理由同按行切：片内没有独立嵌入，语义由原句代表。
///
/// 逐字符累加再判断 `is_oversized`，保证不切破 UTF-8 边界，也不会产生
/// 超过 `max_chars` / `max_tokens` 的片段。
fn split_by_chars(text: &str, cfg: &ChunkConfig, idx: usize, embedding: Vec<f32>) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut buf = String::new();

    for ch in text.chars() {
        buf.push(ch);
        if cfg.is_oversized(&buf) {
            // 当前字符让 buf 超限：收回它，把 buf 收口，再用它开新片。
            buf.pop();
            if !buf.is_empty() {
                out.push(Segment {
                    text: std::mem::take(&mut buf),
                    sentences: idx..idx + 1,
                    embedding: embedding.clone(),
                    fragment: true,
                    embed_text: None,
                });
            }
            buf.push(ch);
        }
    }

    if !buf.is_empty() {
        out.push(Segment {
            text: buf,
            sentences: idx..idx + 1,
            embedding,
            fragment: true,
            embed_text: None,
        });
    }

    out
}

/// 由句子范围构造 `Segment`。
fn make_segment(sentences: &[Sentence], embeddings: &[Vec<f32>], range: std::ops::Range<usize>) -> Segment {
    debug_assert!(range.start < range.end && range.end <= sentences.len());

    let text = sentences[range.clone()]
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");

    let embs: Vec<&Vec<f32>> = embeddings[range.clone()]
        .iter()
        .collect();

    Segment {
        text,
        embed_text: None,
        sentences: range,
        embedding: mean_embedding(&embs),
        fragment: false,
    }
}

/// 多个向量的归一化均值。空输入返回空向量；全零输入返回零向量。
pub(crate) fn mean_embedding(vectors: &[&Vec<f32>]) -> Vec<f32> {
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

    let norm = acc
        .iter()
        .map(|x| x * x)
        .sum::<f32>()
        .sqrt();
    if norm > 0.0 {
        for a in acc.iter_mut() {
            *a /= norm;
        }
    }
    acc
}

/// 段内聚度。供上层做 段内聚度 观测，不参与切分决策。
pub fn segment_cohesion(seg: &Segment, embeddings: &[Vec<f32>]) -> f32 {
    cohesion(&embeddings[seg.sentences.clone()])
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
    fn topic_switch_is_not_crossed_when_boundary_enabled() {
        // 6 句：前 3 句方向 A，后 3 句方向 B。开启语义边界时装填不能跨过 3。
        let s: Vec<Sentence> = (0..6)
            .map(|i| sent(&format!("句子{i}。"), i * 20))
            .collect();
        let mut e: Vec<Vec<f32>> = (0..3)
            .map(|_| unit(4, 0))
            .collect();
        e.extend((0..3).map(|_| unit(4, 1)));

        let with_boundary = ChunkConfig {
            theta_break: 0.5,
            ..cfg()
        };
        let segs = build_segments(&s, &e, &with_boundary);
        assert_eq!(segs.len(), 2, "话题切换未切：{:?}", segs);
        assert_eq!(segs[0].sentences, 0..3);
        assert_eq!(segs[1].sentences, 3..6);
    }

    #[test]
    fn boundary_disabled_merges_everything() {
        // theta_break = 0.0（关闭）：话题切换不再切分，只按长度装填。
        let s: Vec<Sentence> = (0..6)
            .map(|i| sent(&format!("句子{i}。"), i * 20))
            .collect();
        let mut e: Vec<Vec<f32>> = (0..3)
            .map(|_| unit(4, 0))
            .collect();
        e.extend((0..3).map(|_| unit(4, 1)));

        let no_boundary = ChunkConfig {
            theta_break: 0.0,
            ..cfg()
        };
        let segs = build_segments(&s, &e, &no_boundary);
        assert_eq!(segs.len(), 1, "关闭边界后应整段装填：{:?}", segs);
    }

    #[test]
    fn same_topic_is_packed_to_limit() {
        // 20 句同方向、每句 20 字符 → 应装填成多段，每段尽量接近 300 字符
        let s: Vec<Sentence> = (0..20)
            .map(|i| sent("这是用于测试长度装填的句子内容。", i * 40))
            .collect();
        let e: Vec<Vec<f32>> = (0..20)
            .map(|_| unit(4, 0))
            .collect();

        let segs = build_segments(&s, &e, &cfg());
        assert!(segs.len() > 1, "未按长度切分");
        for seg in &segs {
            assert!(!cfg().is_oversized(&seg.text), "段超限：{}", seg.char_len());
        }
        // 装填效率：除最后一段外都应接近上限
        let full = segs[..segs.len() - 1]
            .iter()
            .all(|s| s.char_len() >= cfg().max_chars / 2);
        assert!(
            full,
            "装填效率过低：{:?}",
            segs.iter()
                .map(|s| s.char_len())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn segments_cover_all_sentences_without_gap() {
        let s: Vec<Sentence> = (0..10)
            .map(|i| sent(&format!("句子{i}。"), i * 20))
            .collect();
        let mut e: Vec<Vec<f32>> = (0..4)
            .map(|_| unit(4, 0))
            .collect();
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
    fn oversized_single_sentence_is_split_by_lines() {
        // 一句内含 40 行，每行 20 字符 → 单句 800 字符，必须按行切
        let mut long = String::new();
        for i in 0..40 {
            long.push_str(&format!("这是第{i:02}行的代码注释内容。\n"));
        }
        let s = vec![sent(&long, 0)];
        let e = vec![unit(4, 0)];

        let segs = build_segments(&s, &e, &cfg());
        assert!(segs.len() > 1, "超长单句未按行切");
        for seg in &segs {
            assert!(!cfg().is_oversized(&seg.text), "行切后仍超限：{}", seg.char_len());
        }
    }

    #[test]
    fn mean_embedding_is_normalized() {
        let a = vec![1.0, 0.0];
        let b = vec![1.0, 0.0];
        let m = mean_embedding(&[&a, &b]);
        let norm = m
            .iter()
            .map(|x| x * x)
            .sum::<f32>()
            .sqrt();
        assert!((norm - 1.0).abs() < 1e-5, "均值未归一化，norm={norm}");
    }

    #[test]
    fn mean_embedding_handles_zero_vectors() {
        let z = vec![0.0, 0.0];
        let m = mean_embedding(&[&z, &z]);
        assert_eq!(m, vec![0.0, 0.0], "零向量应返回零向量而不是 NaN");
    }

    #[test]
    fn long_sentence_splits_at_secondary_punct() {
        // 无句号的长串，但有逗号：应切在逗号后，而不是硬切。
        let clause = "气味辛温无毒主治伤寒中风发热恶寒身体疼痛";
        let text = std::iter::repeat_n(clause, 12)
            .collect::<Vec<_>>()
            .join("，");
        let cfg = cfg();
        assert!(cfg.is_oversized(&text));

        let s = vec![Sentence {
            text: text.clone(),
            start_byte: 0,
            end_byte: text.len(),
        }];
        let e = vec![vec![1.0, 0.0]];
        let segs = build_segments(&s, &e, &cfg);

        assert!(segs.len() > 1);
        for seg in &segs {
            assert!(!cfg.is_oversized(&seg.text), "仍超限：{}", seg.char_len());
        }
        // 除最后一段，其余都应以逗号结尾（说明切在标点后，没拦腰断句）。
        for seg in &segs[..segs.len() - 1] {
            assert!(seg.text.ends_with('，'), "未在标点处切：…{}", &seg.text[seg.text.len().saturating_sub(8)..]);
        }
    }

    #[test]
    fn long_sentence_without_punct_falls_back_to_chars() {
        // 无标点、无连词：必须硬切，但不能 panic，不能超限。
        let text = "字".repeat(1000);
        let cfg = cfg();
        let s = vec![Sentence {
            text: text.clone(),
            start_byte: 0,
            end_byte: text.len(),
        }];
        let e = vec![vec![1.0, 0.0]];
        let segs = build_segments(&s, &e, &cfg);

        assert!(segs.len() > 1);
        for seg in &segs {
            assert!(!cfg.is_oversized(&seg.text));
        }
        // 内容不丢：所有段拼起来等于原文。
        let joined: String = segs
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(joined, text, "硬切丢失内容");
    }

    #[test]
    fn find_secondary_cut_prefers_punct_over_conjunction() {
        let text = "短句而后面还有一个逗号，再后面继续写很多字";
        let cut = find_secondary_cut(text, &ChunkConfig::default()).expect("应找到切点");
        assert!(text[..cut].ends_with('，'), "应切在逗号后");
    }

    #[test]
    fn overlap_prefixes_previous_tail_into_embed_text() {
        let s: Vec<Sentence> = (0..6)
            .map(|i| sent(&format!("第{i}句内容足够长不会与相邻句合并，这里凑字数。"), i * 30))
            .collect();
        let e = vec![vec![1.0, 0.0]; 6];
        let cfg = ChunkConfig {
            overlap_chars: 5,
            max_chars: 60,
            ..ChunkConfig::default()
        };
        let segs = build_segments(&s, &e, &cfg);
        assert!(segs.len() > 1, "测试需要多段");

        // 首段无重叠。
        assert!(segs[0].embed_text.is_none());

        for i in 1..segs.len() {
            let prev: Vec<char> = segs[i - 1]
                .text
                .chars()
                .collect();
            let tail: String = prev[prev.len().saturating_sub(5)..]
                .iter()
                .collect();
            let input = segs[i].embed_input();
            assert!(input.starts_with(&tail), "段 {i} 的嵌入输入未以上段尾开头：{input:?} vs {tail:?}");
        }
    }

    #[test]
    fn overlap_does_not_break_max_chars_invariant() {
        let s: Vec<Sentence> = (0..8)
            .map(|i| sent(&format!("第{i}句内容足够长不会与相邻句合并，这里凑字数。"), i * 30))
            .collect();
        let e = vec![vec![1.0, 0.0]; 8];
        let cfg = ChunkConfig {
            overlap_chars: 40,
            max_chars: 60,
            ..ChunkConfig::default()
        };
        let segs = build_segments(&s, &e, &cfg);
        for seg in &segs {
            assert!(!cfg.is_oversized(&seg.text), "text 超限：{}", seg.char_len());
        }
    }

    #[test]
    fn zero_overlap_leaves_embed_text_none() {
        let s: Vec<Sentence> = (0..4)
            .map(|i| sent(&format!("句子{i}。"), i * 20))
            .collect();
        let e = vec![vec![1.0, 0.0]; 4];
        let segs = build_segments(&s, &e, &cfg());
        assert!(
            segs.iter()
                .all(|s| s.embed_text.is_none())
        );
    }

    #[test]
    fn oversized_table_repeats_header_in_every_segment() {
        // 一张超长表格：每段都必须带表头，否则后半截没有列名。
        let mut rows = vec!["| 药名 | 性味 | 归经 |".to_string(), "|:--|:--|:--|".to_string()];
        for i in 0..30 {
            rows.push(format!("| 药{i} | 甘平 | 心脾胃 |"));
        }
        let text = rows.join("\n");

        let cfg = ChunkConfig {
            max_chars: 80,
            ..ChunkConfig::default()
        };
        assert!(cfg.is_oversized(&text));

        let s = vec![Sentence {
            text: text.clone(),
            start_byte: 0,
            end_byte: text.len(),
        }];
        let e = vec![vec![1.0, 0.0]];
        let segs = build_segments(&s, &e, &cfg);

        assert!(segs.len() > 1, "超长表格未切分");
        for (i, seg) in segs.iter().enumerate() {
            assert!(!cfg.is_oversized(&seg.text), "段 {i} 超限");
            assert!(
                seg.text
                    .starts_with("| 药名 | 性味 | 归经 |\n|:--|:--|:--|"),
                "段 {i} 缺表头：{:?}",
                &seg.text[..seg.text.len().min(40)]
            );
        }
    }
}
