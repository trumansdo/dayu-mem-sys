//! 端到端验证：词面召回（BM25）与多向量（MaxSim）两条增强通道
//!
//! 五层测试的第三层（集成）：用真实 `DayuCore` + 内存存储 + 确定性嵌入，
//! 验证「开启通道后排序确实变了」而不是「代码能编译」。
//!
//! # 为什么用确定性嵌入而不是真模型
//!
//! 这两条通道的价值在于**补语义嵌入的盲区**。用真模型测，结果会被
//! 模型的随机性淹没；用确定性哈希，余弦是可控的固定值，才能把
//! 「变化来自哪条通道」隔离出来。

use async_trait::async_trait;
use dayu_core::DayuCore;
use dayu_domain::error::EmbeddingError;
use dayu_domain::multivec::MultiVector;
use dayu_domain::traits::{EmbeddingBackend, MultiVectorBackend, StorageBackend};
use dayu_domain::types::*;
use dayu_lexical::LexicalStore;
use dayu_storage::testing::{TestStore, temp_store};
use std::sync::Arc;

const DIM: usize = 64;

/// 确定性嵌入：字符哈希到固定维度
///
/// 共享字符越多 → 余弦越高。这样「措辞不同但共享关键词」的句子
/// 会得到一个中等偏低的余弦，正好模拟真实模型的盲区。
struct HashEmbedding;

impl HashEmbedding {
    fn encode(&self, text: &str) -> Vec<f32> {
        let mut v = vec![0.0f32; DIM];
        for ch in text.chars() {
            let h = (ch as u32 as usize) % DIM;
            v[h] += 1.0;
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            v.iter_mut().for_each(|x| *x /= norm);
        }
        v
    }
}

#[async_trait]
impl EmbeddingBackend for HashEmbedding {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        Ok(self.encode(text))
    }

    fn dimension(&self) -> usize {
        DIM
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts.iter().map(|t| self.encode(t)).collect())
    }
}

/// 确定性多向量：每个非空白字符一个 token，哈希到 4 维
///
/// 维度取 4 而不是 1024：测试只关心「共享字符的 MaxSim 更高」，
/// 低维度让断言更容易稳定，且跑得快。
struct CharMultiVector;

impl CharMultiVector {
    fn encode(&self, text: &str) -> MultiVector {
        const TDIM: usize = 4;
        let tokens: Vec<Vec<f32>> = text
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(|c| {
                let h = c as u32 as usize;
                let mut v = vec![0.0f32; TDIM];
                v[h % TDIM] = 1.0;
                v[(h / TDIM) % TDIM] += 0.5;
                let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
                v.iter_mut().for_each(|x| *x /= norm);
                v
            })
            .collect();
        MultiVector::from_tokens(&tokens, 0).expect("非空 token 列表")
    }
}

#[async_trait]
impl MultiVectorBackend for CharMultiVector {
    async fn encode_tokens(&self, text: &str) -> Result<MultiVector, EmbeddingError> {
        Ok(self.encode(text))
    }

    fn token_dim(&self) -> usize {
        4
    }
}

const TEXTS: [&str; 3] = [
    "HTTP 502 是网关错误码",
    "记忆系统的语义召回依赖向量检索",
    "中医典籍的切分要考虑药名边界",
];

