//! 对比实验：三种切分策略在同一语料上的 段内聚度/段间区分度 表现。
//!
//! 三组**共用同一批句级嵌入**，只在「怎么把句子分组」上不同：
//!
//! - **A（基准）**：`text-splitter::chunk_indices` 的字节范围映射回句子索引
//! - **B（本方案，语义边界开）**：`theta_break = 0.5`，边界不跨，组内按长度装填
//! - **C（本方案，语义边界关）**：`theta_break = 0.0`，纯长度装填
//!
//! 早期版本把 `text-splitter` 的「块」当成「句」构造 `Sentence`，导致 A 组的
//! `cohesion` 恒为 1.0（单元素），段内聚度 100% 是假象。现在三组都从同一批句子出发。
//!
//! 运行：`cargo test -p dayu-chunk --test compare -- --ignored --nocapture`

use std::io::Write as _;
use std::path::Path;

use dayu_chunk::{
    ChunkConfig, Segment, Sentence, TierConfig, WindowMinimaConfig, build_segments, chunk_text, cohesion, cosine,
    detect_boundaries, detect_script, split_by_percentile, split_by_window_minima, split_sentences,
};
use dayu_domain::traits::EmbeddingBackend;
use dayu_embedding::http::HttpBackend;

const API_BASE: &str = "http://127.0.0.1:1234/v1";
const MODEL: &str = "text-embedding-bge-m3";
const DIM: usize = 1024;

#[derive(Debug, Default)]
struct Stats {
    segments: usize,
    c2_pass: usize,
    c3_pass: usize,
    oversized: usize,
    total_chars: usize,
    /// 相邻对中至少一侧是超长句碎片的数量。这些对的余弦恒为 1.0，
    /// 不计入「段间区分度」的分母。
    fragment_pairs: usize,
}

impl Stats {
    fn c2_rate(&self) -> f64 {
        if self.segments == 0 {
            return 0.0;
        }
        self.c2_pass as f64 / self.segments as f64
    }

    fn c3_rate(&self) -> f64 {
        let pairs = self
            .segments
            .saturating_sub(1)
            .saturating_sub(self.fragment_pairs);
        if pairs == 0 {
            return 1.0;
        }
        self.c3_pass as f64 / pairs as f64
    }

    fn avg_chars(&self) -> f64 {
        if self.segments == 0 {
            return 0.0;
        }
        self.total_chars as f64 / self.segments as f64
    }

    fn measure(segments: &[Segment], sentence_embs: &[Vec<f32>], cfg: &ChunkConfig) -> Self {
        let mut s = Stats {
            segments: segments.len(),
            ..Default::default()
        };
        for seg in segments {
            s.total_chars += seg.char_len();
            if cfg.is_oversized(&seg.text) {
                s.oversized += 1;
            }
            if seg.sentences.end <= sentence_embs.len() && cohesion(&sentence_embs[seg.sentences.clone()]) >= 0.6 {
                s.c2_pass += 1;
            }
        }
        for pair in segments.windows(2) {
            // 碎片沿用原句嵌入，相邻碎片余弦恒为 1.0——这不是切分质量问题，
            // 是「碎片没有独立嵌入」的必然结果，跳过不计。
            if pair[0].fragment || pair[1].fragment {
                s.fragment_pairs += 1;
                continue;
            }
            if cosine(&pair[0].embedding, &pair[1].embedding) < 0.85 {
                s.c3_pass += 1;
            }
        }
        s
    }
}

