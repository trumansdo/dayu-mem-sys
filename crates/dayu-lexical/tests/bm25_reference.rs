//! BM25 公式对照：拿 `bm25` crate 当独立参照，验证我们的打分没写偏。
//!
//! ## 为什么需要这个测试
//!
//! `store.rs` 里的 `search()` 是按 Wikipedia 公式自己实现的。公式抄错、
//! `avgdl` 算错、`df` 漏更新，都不会 panic——只会让相关的结果悄悄排到
//! 后面。单测断言「分数等于某个具体值」没有意义（那只是把当前实现的输出
//! 抄一遍），必须找**独立实现**来对拍。
//!
//! ## 对拍方式
//!
//! 1. 同一批**纯小写英文单词**文档（避开中文分词差异，也避开 `bm25` crate
//!    默认的 stemming / 停用词处理——选的都是不会被改写的简单词）
//! 2. 两边各自建索引
//! 3. 同一查询，比**排序**（严格相等）和**分数比值**（反归一化后比）
//!
//! 比排序而不是比绝对分数，是因为两边的 IDF 变体可能不同（Lucene 的
//! `+1` 版本 vs 原始版本），但只要是同一个单调变换，排序必然一致。
//!
//! 我们的 `search()` 把分数压到了 `[0, 1)`（`1 - exp(-x/8)`），参照实现
//! 返回原始分。所以比值对照前要先 `denormalize_bm25()` 还原。
//!
//! ## 已知差异
//!
//! `bm25` crate 的 `avgdl` 用「有意义的 token 数」（去掉停用词后），我们的
//! 用「全部 token 数」。所以本文档集里**不能出现停用词**，否则 `avgdl`
//! 不同，分数比值就不可比了。

use bm25::{Embedder, EmbedderBuilder, Language, ScoredDocument, Scorer};
use dayu_domain::BallId;
use dayu_lexical::{denormalize_bm25, LexicalStore};

/// 文档集：全部是小写、4 字母以上、无复数变化、无停用词的单词。
///
/// 刻意让词频分布不均匀（`alpha` 出现在 3 篇、`zeta` 只出现 2 篇），
/// 这样才能区分 IDF 有没有生效。
const CORPUS: &[&str] = &[
    "alpha beta gamma delta",
    "alpha alpha beta epsilon",
    "gamma delta zeta eta",
    "beta gamma theta iota",
    "alpha delta kappa lambda",
    "epsilon zeta theta mu",
    "delta epsilon gamma nu",
];

const QUERIES: &[&str] = &["alpha", "gamma", "beta delta", "zeta", "epsilon theta"];

fn doc_id(index: usize) -> BallId {
    BallId(index as u64 + 1)
}

fn build_ours() -> (LexicalStore, tempfile::TempDir) {
    let (mut store, dir) = LexicalStore::open_tempdir().expect("建临时索引");
    for (i, text) in CORPUS.iter().enumerate() {
        store.upsert_ball(doc_id(i), text).expect("写入文档");
    }
    (store, dir)
}

fn build_reference() -> (Embedder, Scorer<BallId>) {
    let embedder = EmbedderBuilder::with_fit_to_corpus(Language::English, CORPUS).build();
    let mut scorer = Scorer::<BallId>::new();
    for (i, text) in CORPUS.iter().enumerate() {
        scorer.upsert(&doc_id(i), embedder.embed(text));
    }
    (embedder, scorer)
}