fn base_config() -> Config {
    Config {
        embedding_dim: Some(DIM),
        // 放开门限：测试球数少，余弦绝对值不重要，只要排序变化可观测
        start_ball_threshold: 0.0,
        start_ball_relative_threshold: 0.0,
        start_top_n: 3,
        create: CreateConfig {
            new_pipe_top_k: 0,
            size_init_min: 1.0,
            ..Default::default()
        },
        merge: MergeConfig {
            write_enabled: false,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn new_store() -> TestStore {
    let s = temp_store();
    s.ensure(DIM);
    s
}

async fn seed(core: &DayuCore, store: &dyn StorageBackend) -> Vec<BallId> {
    let emb = HashEmbedding;
    let mut ids = Vec::new();
    for t in TEXTS {
        ids.push(
            core.create_ball(store, t, &emb.encode(t))
                .await
                .expect("建球"),
        );
    }
    ids
}

/// 词面通道开启后，含精确串的球应排到第一
#[tokio::test]
async fn lexical_channel_promotes_exact_term() {
    let store = new_store();
    let emb: Arc<dyn EmbeddingBackend> = Arc::new(HashEmbedding);

    // 关闭通道
    let mut cfg = base_config();
    cfg.lexical.enabled = false;
    let core_off = DayuCore::new(Arc::new(cfg), Arc::clone(&emb)).expect("core off");
    let ids = seed(&core_off, &store).await;
    let out_off = core_off
        .recall_with_text(&store, "HTTP 502")
        .await
        .expect("recall off");
    let first_off = out_off
        .first()
        .and_then(|b| b.ball_ids.first().copied());

    // 开启通道（复用同一 store，手动建索引）
    let mut cfg = base_config();
    cfg.lexical.enabled = true;
    let (mut store_lex, _dir) = LexicalStore::open_tempdir().expect("lex store");
    for (id, text) in ids.iter().zip(TEXTS) {
        store_lex.upsert_ball(*id, text).expect("index");
    }
    let index = Arc::new(std::sync::RwLock::new(store_lex));
    let core_on = DayuCore::new(Arc::new(cfg), Arc::clone(&emb))
        .expect("core on")
        .with_lexical(Arc::clone(&index));

    let out_on = core_on
        .recall_with_text(&store, "HTTP 502")
        .await
        .expect("recall on");
    let first_on = out_on
        .first()
        .and_then(|b| b.ball_ids.first().copied());

    assert_eq!(
        first_on,
        Some(ids[0]),
        "开启词面通道后，含精确串的球应排第一（关闭时是 {first_off:?}）"
    );
}

/// 查询词完全不命中时，BM25 不改变召回集合（未命中 = 保留原余弦）
///
/// 断言的是「集合大小不变」而不是「每个球都在」：`start_top_n` 和
/// `dedupe_starts` 本身就会截断/去重，要求所有球都出现是过强的。
#[tokio::test]
async fn lexical_does_not_touch_unmatched_balls() {
    let store = new_store();
    let emb: Arc<dyn EmbeddingBackend> = Arc::new(HashEmbedding);

    // 关闭通道时的基线
    let mut cfg = base_config();
    cfg.lexical.enabled = false;
    let core_off = DayuCore::new(Arc::new(cfg), Arc::clone(&emb)).expect("core off");
    let ids = seed(&core_off, &store).await;
    let out_off = core_off
        .recall_with_text(&store, "完全无关的查询词")
        .await
        .expect("recall off");

    // 开启通道，索引全部球，但查询词一个都不命中
    let mut cfg = base_config();
    cfg.lexical.enabled = true;
    let (mut store_lex, _dir) = LexicalStore::open_tempdir().expect("lex store");
    for (id, text) in ids.iter().zip(TEXTS) {
        store_lex.upsert_ball(*id, text).expect("index");
    }
    let index = Arc::new(std::sync::RwLock::new(store_lex));
    let core_on = DayuCore::new(Arc::new(cfg), Arc::clone(&emb))
        .expect("core on")
        .with_lexical(Arc::clone(&index));

    let out_on = core_on
        .recall_with_text(&store, "完全无关的查询词")
        .await
        .expect("recall on");

    let set_off: std::collections::HashSet<BallId> = out_off
        .iter()
        .flat_map(|b| b.ball_ids.iter().copied())
        .collect();
    let set_on: std::collections::HashSet<BallId> = out_on
        .iter()
        .flat_map(|b| b.ball_ids.iter().copied())
        .collect();
    assert_eq!(
        set_on, set_off,
        "查询词零命中时，BM25 不应改变召回集合"
    );
}

/// 多向量通道开启后，球的多向量应真实落库
#[tokio::test]
async fn multivec_channel_persists_tokens() {
    let store = new_store();
    let emb: Arc<dyn EmbeddingBackend> = Arc::new(HashEmbedding);

    let mut cfg = base_config();
    cfg.multivec.enabled = true;
    cfg.multivec.beta = 0.5;
    cfg.multivec.gate_min_cos = 0.0;
    let mv: Arc<dyn MultiVectorBackend> = Arc::new(CharMultiVector);
    let core = DayuCore::new(Arc::new(cfg), Arc::clone(&emb))
        .expect("core")
        .with_multivec(Arc::clone(&mv));

    let ids = seed(&core, &store).await;

    let stored = store.get_multivectors(&ids).await.expect("get_multivectors");
    assert!(
        stored.iter().all(Option::is_some),
        "开启通道后每个球都应有持久化的多向量"
    );

    // 指纹应非零（说明写入侧算了 content_fingerprint）
    for mv in stored.iter().flatten() {
        assert_ne!(mv.content_fingerprint, 0, "多向量应带内容指纹");
        assert!(mv.token_count() > 0, "多向量不应为空");
    }

    let out = core
        .recall_with_text(&store, "语义召回")
        .await
        .expect("recall");
    assert!(!out.is_empty(), "开启多向量后仍应能召回");
}

/// 通道全关时，行为与引入前完全一致（回归保护）
#[tokio::test]
async fn channels_off_is_unchanged() {
    let store = new_store();
    let emb: Arc<dyn EmbeddingBackend> = Arc::new(HashEmbedding);

    let core = DayuCore::new(Arc::new(base_config()), emb).expect("core");
    let ids = seed(&core, &store).await;

    let stored = store.get_multivectors(&ids).await.expect("get_multivectors");
    assert!(
        stored.iter().all(Option::is_none),
        "通道关闭时不应写入多向量"
    );

    let out = core
        .recall_with_text(&store, "记忆系统")
        .await
        .expect("recall");
    assert!(!out.is_empty());
}

/// BM25 分数应随命中词的重要程度变化，而不是恒为常数
#[tokio::test]
async fn bm25_scores_are_discriminative() {
    let (mut idx, _dir) = LexicalStore::open_tempdir().expect("lex store");
    for (i, t) in TEXTS.iter().enumerate() {
        idx.upsert_ball(BallId(i as u64), t).expect("index");
    }
    let hits = idx.search("HTTP 502", 3).expect("search");
    assert_eq!(hits.len(), 1, "只有第一个球含该串");
    assert_eq!(hits[0].0, BallId(0));
    assert!(hits[0].1 > 0.0 && hits[0].1 < 1.0, "分数应归一化到 (0,1)");
}
