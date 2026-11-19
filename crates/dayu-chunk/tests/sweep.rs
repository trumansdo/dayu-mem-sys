//! 参数扫描：`theta_break` × `theta_merge` 对段数 / 段内聚度 / 段间区分度 的影响。
//!
//! 目的：`theta_break=0.7` 在对话语料上切得过碎（21 句切成 16 段），
//! 需要找到真正只在「话题切换」处切的阈值。
//!
//! 运行：`cargo test -p dayu-chunk --test sweep -- --ignored --nocapture`

use std::path::Path;

use dayu_chunk::{ChunkConfig, Segment, build_segments, cohesion, cosine, split_sentences};
use dayu_domain::traits::EmbeddingBackend;
use dayu_embedding::http::HttpBackend;

const API_BASE: &str = "http://127.0.0.1:1234/v1";
const MODEL: &str = "text-embedding-bge-m3";
const DIM: usize = 1024;

struct Metric {
    segments: usize,
    c2: f64,
    c3: f64,
    avg_chars: f64,
    oversized: usize,
}

fn measure(segs: &[Segment], embs: &[Vec<f32>], cfg: &ChunkConfig) -> Metric {
    let n = segs.len();
    let mut c2 = 0;
    let mut oversized = 0;
    let mut chars = 0;
    for seg in segs {
        chars += seg.char_len();
        if cfg.is_oversized(&seg.text) {
            oversized += 1;
        }
        if cohesion(&embs[seg.sentences.clone()]) >= 0.6 {
            c2 += 1;
        }
    }
    let mut c3 = 0;
    let pairs = n.saturating_sub(1);
    for w in segs.windows(2) {
        if cosine(&w[0].embedding, &w[1].embedding) < 0.85 {
            c3 += 1;
        }
    }
    Metric {
        segments: n,
        c2: if n == 0 { 0.0 } else { c2 as f64 / n as f64 },
        c3: if pairs == 0 { 1.0 } else { c3 as f64 / pairs as f64 },
        avg_chars: if n == 0 { 0.0 } else { chars as f64 / n as f64 },
        oversized,
    }
}

#[tokio::test]
#[ignore = "需要 LM Studio 在 127.0.0.1:1234"]
async fn sweep_thresholds() {
    let backend = HttpBackend::new(API_BASE, "", MODEL, DIM);
    if backend
        .embed("ping")
        .await
        .is_err()
    {
        eprintln!("跳过：LM Studio 不可用");
        return;
    }

    let corpus_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let cases = [("对话", "dialogue.txt"), ("代码", "code.rs"), ("文档", "doc.md")];

    for (name, file) in cases {
        let Ok(text) = std::fs::read_to_string(corpus_dir.join(file)) else {
            continue;
        };

        let base = ChunkConfig::default();
        let sentences = split_sentences(&text, &base);
        let texts: Vec<String> = sentences
            .iter()
            .map(|s| s.text.clone())
            .collect();
        let embs = backend
            .embed_batch(&texts)
            .await
            .expect("嵌入失败");

        println!("\n### {name}（{} 句，{} 字符）\n", sentences.len(), text.chars().count());
        println!("| theta_break | — | 段数 | 段内聚度 | 段间区分度 | 平均段长 | 超限 |");
        println!("|--:|--:|--:|--:|--:|--:|--:|");

        for tb in [0.35f32, 0.40, 0.45, 0.50, 0.55, 0.60, 0.70] {
            let cfg = ChunkConfig {
                theta_break: tb,
                ..base.clone()
            };
            let segs = build_segments(&sentences, &embs, &cfg);
            let m = measure(&segs, &embs, &cfg);
            println!(
                "| {tb:.2} | — | {} | {:.1}% | {:.1}% | {:.0} | {} |",
                m.segments,
                m.c2 * 100.0,
                m.c3 * 100.0,
                m.avg_chars,
                m.oversized
            );
        }
    }
}
