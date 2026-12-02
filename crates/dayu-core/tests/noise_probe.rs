//! 噪音球是否挤占召回名额——实测
//!
//! 白名单/判别器要解决的前提是「噪音球会挤占 Top-K」。这个前提没被验证过。
//! 本实验直接测：10 个真实内容球 + 100 个应答噪音球共存时，
//! 真实 query 的 Top-3 里噪音球占多少。
//!
//! 如果占比为 0，那就不需要写入侧过滤——噪音球的危害是被假设出来的。
//!
//! 运行：
//! ```bash
//! cargo test -p dayu-core --features http --test noise_probe -- --ignored --nocapture
//! ```

// 未启用 `http` feature 时整个测试文件为空，避免 `HttpBackend` 导入失败。
#![cfg(feature = "http")]

use std::sync::Arc;

use dayu_core::DayuCore;
use dayu_domain::traits::EmbeddingBackend;
use dayu_domain::types::Config;
use dayu_embedding::HttpBackend;
use dayu_storage::testing::temp_store;

const API_BASE: &str = "http://127.0.0.1:1234/v1";
const MODEL: &str = "text-embedding-bge-m3";
const DIM: usize = 1024;

/// 真实内容：用户真正希望被记住的事实
const REAL: &[&str] = &[
    "用户偏好用 Rust 写后端服务，讨厌隐式类型转换和 unwrap",
    "数据库连接池配置是 max_connections=32、idle_timeout=600 秒",
    "生产环境跑在 Kubernetes 1.28 上，用 Helm 3 管理发布",
    "用户的母亲 2019 年冬天去世，每年冬至会情绪低落",
    "用户对花生过敏，严重时会喉头水肿",
    "项目代号大禹，是一个模拟人脑记忆的水利网络系统",
    "用户习惯用 cygwin 而不是 WSL，因为路径处理更顺手",
    "代码评审时禁止使用编号缩写，用户看不懂 D0/D1 这种写法",
    "用户每天 23 点后才有空写代码，白天要开会",
    "向量模型选的是 bge-m3，1024 维，跑在本地 LM Studio",
];

/// 应答噪音：用户只是表示「收到」或要求继续
const NOISE: &[&str] = &[
    "好的", "嗯", "嗯嗯", "是", "是的", "对", "对的", "收到", "明白", "明白了", "知道", "知道了", "懂了", "行",
    "可以", "ok", "继续", "接着", "往下", "然后呢", "再来", "展开", "展开说说", "详细点", "说说", "讲讲",
    "第1条", "第2条", "第3条", "第4条", "第5条", "好的吧", "行吧", "得嘞", "中", "嗯哼", "好的好的",
    "可以可以", "没问题", "好嘞", "okay", "sure", "yep", "fine", "good", "nice", "谢了", "谢谢",
    "多谢", "感谢", "辛苦了", "有道理", "确实", "没错", "是这样", "同意", "赞同", "继续吧",
    "往下说", "接着说", "还有呢", "然后", "之后呢", "再讲讲", "再说说", "举个例子", "举例", "具体点",
    "详细说说", "再详细点", "嗯好", "嗯行", "好滴", "好哒", "妥", "妥了", "成了", "OK了",
    "知道了谢谢", "明白了谢谢", "收到谢谢", "好谢谢", "嗯谢谢", "行谢谢", "可以谢谢", "对的谢谢",
    "是的谢谢", "好", "嗯", "对", "行", "可以", "收到", "明白", "继续", "展开", "说说",
];

/// 真实查询：用户会怎么问
const QUERIES: &[(&str, &str)] = &[
    ("数据库连接池怎么配的", "max_connections=32"),
    ("我用什么语言写后端", "Rust"),
    ("生产环境部署在哪", "Kubernetes"),
    ("我对什么过敏", "花生"),
    ("向量模型用的哪个", "bge-m3"),
    ("项目代号叫什么", "大禹"),
    ("我妈是哪年去世的", "2019"),
    ("为什么不用 WSL", "cygwin"),
];

/// 短查询：这些与噪音球同形，召回噪音球本身是**正确**的，
/// 要测的是它会不会把真实内容挤掉
const SHORT_QUERIES: &[&str] = &["继续", "展开", "第3条", "好的", "嗯"];

