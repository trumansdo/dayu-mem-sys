//! 诊断：`cos` 与 `maxsim_norm` 是否在同一尺度上
//!
//! `combined = cos + β·max(0, maxsim_norm − cos)` 的前提是两者可比。
//! 若 `maxsim_norm` 系统性地低于 `cos`，`max(0, ...)` 恒为 0，
//! 多向量通道**永不生效**——β 调多大都没用。
//!
//! 本程序输出两个量的分布，用来判断是否需要尺度校正。
//!
//! ```powershell
//! pwsh -NoProfile -File build.ps1 diag
//! ```

use dayu_domain::math::cosine_similarity;
use dayu_domain::multivec::maxsim_norm;
use dayu_domain::traits::{EmbeddingBackend, MultiVectorBackend};
use dayu_embedding::{GgufConfig, GgufEmbeddingBackend, GgufMultiVectorBackend};
use std::path::PathBuf;

const DOCS: &[&str] = &[
    "HTTP 502 是网关错误，说明上游服务返回了无效响应",
    "HTTP 504 是网关超时，说明上游服务没在时限内响应",
    "PostgreSQL 的连接池默认上限是 100，超过会排队",
    "MySQL 的连接池默认上限是 151，超过会报错",
    "TLS 1.3 把握手往返从 2-RTT 降到 1-RTT",
    "TLS 1.2 需要两次往返才能完成握手",
    "Kubernetes 的 liveness probe 失败会重启容器",
    "Kubernetes 的 readiness probe 失败会摘除流量",
    "数据库的 MVCC 用版本链实现读不阻塞写",
    "数据库的行锁在读已提交隔离级别下会阻塞写",
    "缓存穿透可以用布隆过滤器挡住不存在的 key",
    "缓存雪崩要靠随机过期时间打散失效时刻",
    "向量数据库的 HNSW 索引用多层图加速近邻搜索",
    "向量数据库的 IVF 索引用聚类分桶减少比较次数",
    "熔断器有三种状态：关闭、打开、半开",
    "熔断器打开后直接拒绝请求，不再访问下游",
    "限流算法有令牌桶和漏桶两种",
    "令牌桶允许突发流量，按固定速率补充令牌",
    "记忆的遗忘曲线遵循指数衰减，与访问间隔有关",
    "记忆宫殿是一种古老的记忆术，靠空间联想",
];

const QUERIES: &[&str] = &[
    "网关报错了怎么办",
    "PG 最大连接数",
    "TLS 1.3 握手几次",
    "令牌桶 漏桶 区别",
    "久了为什么就记不住",
];

fn pct(v: &mut [f32], p: f64) -> f32 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((v.len() - 1) as f64 * p).round() as usize;
    v[idx]
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = std::env::var("DAYU_GGUF_MODEL")
        .unwrap_or_else(|_| r"E:\data\.lmstudio\gpustack\bge-m3-GGUF\bge-m3-FP16.gguf".into());
    let colbert = std::env::var("DAYU_COLBERT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("test/data/weights"));

    let dense = GgufEmbeddingBackend::new(GgufConfig {
        model_path: PathBuf::from(&model),
        colbert_dir: None,
        ..Default::default()
    })?;
    let mv = GgufMultiVectorBackend::new(GgufConfig {
        model_path: PathBuf::from(&model),
        colbert_dir: Some(colbert),
        ..Default::default()
    })?;

    eprintln!("[dim] dense={} token={}", dense.dimension(), mv.token_dim());

    // 文档侧
    let mut doc_vecs = Vec::with_capacity(DOCS.len());
    let mut doc_mvs = Vec::with_capacity(DOCS.len());
    for d in DOCS {
        doc_vecs.push(dense.embed(d).await?);
        doc_mvs.push(mv.encode_tokens(d).await?);
    }

    let mut all_cos = Vec::new();
    let mut all_ms = Vec::new();
    let mut wins = 0usize;
    let mut total = 0usize;

    println!(
        "\n{:<20} {:>6} {:>8} {:>8} {:>6}",
        "query", "doc", "cos", "maxsim", "ms>cos"
    );
    println!("{}", "-".repeat(54));

    for q in QUERIES {
        let qv = dense.embed(q).await?;
        let qmv = mv.encode_tokens(q).await?;
        let q_mat = qmv.view();

        for (i, dv) in doc_vecs.iter().enumerate() {
            let cos = f64::from(cosine_similarity(&qv, dv).unwrap_or(0.0));
            let ms = match (q_mat, doc_mvs[i].view()) {
                (Some(a), Some(b)) => maxsim_norm(a, b).map_or(0.0, f64::from),
                _ => 0.0,
            };
            all_cos.push(cos as f32);
            all_ms.push(ms as f32);
            total += 1;
            if ms > cos {
                wins += 1;
            }
            if i < 4 {
                println!(
                    "{:<20} {:>6} {:>8.4} {:>8.4} {:>6}",
                    &q.chars().take(18).collect::<String>(),
                    i,
                    cos,
                    ms,
                    if ms > cos { "✓" } else { "" }
                );
            }
        }
    }

    let stat = |v: &mut Vec<f32>, name: &str| {
        let n = v.len() as f32;
        let mean = v.iter().sum::<f32>() / n;
        println!(
            "{:<10} mean={:.4} p10={:.4} p50={:.4} p90={:.4} min={:.4} max={:.4}",
            name,
            mean,
            pct(v, 0.10),
            pct(v, 0.50),
            pct(v, 0.90),
            v.first().copied().unwrap_or(0.0),
            v.last().copied().unwrap_or(0.0)
        );
    };

    println!("\n===== 分布（{} 对）=====", total);
    stat(&mut all_cos, "cos");
    stat(&mut all_ms, "maxsim");

    println!(
        "\nmaxsim > cos 的比例：{}/{} = {:.1}%",
        wins,
        total,
        wins as f64 / total as f64 * 100.0
    );
    println!("\n结论：若该比例极低，`max(0, maxsim - cos)` 恒为 0，多向量通道永不生效。");

    Ok(())
}
