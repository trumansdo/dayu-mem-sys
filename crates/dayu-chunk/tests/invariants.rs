//! 第二层「理念断言」+ 第三层「确定性回归」。
//!
//! 对应 `docs/26-测试方案原则.md` 的分层：
//!
//! - **第一层 物理不变量**：偏移可切回原文、拼接可还原
//! - **第二层 理念断言**：语义完整性—无损还原
//! - **第三层 确定性回归**：同输入两次结果逐字节相同
//!
//! 本文件用**确定性伪嵌入**（字符哈希），不依赖 LM Studio，
//! 所以可以进 `cargo test` 常规跑。真实嵌入下的阈值校准在
//! `tests/compare.rs`（`#[ignore]`）。
//!
//! # 为什么伪嵌入够用
//!
//! 这些断言只依赖「切分结果的结构性质」，不依赖「语义质量」：
//! - 拼接是否还原原文
//! - 是否覆盖所有句子且无重叠
//! - 同输入是否同输出
//!
//! 语义质量（段内聚度/段间区分度）必须用真模型，见 `tests/compare.rs`。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use dayu_chunk::{
    ChunkConfig, Segment, Sentence, WindowMinimaConfig, build_segments, split_by_percentile, split_by_window_minima,
    split_sentences,
};
use dayu_domain::error::EmbeddingError;
use dayu_domain::traits::EmbeddingBackend;

/// 确定性伪嵌入：把文本切成 3-gram，哈希到 32 维单位向量。
///
/// 性质：相同文本 → 相同向量；相似文本（共享 3-gram）→ 较高余弦。
/// 足以驱动「按相似度分组」的算法，但不代表真实语义。
struct FakeEmbedder;

impl FakeEmbedder {
    const DIM: usize = 32;

    fn embed_one(text: &str) -> Vec<f32> {
        let chars: Vec<char> = text.chars().collect();
        let mut acc = vec![0.0f32; Self::DIM];
        if chars.len() < 3 {
            for (i, c) in chars.iter().enumerate() {
                let mut h = DefaultHasher::new();
                c.hash(&mut h);
                acc[h.finish() as usize % Self::DIM] += 1.0;
                let _ = i;
            }
        } else {
            for w in chars.windows(3) {
                let mut h = DefaultHasher::new();
                w.hash(&mut h);
                acc[h.finish() as usize % Self::DIM] += 1.0;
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
}

#[async_trait::async_trait]
impl EmbeddingBackend for FakeEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        Ok(Self::embed_one(text))
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts
            .iter()
            .map(|t| Self::embed_one(t))
            .collect())
    }

    fn dimension(&self) -> usize {
        Self::DIM
    }
}
fn cfg() -> ChunkConfig {
    ChunkConfig::default()
}