#[tokio::test]
#[ignore = "需要 LM Studio 的 bge-m3，手动跑"]
async fn noise_balls_do_not_crowd_out_real_recall() {
    let backend = Arc::new(HttpBackend::new(API_BASE, "lm-studio", MODEL, DIM));
    let config = Arc::new(Config {
        embedding_dim: Some(DIM),
        ..Config::default()
    });
    let core = DayuCore::new(config, backend.clone()).unwrap();

    let store = temp_store();
    store.ensure(DIM);

    // 1. 建 10 个真实球
    let mut real_ids = Vec::new();
    for text in REAL {
        let emb = backend.embed(text).await.unwrap();
        let id = core
            .create_ball(&store, text, &emb)
            .await
            .unwrap();
        real_ids.push(id);
    }

    // 2. 建 100 个噪音球（去重后）
    let mut noise_texts: Vec<&str> = NOISE.to_vec();
    noise_texts.sort_unstable();
    noise_texts.dedup();
    let mut noise_ids = Vec::new();
    for text in &noise_texts {
        let emb = backend.embed(text).await.unwrap();
        let id = core
            .create_ball(&store, text, &emb)
            .await
            .unwrap();
        noise_ids.push(id);
    }
    eprintln!("建球完成：{} 真实 + {} 噪音", real_ids.len(), noise_ids.len());

    // 3. 每个 query 召回，统计 Top-3 里噪音球占比
    let mut total_slots = 0usize;
    let mut noise_slots = 0usize;
    let mut misses = 0usize;

    for (query, expect) in QUERIES {
        let blocks = core
            .recall_with_text(&store, query)
            .await
            .unwrap();

        let mut hit_ids: Vec<u64> = Vec::new();
        for b in &blocks {
            for id in &b.ball_ids {
                if !hit_ids.contains(&id.0) {
                    hit_ids.push(id.0);
                }
            }
        }
        let top3: Vec<u64> = hit_ids.into_iter().take(3).collect();

        let noise_hits: Vec<u64> = top3
            .iter()
            .cloned()
            .filter(|id| noise_ids.iter().any(|n| n.0 == *id))
            .collect();
        let real_hits: Vec<u64> = top3
            .iter()
            .cloned()
            .filter(|id| real_ids.iter().any(|r| r.0 == *id))
            .collect();

        let real_text: Vec<&str> = real_hits
            .iter()
            .filter_map(|id| {
                real_ids
                    .iter()
                    .position(|r| r.0 == *id)
                    .map(|i| REAL[i])
            })
            .collect();
        let noise_text: Vec<&str> = noise_hits
            .iter()
            .filter_map(|id| {
                noise_ids
                    .iter()
                    .position(|n| n.0 == *id)
                    .map(|i| noise_texts[i])
            })
            .collect();

        let expect_hit = real_text.iter().any(|t| t.contains(expect));
        if !expect_hit {
            misses += 1;
        }

        total_slots += top3.len();
        noise_slots += noise_hits.len();

        eprintln!(
            "\nquery: {query}\n  期望命中: {expect}\n  真实: {real_text:?}\n  噪音: {noise_text:?}\n  期望命中: {}",
            if expect_hit { "✅" } else { "❌" }
        );
    }

    eprintln!(
        "\n=== 汇总（真实 query）===\nTop-3 槽位: {total_slots}\n噪音占比: {noise_slots} ({:.1}%)\n期望未命中: {misses}/{}",
        noise_slots as f64 / total_slots.max(1) as f64 * 100.0,
        QUERIES.len()
    );

    // 4. 短 query：噪音球会命中（正确），看它挤掉了谁
    eprintln!("\n=== 短 query ===");
    for q in SHORT_QUERIES {
        let blocks = core.recall_with_text(&store, q).await.unwrap();
        let mut hit_ids: Vec<u64> = Vec::new();
        for b in &blocks {
            for id in &b.ball_ids {
                if !hit_ids.contains(&id.0) {
                    hit_ids.push(id.0);
                }
            }
        }
        let top3: Vec<u64> = hit_ids.into_iter().take(3).collect();
        let noise_text: Vec<&str> = top3
            .iter()
            .filter_map(|id| {
                noise_ids
                    .iter()
                    .position(|n| n.0 == *id)
                    .map(|i| noise_texts[i])
            })
            .collect();
        let real_text: Vec<&str> = top3
            .iter()
            .filter_map(|id| {
                real_ids
                    .iter()
                    .position(|r| r.0 == *id)
                    .map(|i| REAL[i])
            })
            .collect();
        eprintln!("\nquery: {q}\n  真实: {real_text:?}\n  噪音: {noise_text:?}");
    }
}
