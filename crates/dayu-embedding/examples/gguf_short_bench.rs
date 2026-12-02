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
//! - `DAYU_GGUF_MODEL`：`.gguf` 路径（默认 qwen3-embedding-0.6b）
//! - `BENCH_N`：句子条数（默认 857，与实测归档批次一致）
//! - `BENCH_THREADS`：线程数（默认取后端配置 0 = llama.cpp 自决）
//! - `BENCH_GPU`：卸载到 GPU 的层数；`cpu` = 0，`auto` = 按编译特性（默认 auto）
//! - `BENCH_BATCH_TOKENS` / `BENCH_BATCH_SEQS`：批参数（默认 512 / 16）
//!   把两者都设成 1 即可测「一次一条」的召回场景耗时。

use dayu_domain::traits::EmbeddingBackend;
use dayu_domain::GpuLayers;
use dayu_embedding::{GgufConfig, GgufEmbeddingBackend};
use std::path::PathBuf;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = std::env::var("DAYU_GGUF_MODEL").unwrap_or_else(|_| {
        "E:/data/.lmstudio/Qwen/Qwen3-Embedding-0.6B-GGUF/Qwen3-Embedding-0.6B-Q8_0.gguf"
            .to_string()
    });
    let n: usize = std::env::var("BENCH_N")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(857);
    let threads: i32 = std::env::var("BENCH_THREADS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let gpu = match std::env::var("BENCH_GPU").as_deref() {
        Ok("cpu") => GpuLayers::Count(0),
        Ok("gpu") | Ok("auto") | Err(_) => GpuLayers::Auto,
        Ok(n) => GpuLayers::Count(n.parse().unwrap_or(0)),
    };
    let batch_tokens: usize = std::env::var("BENCH_BATCH_TOKENS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(512);
    let batch_seqs: usize = std::env::var("BENCH_BATCH_SEQS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(16);

    let backend = GgufEmbeddingBackend::new(GgufConfig {
        model_path: PathBuf::from(model),
        colbert_dir: None,
        n_threads: threads,
        // 0 = 按「本批 token 总数 + 序列数」自动算。
        // 写死 4096 时，`n_seq_max=16` 会让 KV cache 变成 16×4096 token，
        // 0.6B 模型上约 7.5 GB，直接 STATUS_ACCESS_VIOLATION。
        n_ctx: 0,
        max_tokens: 32,
        batch_tokens,
        batch_seqs,
        n_gpu_layers: gpu,
        call_mode: String::new(),
        encode_archs: Vec::new(),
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
        "n={} threads={} gpu={:?} batch={}x{} dim={} 耗时={:.2}s 吞吐={:.1} 句/s",
        out.len(),
        threads,
        gpu,
        batch_seqs,
        batch_tokens,
        out.first().map_or(0, Vec::len),
        dt,
        out.len() as f64 / dt
    );
    Ok(())
}
