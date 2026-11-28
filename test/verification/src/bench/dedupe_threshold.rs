//! 校准「起始球去重」阈值：不同近似程度的句对余弦
//!
//! `start_dedupe_threshold` 该定在哪，取决于「同一件事的两次记录」与「两件不同的事」
//! 在嵌入空间里的余弦分布。这个脚本只测句对，不建库。
//!
//! ```text
//! cargo xt bench dedupe --profile onnx
//! ```
//!
//! 判定逻辑：重复类（完全副本 + 同义改写）的最低余弦应当高于不同类
//! （同主题不同角度 / 同领域 / 跨领域 / 语义反转 / 不同对象）的最高余弦。
//! 两者之间的空档就是可用阈值区间。**如果两类重叠，单一阈值无法区分**——
//! 这时要按实际取舍，而不是硬取中点。

use anyhow::Result;

use crate::cache::CacheMeta;
use crate::config::{Kind, ScenarioDecl};
use crate::harness::{write_meta, Checks, Harness, Timer};
use crate::paths;
use crate::stats::cos;

/// 十组句对，覆盖从「完全副本」到「跨领域无关」的近似度谱
const PAIRS: [(&str, &str, &str); 10] = [
    (
        "完全副本（加口语前缀）",
        "CI 上 clippy 开了 -D warnings，任何警告都过不了",
        "记一下：CI 上 clippy 开了 -D warnings，任何警告都过不了",
    ),
    ("同义改写（换词）", "我喜欢吃辣", "我爱吃辣"),
    (
        "同义改写（口语/书面）",
        "这个功能上线三个月使用率不到百分之二",
        "该功能上线3个月使用率不足2%",
    ),
    (
        "同事实不同细节",
        "炖牛肉要先焯水去血沫，再小火慢炖两个小时",
        "牛肉要焯水去沫，炖两个小时",
    ),
    ("同主题不同角度", "跑步对膝盖冲击大", "游泳对膝盖友好"),
    ("同句换一个词（语义反转）", "我喜欢辣的食物", "我不喜欢辣的食物"),
    ("同词不同对象", "用户喜欢辣的食物", "用户喜欢甜的食物"),
    (
        "同领域不同内容",
        "订单表加了联合索引，查询变快",
        "订单表的主从延迟到了三秒",
    ),
    ("同领域相关但独立", "跑步要热身", "跑步要选缓冲好的鞋"),
    ("跨领域无关", "订单表加了联合索引", "炖牛肉要先焯水"),
];

/// 判定为「同一件事」的类别
fn is_dup(label: &str) -> bool {
    label.contains("完全副本") || label.contains("同义改写")
}

/// 判定为「不同的事」的类别
fn is_diff(label: &str) -> bool {
    ["同主题不同角度", "同领域", "跨领域", "语义反转", "不同对象"]
        .iter()
        .any(|k| label.contains(k))
}

pub async fn run(args: &[String]) -> Result<bool> {
    let profile = crate::smoke::probe::arg_value(args, "--profile").unwrap_or_else(|| "http".to_string());
    let decl = ScenarioDecl::find("bench-dedupe")?;
    let timer = Timer::start();
    let run = paths::new_artifact("dedupe-threshold", Some(&profile))?;

    let h = Harness::init(&profile, run.clone(), |_| {}, false).await?;

    // 去重后嵌入：同一句话在 PAIRS 里可能出现两次
    let mut texts: Vec<&str> = Vec::new();
    for (_, a, b) in PAIRS {
        if !texts.contains(&a) {
            texts.push(a);
        }
        if !texts.contains(&b) {
            texts.push(b);
        }
    }

    // 句对不来自数据集：用文本自身的 sha1 做 sourceHash，改了句子就换缓存
    let source_hash = {
        use sha1::{Digest, Sha1};
        let mut hasher = Sha1::new();
        for t in &texts {
            hasher.update(t.as_bytes());
        }
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let meta = CacheMeta::new(&profile, &profile, h.dim, "dedupe-pairs", source_hash);
    let emb = h.embed_cached(&texts, meta, 32).await?;

    let vec_of = |t: &str| -> Result<&Vec<f32>> {
        let i = texts
            .iter()
            .position(|x| *x == t)
            .ok_or_else(|| anyhow::anyhow!("文本未嵌入：{t}"))?;
        Ok(&emb.vectors[i])
    };

    let mut rows: Vec<(&str, f64)> = Vec::with_capacity(PAIRS.len());
    for (label, a, b) in PAIRS {
        let c = cos(vec_of(a)?, vec_of(b)?)
            .ok_or_else(|| anyhow::anyhow!("`{label}` 的余弦无法计算（零向量或维度不符）"))?;
        rows.push((label, c));
    }
    rows.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap_or(std::cmp::Ordering::Equal));

    println!("=== 句对余弦（{profile}，dim={}）===", h.dim);
    println!("{:<26} | 余弦", "类别");
    for (label, c) in &rows {
        println!("{label:<26} | {c:.4}");
    }

    let min_dup = rows
        .iter()
        .filter(|(l, _)| is_dup(l))
        .map(|(_, c)| *c)
        .fold(f64::INFINITY, f64::min);
    let max_diff = rows
        .iter()
        .filter(|(l, _)| is_diff(l))
        .map(|(_, c)| *c)
        .fold(f64::NEG_INFINITY, f64::max);

    println!(
        "\n重复类最低余弦 {min_dup:.4}，不同类最高余弦 {max_diff:.4}，空档 {:.4}",
        min_dup - max_diff
    );
    if min_dup > max_diff {
        println!("建议 start_dedupe_threshold ∈ ({max_diff:.3}, {min_dup:.3}]");
    } else {
        println!(
            "⚠️ 两类有重叠，单一阈值无法完全区分，需按实际取舍（当前 start_dedupe_threshold 见 config/base.toml）"
        );
    }

    let result: Vec<_> = rows
        .iter()
        .map(|(l, c)| serde_json::json!({ "label": l, "cos": c }))
        .collect();
    paths::write_json(&run.result_path(), &result)?;
    write_meta(
        &run,
        &decl.meta.name,
        Kind::Bench,
        &timer,
        serde_json::json!({
            "profile": profile,
            "dim": h.dim,
            "cache": emb.cache_path,
            "minDup": min_dup,
            "maxDiff": max_diff,
        }),
        &Checks::new(),
    )?;

    println!("\n产物：{}", paths::rel(&run.dir));
    Ok(true)
}
