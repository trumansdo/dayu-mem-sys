//! 验证 GGUF 后端能真实加载模型并产出向量
//!
//! ```bash
//! build.bat example
//! ```
//!
//! 环境变量：
//! - `DAYU_GGUF_MODEL`：`.gguf` 路径（默认 bge-m3）
//! - `DAYU_COLBERT_DIR`：ColBERT 权重目录（可选）

use dayu_domain::traits::{EmbeddingBackend, MultiVectorBackend};
use dayu_embedding::{GgufConfig, GgufEmbeddingBackend, GgufMultiVectorBackend};
use std::path::PathBuf;

fn cos(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    dot / (na * nb)
}

fn maxsim(a: &[&[f32]], b: &[&[f32]]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    a.iter()
        .map(|va| b.iter().map(|vb| cos(va, vb)).fold(f32::MIN, f32::max))
        .sum::<f32>()
        / a.len() as f32
}

fn to_rows(mv: &dayu_domain::multivec::MultiVector) -> Vec<Vec<f32>> {
    mv.view()
        .map(|m| m.tokens().map(<[f32]>::to_vec).collect())
        .unwrap_or_default()
}

fn to_refs(v: &[Vec<f32>]) -> Vec<&[f32]> {
    v.iter().map(Vec::as_slice).collect()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = std::env::var("DAYU_GGUF_MODEL")
        .unwrap_or_else(|_| r"E:\data\.lmstudio\gpustack\bge-m3-GGUF\bge-m3-FP16.gguf".into());
    let colbert_dir = std::env::var("DAYU_COLBERT_DIR").ok().map(PathBuf::from);

    let cfg = GgufConfig {
        model_path: PathBuf::from(&model),
        colbert_dir,
        ..Default::default()
    };

    println!("[load] {model}");
    let single = GgufEmbeddingBackend::new(cfg)?;
    let multi = single.multi_vector();

    println!(
        "[dim] dense={} token={}",
        single.dimension(),
        multi.token_dim()
    );

    let q = "记忆系统的语义召回";
    let r = "向量检索可以提升语义匹配的准确率";
    let u = "记忆宫殿是一种古老的记忆术";

    let emb = single
        .embed_batch(&[q.to_string(), r.to_string(), u.to_string()])
        .await?;
    println!("\n[dense 余弦]");
    println!("  q~related   = {:.4}", cos(&emb[0], &emb[1]));
    println!("  q~unrelated = {:.4}", cos(&emb[0], &emb[2]));

    let mvs = multi
        .encode_tokens_batch(&[q.to_string(), r.to_string(), u.to_string()])
        .await?;
    println!(
        "\n[token 数] q={} r={} u={}",
        mvs[0].token_count(),
        mvs[1].token_count(),
        mvs[2].token_count()
    );

    let (rq, rr, ru) = (to_rows(&mvs[0]), to_rows(&mvs[1]), to_rows(&mvs[2]));

    println!("\n[ColBERT MaxSim]");
    println!("  q~related   = {:.4}", maxsim(&to_refs(&rq), &to_refs(&rr)));
    println!("  q~unrelated = {:.4}", maxsim(&to_refs(&rq), &to_refs(&ru)));

    Ok(())
}