#[tokio::test]
#[ignore = "需要 LM Studio 在 127.0.0.1:1234"]
async fn compare_three_strategies() {
    let backend = HttpBackend::new(API_BASE, "", MODEL, DIM);
    if backend
        .embed("ping")
        .await
        .is_err()
    {
        eprintln!("跳过：LM Studio 不可用");
        return;
    }

    let base = ChunkConfig::default();
    let tier_cfg = TierConfig::default();

    let corpus_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let cases = [
        // 对话（真实：小说对话段；合成：技术问答）
        ("对话-短", "dialogue.txt"),
        ("对话-技术*", "dialogue_tech.txt"),
        ("对话-小说", "dialogue_novel.txt"),
        // 日志（真实：nginx 原始 + nginx 转 JSON；合成：random JSON + 异常栈）
        ("日志-nginx", "nginx.log"),
        ("日志-json真", "log_json_real.txt"),
        ("日志-json*", "log_json.txt"),
        ("日志-异常栈*", "log_exception.txt"),
        // 代码（真实：本项目 Rust + CPython 标准库；合成：Go）
        ("代码-rust", "code.rs"),
        ("代码-py", "code_python.txt"),
        ("代码-py库", "code_python_stdlib.txt"),
        ("代码-go*", "code_go.txt"),
        // 小说（全部真实：Project Gutenberg）
        ("小说-红楼", "novel_honglou.txt"),
        ("小说-三国", "novel_sanguo.txt"),
        ("小说-西游", "novel_xiyou.txt"),
        // 中医典籍（全部真实：Project Gutenberg）
        ("医典-伤寒论", "tcm_shanghan.txt"),
        ("医典-脾胃论", "tcm_piwei.txt"),
        ("医典-本草备要", "tcm_bencao.txt"),
        // 文档
        ("文档", "doc.md"),
    ];

    let mut report = String::new();
    report.push_str("# 切分对比实验\n\n");
    report.push_str(&format!(
        "- 模型：`{MODEL}`（{DIM} 维）\n- 配置：`max_chars={}`、`max_tokens={}`\n- 段内聚度：段内余弦均值 ≥ 0.6 的段占比\n- 段间区分度：相邻段余弦 < 0.85 的相邻对占比\n\n",
        base.max_chars, base.max_tokens
    ));
    report.push_str("| 语料 | token | 策略 | 段数 | 段内聚度 | 段间区分度 | 平均段长 | 超限段 |\n");
    report.push_str("|:--|--:|:--|--:|--:|--:|--:|--:|\n");

    for (name, file) in cases {
        let Ok(text) = std::fs::read_to_string(corpus_dir.join(file)) else {
            eprintln!("跳过 {file}：读取失败");
            continue;
        };

        // ① 句级切分与嵌入。切句参数（delimiters / min_sentence_chars）与
        //    max_tokens 无关，所以只算一次，三种 token 档共用。
        let sent_cfg = ChunkConfig::default();
        let sentences = split_sentences(&text, &sent_cfg);
        let texts: Vec<String> = sentences
            .iter()
            .map(|s| s.text.clone())
            .collect();
        let embs = backend
            .embed_batch(&texts)
            .await
            .expect("句级嵌入失败");

        // ② 三档 token 锚点：256 / 384 / 512。max_chars 按中文 1 字 ≈ 1.5 token 换算。
        let kind = detect_script(&text);
        let auto_theta = kind.recommended_theta_break();

        for (tok, max_tokens) in [("256", 256usize), ("384", 384), ("512", 512)] {
            let base = ChunkConfig {
                max_tokens,
                max_chars: max_tokens * 2 / 3,
                theta_break: auto_theta,
                ..ChunkConfig::default()
            };

            // ── 组 1：dayu-chunk（自写切句 + 绝对阈值 + 长度装填）
            {
                let segs = build_segments(&sentences, &embs, &base);
                let st = Stats::measure(&segs, &embs, &base);
                report.push_str(&row(name, tok, "dayu-chunk", &st));
            }

            // ── 组 2：dayu-chunk + text-splitter（text-splitter 切句，其余同组 1）
            {
                let ts_sentences = split_by_text_splitter(&text, &base);
                let ts_texts: Vec<String> = ts_sentences
                    .iter()
                    .map(|s| s.text.clone())
                    .collect();
                let ts_embs = backend
                    .embed_batch(&ts_texts)
                    .await
                    .expect("text-splitter 句级嵌入失败");
                let segs = build_segments(&ts_sentences, &ts_embs, &base);
                let st = Stats::measure(&segs, &ts_embs, &base);
                report.push_str(&row(name, tok, "dayu-chunk+text-splitter", &st));
            }

            // ── 组 3：julienne（窗口嵌入 + savgol + 局部极小）
            {
                let mut segs = split_by_window_minima(&sentences, &backend, &base, &WindowMinimaConfig::default())
                    .await
                    .expect("julienne 切分失败");
                let seg_texts: Vec<String> = segs
                    .iter()
                    .map(|s| s.text.clone())
                    .collect();
                if !seg_texts.is_empty() {
                    let seg_embs = backend
                        .embed_batch(&seg_texts)
                        .await
                        .expect("julienne 段嵌入失败");
                    for (seg, emb) in segs.iter_mut().zip(seg_embs) {
                        seg.embedding = emb;
                    }
                }
                let st = Stats::measure(&segs, &embs, &base);
                report.push_str(&row(name, tok, "julienne", &st));
            }

            // ── 组 4：chunkshop（余弦距离 + P95 百分位）
            {
                let segs = split_by_percentile(
                    &sentences,
                    &embs,
                    &base,
                    dayu_chunk::strategies::percentile::DEFAULT_PERCENTILE,
                    dayu_chunk::strategies::percentile::DEFAULT_MIN_SENTENCES,
                )
                .expect("chunkshop 切分失败");
                let st = Stats::measure(&segs, &embs, &base);
                report.push_str(&row(name, tok, "chunkshop", &st));
            }
        }

        // ③ pipeline 跑一遍（验证 超大档 索引球）
        {
            let base = ChunkConfig::default();
            let outcome = chunk_text(&text, &backend, &base, &tier_cfg, file)
                .await
                .expect("pipeline 失败");
            if let Some(ball) = &outcome.index_ball {
                report.push_str(&format!(
                    "
> **{name}** 命中 超大档，正文不入图。索引球：
```
{}
```

",
                    ball.text
                ));
            }
        }
    }

    let out_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("test/out");
    std::fs::create_dir_all(&out_dir).ok();
    let out_path = out_dir.join("chunk-compare.md");
    let mut f = std::fs::File::create(&out_path).expect("创建报告失败");
    f.write_all(report.as_bytes())
        .expect("写报告失败");

    println!("\n{report}");
    println!("报告已写入 {}", out_path.display());
}

