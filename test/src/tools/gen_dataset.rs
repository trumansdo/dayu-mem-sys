//! 数据集生成：把人工语料铺成一份落地数据集
//!
//! ```text
//! cargo xt tools gen-dataset                 # id=main，100000 条
//! cargo xt tools gen-dataset main 100000
//! ```
//!
//! 产物 `test/data/datasets/<id>.json` 是**派生物**（.gitignore），可从语料
//! 逐字节重建。为什么要落地而不是每次现算：
//!
//! 1. 测试读「同一份文件」，数据集边界可见可审
//! 2. `sourceHash` 把「语料 + 展开规则 + 生成器」钉住，改了任一处能检测出陈旧
//! 3. 向量缓存的键含 `sourceHash`，重新生成 = 自动换代，不用手工清缓存
//!
//! **确定性**：本模块不含随机数。同样的语料 + 参数 → 逐字节相同输出。
//! 要做「另一个数据集」，改 `corpus_data.rs` 的人工语料再重跑。

use anyhow::{Context, Result};

use crate::corpus;
use crate::corpus_data;
use crate::dataset::{Dataset, Memory, Query};
use crate::paths;

pub fn run(args: &[String]) -> Result<()> {
    let id = args.first().cloned().unwrap_or_else(|| "main".to_string());
    let max: usize = match args.get(1) {
        Some(s) => s.parse().context("条数必须是正整数")?,
        None => 100_000,
    };

    anyhow::ensure!(
        !id.is_empty()
            && id
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'),
        "数据集 id 非法：{id}（只允许小写字母/数字/下划线/短横线，且不能以符号开头）"
    );
    anyhow::ensure!(max > 0, "条数必须为正");

    let t0 = std::time::Instant::now();
    let memories: Vec<Memory> = corpus::expand(max);
    let queries: Vec<Query> = corpus::queries()
        .into_iter()
        .map(|(q, domain)| Query {
            q,
            domain,
            expect: String::new(),
        })
        .collect();

    let ds = Dataset {
        id: id.clone(),
        source_hash: corpus::source_hash(),
        generator: serde_json::json!({
            "script": "test/src/tools/gen_dataset.rs",
            "params": { "maxMemories": max },
        }),
        // 不写 createdAt：时间戳会让「同参数重跑逐字节相同」失效，
        // 而可复现正是这份文件存在的理由。生成时间看 mtime 就够。
        counts: serde_json::json!({
            "memories": memories.len(),
            "queries": queries.len(),
            "domains": corpus_data::DOMAINS.len(),
        }),
        domains: corpus_data::DOMAINS.iter().map(|s| s.to_string()).collect(),
        memories,
        queries,
    };

    let dir = paths::dataset_dir();
    std::fs::create_dir_all(&dir)?;
    let out = dir.join(format!("{id}.json"));
    // 用紧凑 JSON：10 万条记忆下 pretty 会多出 ~30% 体积，且这里没人读原文
    paths::write_json(&out, &ds)?;

    let bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    println!("已生成 {}", paths::rel(&out));
    println!(
        "  id={}  sourceHash={}  记忆 {} / 查询 {} / 领域 {}",
        ds.id,
        &ds.source_hash[..8.min(ds.source_hash.len())],
        ds.counts["memories"],
        ds.counts["queries"],
        ds.counts["domains"],
    );
    println!(
        "  {:.1} MB，耗时 {}ms",
        bytes as f64 / 1_048_576.0,
        t0.elapsed().as_millis()
    );
    println!(
        "\n向量缓存键：<backend>-<model>-<dim>-{}-{}",
        id,
        &ds.source_hash[..8.min(ds.source_hash.len())]
    );
    Ok(())
}
