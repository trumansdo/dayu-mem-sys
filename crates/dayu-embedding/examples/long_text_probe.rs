//! 长文本分块与截断验证
//!
//! 验证 `MAX_BATCH_TOKENS = 512` / `MAX_UBATCH = 1024` 这条边界：
//!
//! | 输入 | 预期 |
//! |:--|:--|
//! | 单条 600 token | 独占一块，`n_ubatch=1024` 容得下，正常返回 |
//! | 单条 1200 token | 被 `truncate(MAX_UBATCH)` 截断到 1024，正常返回 |
//! | 3 条各 300 token | 累计 900 > 512，分成 2–3 块 |
//! | 20 条各 100 token | 累计 2000 > 512，且受 `MAX_BATCH_SEQS` 限制 |
//!
//! 运行：
//! ```bat
//! cargo run -p dayu-embedding --features gguf-cuda --example long_text_probe
//! ```

use std::path::PathBuf;

use dayu_domain::traits::EmbeddingBackend;
use dayu_embedding::gguf::{GgufConfig, GgufEmbeddingBackend};

const MODEL: &str = r"E:\data\.lmstudio\gpustack\bge-m3-GGUF\bge-m3-FP16.gguf";

/// 造一条大致 `n` 个汉字的中文文本（汉字大致 1 token/字）
fn text_of_chars(n: usize, tag: &str) -> String {
    let unit = "网关返回错误说明上游服务响应异常需要排查连接池配置与超时设置";
    let mut s = format!("{tag}：");
    while s.chars().count() < n {
        s.push_str(unit);
    }
    s
}

async fn check(label: &str, texts: Vec<String>, backend: &GgufEmbeddingBackend) {
    let lens: Vec<usize> = texts.iter().map(|t| t.chars().count()).collect();
    let t0 = std::time::Instant::now();
    match backend.embed_batch(&texts).await {
        Ok(vecs) => {
            let dims: Vec<usize> = vecs.iter().map(|v| v.len()).collect();
            let norms: Vec<f32> = vecs
                .iter()
                .map(|v| v.iter().map(|x| x * x).sum::<f32>().sqrt())
                .collect();
            let all_normed = norms.iter().all(|n| (n - 1.0).abs() < 1e-3);
            println!(
                "✅ {label}\n   输入 {} 条，字数 {:?}\n   输出 {} 条，维度 {:?}\n   全部 L2 归一化: {}\n   耗时 {:.3}s",
                texts.len(),
                lens,
                vecs.len(),
                dims,
                all_normed,
                t0.elapsed().as_secs_f32()
            );
            assert_eq!(vecs.len(), texts.len(), "{label}: 返回条数不符");
            assert!(all_normed, "{label}: 向量未归一化");
        }
        Err(e) => {
            println!("❌ {label}\n   字数 {lens:?}\n   错误: {e}");
            panic!("{label} 失败");
        }
    }
}

#[tokio::main]
async fn main() {
    println!("=== 加载模型 ===\n{MODEL}");
    let t0 = std::time::Instant::now();
    let backend = GgufEmbeddingBackend::new(GgufConfig {
        model_path: PathBuf::from(MODEL),
        ..Default::default()
    })
    .expect("加载 GGUF");
    println!("加载耗时 {:.2}s\n", t0.elapsed().as_secs_f32());

    // 1. 单条 600 字（> 512，< 1024）：应独占一块
    check(
        "单条 600 字（512 < n < 1024）",
        vec![text_of_chars(600, "A")],
        &backend,
    )
    .await;

    // 2. 单条 1200 字（> 1024）：应被截断
    check(
        "单条 1200 字（> 1024，触发 truncate）",
        vec![text_of_chars(1200, "B")],
        &backend,
    )
    .await;

    // 3. 3 条各 300 字：累计 900 > 512，需分块
    check(
        "3 条 × 300 字（累计 900 > 512）",
        (0..3)
            .map(|i| text_of_chars(300, &format!("C{i}")))
            .collect(),
        &backend,
    )
    .await;

    // 4. 20 条各 100 字：累计 2000，考验分块与 MAX_BATCH_SEQS
    check(
        "20 条 × 100 字（累计 2000）",
        (0..20)
            .map(|i| text_of_chars(100, &format!("D{i}")))
            .collect(),
        &backend,
    )
    .await;

    // 5. 混合：一条超长 + 若干短句
    let mut mixed = vec![text_of_chars(800, "E-long")];
    mixed.extend((0..10).map(|i| text_of_chars(30, &format!("E-short{i}"))));
    check("混合：1 条 800 字 + 10 条 30 字", mixed, &backend).await;

    println!("\n=== 全部通过 ===");
}
