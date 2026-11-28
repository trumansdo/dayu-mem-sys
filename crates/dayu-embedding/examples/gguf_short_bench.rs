//! 短句批量嵌入吞吐测量
//!
//! 归档路径上真正跑的是「几百条 20 字符左右的句子」，不是几百条 512 token
//! 的长文本。两者的吞吐差一个数量级，所以单看长文本基准会误判。
//!
//! ```bash
//! build-msvc.bat run --release -p dayu-embedding --example gguf_short_bench --features gguf
//! ```
//!
//! 环境变量：
//! - `DAYU_GGUF_MODEL`：`.gguf` 路径
//! - `BENCH_N`：句子条数（默认 857，与实测归档批次一致）
//! - `BENCH_THREADS`：线程数（默认取后端配置 0 = llama.cpp 自决）

use dayu_domain::traits::EmbeddingBackend;
use dayu_embedding::{GgufConfig, GgufEmbeddingBackend};
use std::path::PathBuf;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = std::env::var("DAYU_GGUF_MODEL").unwrap_or_else(|_| {
        "E:/data/.lmstudio/gpustack/bge-m3-GGUF/bge-m3-FP16.gguf".to_string()
    });
    let n: usize = std::env::var("BENCH_N")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(857);
    let threads: i32 = std::env::var("BENCH_THREADS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    let backend = GgufEmbeddingBackend::new(GgufConfig {
        model_path: PathBuf::from(model),
        colbert_dir: None,
        n_threads: threads,
        n_ctx: 0,
        max_tokens: 32,
        n_gpu_layers: None,
    })?;

    // 20 字左右的中文句子：与 LongMemEval-s 归档时的句子长度一致
    let repeat: usize = std::env::var("BENCH_REPEAT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let sentences: Vec<String> = (0..n)
        .map(|i| {
            format!("第{i}句，用户提到下周三要去杭州出差，顺便见一位老朋友。").repeat(repeat)
        })
        .collect();

    let rt = tokio::runtime::Builder::new_current_thread().build()?;

    // 预热：第一次 encode 会触发图构建与内存分配，不计入吞吐
    rt.block_on(backend.embed_batch(&sentences[..8.min(n)]))?;

    let t = Instant::now();
    let out = rt.block_on(backend.embed_batch(&sentences))?;
    let dt = t.elapsed().as_secs_f64();

    println!(
        "n={} threads={} dim={} 耗时={:.2}s 吞吐={:.1} 句/s",
        out.len(),
        threads,
        out.first().map_or(0, Vec::len),
        dt,
        out.len() as f64 / dt
    );
    Ok(())
}