fn row(corpus: &str, tok: &str, group: &str, st: &Stats) -> String {
    format!(
        "| {corpus} | {tok} | {group} | {} | {:.1}% | {:.1}% | {:.0} | {} |\n",
        st.segments,
        st.c2_rate() * 100.0,
        st.c3_rate() * 100.0,
        st.avg_chars(),
        st.oversized
    )
}

/// 用 `text-splitter` 切句，返回带字节偏移的 `Sentence`。
///
/// **仅用于对比实验的对照组，不进生产路径。** 实测（docs/14 第十二节）
/// 它的三项能力（句边界、短句合并、超长强制切）与 `dayu-chunk` 完全重叠，
/// 唯一优势是「切得更碎」，而那个效果调小 `max_chars` 即可拿到。
///
/// capacity 设成超大值，让它只按句子边界切、不按容量合并——这样得到的
/// 就是纯句子列表，可以直接喂给 `build_segments`。
fn split_by_text_splitter(text: &str, base: &ChunkConfig) -> Vec<Sentence> {
    // 用 max_chars 的 1/4 作 capacity：块落在句级粒度，再交给 dayu-chunk
    // 的 build_segments 做语义合并。capacity 取 max_chars 会让块已满、
    // 合并失效，等于纯 text-splitter。
    let cap = (base.max_chars / 4).max(64);
    let splitter = text_splitter::TextSplitter::new(text_splitter::ChunkConfig::new(cap));
    splitter
        .chunk_indices(text)
        .filter(|(_, piece)| !piece.trim().is_empty())
        .map(|(start, piece)| Sentence {
            text: piece.to_string(),
            start_byte: start,
            end_byte: start + piece.len(),
        })
        .collect()
}

/// 打印对话语料的相邻句余弦 + 各阈值切点，用于人工判断切点是否落在话题转折处。
#[tokio::test]
#[ignore = "需要 LM Studio"]
async fn print_boundaries() {
    let backend = HttpBackend::new(API_BASE, "", MODEL, DIM);
    let cfg = ChunkConfig::default();
    let corpus_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");

    for file in ["dialogue.txt", "doc.md"] {
        let Ok(text) = std::fs::read_to_string(corpus_dir.join(file)) else {
            continue;
        };
        let sentences = split_sentences(&text, &cfg);
        let texts: Vec<String> = sentences
            .iter()
            .map(|s| s.text.clone())
            .collect();
        let embs = backend
            .embed_batch(&texts)
            .await
            .expect("嵌入失败");

        println!("\n=== {file}（{} 句）===", sentences.len());
        for i in 0..embs.len().saturating_sub(1) {
            let cos = cosine(&embs[i], &embs[i + 1]);
            let preview: String = sentences[i]
                .text
                .chars()
                .take(28)
                .collect();
            println!("  {i:2} -> {:2}  cos={cos:.4}  {preview}", i + 1);
        }
        for theta in [0.4f32, 0.5, 0.6, 0.7] {
            let cuts = detect_boundaries(&embs, theta);
            println!("  θ={theta:.1} 切点（在句后切）: {cuts:?}");
        }

        // TextTiling depth score：当前余弦比周围低多少
        let k = 2usize;
        let n = embs.len();
        let mut depth = vec![0.0f32; n];
        for i in 1..n.saturating_sub(1) {
            let cos = cosine(&embs[i], &embs[i + 1]);
            let lo = i.saturating_sub(k);
            let hi = (i + k).min(n - 1);
            let left: f32 = (lo..i)
                .map(|j| cosine(&embs[j], &embs[j + 1]))
                .sum::<f32>()
                / (i - lo).max(1) as f32;
            let right: f32 = (i..hi)
                .map(|j| cosine(&embs[j], &embs[j + 1]))
                .sum::<f32>()
                / (hi - i).max(1) as f32;
            depth[i] = left.min(right) - cos;
        }
        let peaks: Vec<(usize, f32)> = (1..n.saturating_sub(1))
            .filter(|&i| depth[i] > 0.0 && depth[i] >= depth[i - 1] && depth[i] >= depth[i + 1])
            .map(|i| (i, depth[i]))
            .collect();
        println!("  depth 局部极大（句后切）: {peaks:?}");
        let top3: Vec<(usize, f32)> = {
            let mut v: Vec<(usize, f32)> = (1..n.saturating_sub(1))
                .map(|i| (i, depth[i]))
                .collect();
            v.sort_by(|a, b| b.1.total_cmp(&a.1));
            v.truncate(3);
            v
        };
        println!("  depth Top3: {top3:?}");
    }
}