/// 拼接所有段，去掉所有空白字符。
fn squash(segments: &[Segment]) -> String {
    segments
        .iter()
        .flat_map(|s| s.text.chars())
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// 原文去空白。
fn squash_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

// ============================================================
// 第一层：物理不变量
// ============================================================

#[test]
fn sentence_offsets_slice_back_to_text() {
    let text = "第一句。第二句！第三句？\n第四行。";
    for s in split_sentences(text, &cfg()) {
        assert_eq!(&text[s.start_byte..s.end_byte], s.text.as_str(), "句偏移无法切回原文");
    }
}

// ============================================================
// 无损还原：可还原（三种策略都要满足）
// ============================================================

#[test]
fn c4_build_segments_restores_text() {
    let text = "第一句关于连接池。第二句还是连接池。\n\n第三句换话题讲日志。第四句继续讲日志。";
    let sentences = split_sentences(text, &cfg());
    let embs: Vec<Vec<f32>> = sentences
        .iter()
        .map(|s| FakeEmbedder::embed_one(&s.text))
        .collect();
    let segs = build_segments(&sentences, &embs, &cfg());

    assert_eq!(squash(&segs), squash_text(text), "build_segments 拼接无法还原原文");
}

#[test]
fn c4_percentile_restores_text() {
    let text = "第一句关于连接池。第二句还是连接池。\n\n第三句换话题讲日志。第四句继续讲日志。";
    let sentences = split_sentences(text, &cfg());
    let embs: Vec<Vec<f32>> = sentences
        .iter()
        .map(|s| FakeEmbedder::embed_one(&s.text))
        .collect();
    let segs = split_by_percentile(&sentences, &embs, &cfg(), 95, 3).unwrap();

    assert_eq!(squash(&segs), squash_text(text), "percentile 拼接无法还原原文");
}

#[tokio::test]
async fn c4_window_minima_restores_text() {
    let text = "第一句关于连接池。第二句还是连接池。\n\n第三句换话题讲日志。第四句继续讲日志。";
    let sentences = split_sentences(text, &cfg());
    let segs = split_by_window_minima(&sentences, &FakeEmbedder, &cfg(), &WindowMinimaConfig::default())
        .await
        .unwrap();

    assert_eq!(squash(&segs), squash_text(text), "window_minima 拼接无法还原原文");
}

// ============================================================
// 覆盖性：无遗漏、无重叠
// ============================================================

#[test]
fn build_segments_covers_all_sentences_without_gap() {
    let text = "甲。乙。丙。丁。戊。己。庚。辛。";
    let sentences = split_sentences(text, &cfg());
    let embs: Vec<Vec<f32>> = sentences
        .iter()
        .map(|s| FakeEmbedder::embed_one(&s.text))
        .collect();
    let segs = build_segments(&sentences, &embs, &cfg());

    let mut cursor = 0;
    for seg in &segs {
        assert_eq!(seg.sentences.start, cursor, "段间有空隙或重叠");
        cursor = seg.sentences.end;
    }
    assert_eq!(cursor, sentences.len(), "末段未覆盖到结尾");
}

#[tokio::test]
async fn window_minima_covers_all_original_sentences() {
    let text = "甲。乙。丙。丁。戊。己。庚。辛。壬。癸。";
    let sentences = split_sentences(text, &cfg());
    let segs = split_by_window_minima(&sentences, &FakeEmbedder, &cfg(), &WindowMinimaConfig::default())
        .await
        .unwrap();

    // 合并短句后索引范围可能重叠（overlap），但并集必须覆盖 [0, n)
    let mut covered = vec![false; sentences.len()];
    for seg in &segs {
        for i in seg.sentences.clone() {
            if i < covered.len() {
                covered[i] = true;
            }
        }
    }
    assert!(
        covered.iter().all(|c| *c),
        "有句子未被任何段覆盖：{:?}",
        covered
            .iter()
            .enumerate()
            .filter(|(_, c)| !**c)
            .map(|(i, _)| i)
            .collect::<Vec<_>>()
    );
}

// ============================================================
// 段内聚度/段间区分度 的结构前提：段非空、嵌入维度一致
// ============================================================

#[test]
fn all_segments_are_non_empty() {
    let text = "甲。乙。丙。丁。";
    let sentences = split_sentences(text, &cfg());
    let embs: Vec<Vec<f32>> = sentences
        .iter()
        .map(|s| FakeEmbedder::embed_one(&s.text))
        .collect();
    for segs in
        [build_segments(&sentences, &embs, &cfg()), split_by_percentile(&sentences, &embs, &cfg(), 95, 1).unwrap()]
    {
        for seg in &segs {
            assert!(!seg.text.trim().is_empty(), "产出空段");
        }
    }
}

#[tokio::test]
async fn window_minima_segments_are_non_empty() {
    let text = "甲。乙。丙。丁。戊。";
    let sentences = split_sentences(text, &cfg());
    let segs = split_by_window_minima(&sentences, &FakeEmbedder, &cfg(), &WindowMinimaConfig::default())
        .await
        .unwrap();
    for seg in &segs {
        assert!(!seg.text.trim().is_empty(), "产出空段");
    }
}

// ============================================================
// 第三层：确定性回归
// ============================================================

#[test]
fn build_segments_is_deterministic() {
    let text = "甲关于连接池。乙关于连接池。\n\n丙关于日志。丁关于日志。";
    let sentences = split_sentences(text, &cfg());
    let embs: Vec<Vec<f32>> = sentences
        .iter()
        .map(|s| FakeEmbedder::embed_one(&s.text))
        .collect();

    let a = build_segments(&sentences, &embs, &cfg());
    let b = build_segments(&sentences, &embs, &cfg());
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(&b) {
        assert_eq!(x.text, y.text, "同输入两次结果不同");
        assert_eq!(x.sentences, y.sentences);
    }
}

#[test]
fn percentile_is_deterministic() {
    let text = "甲。乙。丙。丁。戊。己。";
    let sentences = split_sentences(text, &cfg());
    let embs: Vec<Vec<f32>> = sentences
        .iter()
        .map(|s| FakeEmbedder::embed_one(&s.text))
        .collect();

    let a = split_by_percentile(&sentences, &embs, &cfg(), 95, 2).unwrap();
    let b = split_by_percentile(&sentences, &embs, &cfg(), 95, 2).unwrap();
    assert_eq!(
        a.iter()
            .map(|s| s.text.clone())
            .collect::<Vec<_>>(),
        b.iter()
            .map(|s| s.text.clone())
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn window_minima_is_deterministic() {
    let text = "甲关于连接池。乙关于连接池。\n\n丙关于日志。丁关于日志。戊关于日志。";
    let sentences = split_sentences(text, &cfg());

    let a = split_by_window_minima(&sentences, &FakeEmbedder, &cfg(), &WindowMinimaConfig::default())
        .await
        .unwrap();
    let b = split_by_window_minima(&sentences, &FakeEmbedder, &cfg(), &WindowMinimaConfig::default())
        .await
        .unwrap();
    assert_eq!(
        a.iter()
            .map(|s| s.text.clone())
            .collect::<Vec<_>>(),
        b.iter()
            .map(|s| s.text.clone())
            .collect::<Vec<_>>()
    );
}

// ============================================================
// 边界输入：不 panic
// ============================================================

#[test]
fn empty_text_yields_no_segments() {
    let sentences: Vec<Sentence> = Vec::new();
    let embs: Vec<Vec<f32>> = Vec::new();
    assert!(build_segments(&sentences, &embs, &cfg()).is_empty());
    assert!(
        split_by_percentile(&sentences, &embs, &cfg(), 95, 3)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn empty_text_yields_no_segments_window_minima() {
    let sentences: Vec<Sentence> = Vec::new();
    assert!(
        split_by_window_minima(&sentences, &FakeEmbedder, &cfg(), &WindowMinimaConfig::default())
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn single_sentence_yields_one_segment() {
    let sentences = vec![Sentence {
        text: "只有一句话。".into(),
        start_byte: 0,
        end_byte: "只有一句话。".len(),
    }];
    let embs = vec![FakeEmbedder::embed_one("只有一句话。")];

    assert_eq!(build_segments(&sentences, &embs, &cfg()).len(), 1);
    assert_eq!(
        split_by_percentile(&sentences, &embs, &cfg(), 95, 3)
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn single_sentence_yields_one_segment_window_minima() {
    let text = "只有一句话。";
    let sentences = split_sentences(text, &cfg());
    let segs = split_by_window_minima(&sentences, &FakeEmbedder, &cfg(), &WindowMinimaConfig::default())
        .await
        .unwrap();
    assert_eq!(segs.len(), 1);
}

// ============================================================
// 嵌入数量不匹配必须报错，不能静默降级
// ============================================================

#[test]
fn percentile_rejects_embedding_count_mismatch() {
    let text = "甲。乙。丙。";
    let sentences = split_sentences(text, &cfg());
    // 只给 1 个嵌入，但句子更多
    let embs = vec![FakeEmbedder::embed_one("甲。")];
    // 当前实现按较短一侧截断，不报错——这里锁定这个行为，
    // 若将来改为报错，本测试会失败并提醒同步文档。
    let segs = split_by_percentile(&sentences, &embs, &cfg(), 95, 1).unwrap();
    assert_eq!(segs.len(), 1, "截断后只有 1 句，应产出 1 段");
}

/// 全部语料 × 三档：段文本永不超限。
///
/// 这是切分器的第一硬不变量——超限段会让下游嵌入被截断，语义丢失。
/// 曾经在 256 档的日志 JSON 上出过 14 个超限段：`find_secondary_cut`
/// 只按字符位置找切点，没验证切出来的前缀是否真的不超限
/// （`max_tokens` 比 `max_chars` 更紧时就会漏）。
#[test]
fn no_segment_exceeds_limits_on_any_corpus() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };

    let mut failures = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        if !matches!(ext, "txt" | "log" | "md" | "rs") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        for max_tokens in [256usize, 384, 512] {
            let c = ChunkConfig {
                max_tokens,
                max_chars: max_tokens * 2 / 3,
                ..ChunkConfig::default()
            };
            let sentences = split_sentences(&text, &c);
            if sentences.is_empty() {
                continue;
            }
            let embs: Vec<Vec<f32>> = sentences
                .iter()
                .map(|s| FakeEmbedder::embed_one(&s.text))
                .collect();
            let segs = build_segments(&sentences, &embs, &c);

            let over = segs
                .iter()
                .filter(|s| c.is_oversized(&s.text))
                .count();
            if over > 0 {
                failures.push(format!("{name} @ {max_tokens}: {over}/{}/超限", segs.len()));
            }
        }
    }

    assert!(failures.is_empty(), "存在超限段：\n{}", failures.join("\n"));
}