#[test]
fn ranking_matches_reference() {
    let (ours, _dir) = build_ours();
    let (embedder, scorer) = build_reference();

    for query in QUERIES {
        let our_hits = ours.search(query, CORPUS.len()).expect("查询");

        let ref_hits: Vec<ScoredDocument<BallId>> = scorer.matches(&embedder.embed(query));

        // 不能要求 id 序列严格相等：两边都有一批分数完全相同的文档（同一
        // 词、同一 tf、同一长度），平局怎么排是各实现自己的事。真正该对上的
        // 是「分数分组」：按分数降序切段，每段内的 id 集合必须相等。
        let our_groups = group_by_score(our_hits.iter().map(|(id, s)| (*id, *s)));
        let ref_groups = group_by_score(ref_hits.iter().map(|d| (d.id, f64::from(d.score))));

        assert_eq!(
            our_groups.len(),
            ref_groups.len(),
            "查询 {query:?}: 分数段数不同\n我们的: {our_groups:?}\n参照的: {ref_groups:?}"
        );
        for (i, (our, reference)) in our_groups.iter().zip(&ref_groups).enumerate() {
            assert_eq!(
                our, reference,
                "查询 {query:?} 第 {i} 分数段的文档集合不一致\n我们的: {our_groups:?}\n参照的: {ref_groups:?}"
            );
        }
    }
}

/// 按分数降序切段，每段是「分数相同（相对容差 1e-6）」的 id 集合。
///
/// 用相对容差而不是严格相等：两边一个用 `f32` 一个用 `f64`，累加顺序
/// 也可能不同，末位必然有差。
fn group_by_score(items: impl Iterator<Item = (BallId, f64)>) -> Vec<Vec<BallId>> {
    let mut sorted: Vec<(BallId, f64)> = items.collect();
    sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let mut groups: Vec<Vec<BallId>> = Vec::new();
    let mut current_score = f64::NAN;
    for (id, score) in sorted {
        let same = (score - current_score).abs() <= current_score.abs().max(1.0) * 1e-6;
        if groups.is_empty() || !same {
            groups.push(Vec::new());
            current_score = score;
        }
        if let Some(last) = groups.last_mut() {
            last.push(id);
        }
    }
    for group in &mut groups {
        group.sort();
    }
    groups
}

#[test]
fn score_ratios_match_reference() {
    let (ours, _dir) = build_ours();
    let (embedder, scorer) = build_reference();

    for query in QUERIES {
        let our_hits = ours.search(query, CORPUS.len()).expect("查询");
        if our_hits.is_empty() {
            continue;
        }
        // 反归一化：把 `1 - exp(-x/8)` 还原成原始 BM25 分，才能和参照实现比。
        let our_raw: Vec<(BallId, f64)> = our_hits
            .iter()
            .map(|(id, s)| (*id, denormalize_bm25(*s)))
            .collect();
        let our_top = our_raw[0].1;

        let ref_hits = scorer.matches(&embedder.embed(query));
        let ref_top = f64::from(ref_hits[0].score);

        // 逐文档比「相对于第一名的比值」。绝对分数可能因 IDF 变体不同而整体
        // 缩放，但比值只受 tf 归一化和 df 影响——这两处写错一定露馅。
        for (id, raw) in &our_raw {
            let Some(reference) = ref_hits.iter().find(|d| d.id == *id) else {
                panic!("查询 {query:?}: 参照实现里没有 {id:?}");
            };
            let our_ratio = raw / our_top;
            let ref_ratio = f64::from(reference.score) / ref_top;
            assert!(
                (our_ratio - ref_ratio).abs() < 1e-3,
                "查询 {query:?} 文档 {id:?}: 比值 {our_ratio:.6} vs {ref_ratio:.6}"
            );
        }
    }
}

#[test]
fn avgdl_matches_reference() {
    let (ours, _dir) = build_ours();
    let (embedder, _) = build_reference();

    // 我们的 avgdl 是「全部 token 数 / 文档数」；`bm25` crate 是「有意义的
    // token 数 / 文档数」。本文档集不含停用词，两者应当相等。
    let total: usize = CORPUS.iter().map(|t| t.split_whitespace().count()).sum();
    let expected = total as f32 / CORPUS.len() as f32;

    assert_eq!(ours.doc_count().expect("文档数"), CORPUS.len());
    assert!(
        (embedder.avgdl() - expected).abs() < 1e-6,
        "参照 avgdl {} vs 手算 {expected}",
        embedder.avgdl()
    );
}
