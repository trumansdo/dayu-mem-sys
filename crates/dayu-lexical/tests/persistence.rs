//! 词面库的持久性与隔离
//!
//! 这两条是「落库」这个改动的全部理由，必须单独验证：
//!
//! 1. **重启后索引还在**——内存索引重启即失，旧球搜不到，只能靠全库重建；
//!    落库后重建不再必要。
//! 2. **两个库互不可见**——同一份内存索引被多个 profile 共享时，
//!    A 的球会出现在 B 的检索结果里。

use dayu_domain::BallId;
use dayu_lexical::{Bm25Params, LexicalStore};

/// 写 → 关 → 重开 → 还能搜到，且分数一致
#[test]
fn survives_reopen() {
    let dir = tempfile::tempdir().expect("tmpdir");
    let path = dir.path().join("lex.tdb");

    let first_score = {
        let mut store = LexicalStore::open(&path, Bm25Params::default()).expect("open");
        store
            .upsert_ball(BallId(1), "支付网关连接池耗尽")
            .expect("upsert");
        store
            .upsert_ball(BallId(2), "CSS 选择器优先级")
            .expect("upsert");
        assert_eq!(store.doc_count().expect("count"), 2);

        let hits = store.search("连接池", 10).expect("search");
        assert_eq!(hits.len(), 1, "只有第一个球含该词");
        assert_eq!(hits[0].0, BallId(1));
        hits[0].1
    }; // store 在这里 drop，库文件关闭

    let mut store = LexicalStore::open(&path, Bm25Params::default()).expect("reopen");
    assert_eq!(store.doc_count().expect("count"), 2, "统计应保留");

    let hits = store.search("连接池", 10).expect("search");
    assert_eq!(hits.len(), 1, "重开后仍能搜到");
    assert_eq!(hits[0].0, BallId(1));
    assert!(
        (hits[0].1 - first_score).abs() < 1e-9,
        "分数应一致：{first_score} vs {}",
        hits[0].1
    );

    // 新写入也要能进同一个库
    store
        .upsert_ball(BallId(3), "连接池又满了")
        .expect("upsert after reopen");
    let hits = store.search("连接池", 10).expect("search");
    assert_eq!(hits.len(), 2, "重开后写入应与旧数据共存");
}

/// 两个路径 = 两个库，互相看不见
#[test]
fn separate_stores_are_isolated() {
    let dir = tempfile::tempdir().expect("tmpdir");
    let mut a = LexicalStore::open(&dir.path().join("a.tdb"), Bm25Params::default()).expect("a");
    let mut b = LexicalStore::open(&dir.path().join("b.tdb"), Bm25Params::default()).expect("b");

    a.upsert_ball(BallId(1), "profile A 的秘密").expect("a");
    b.upsert_ball(BallId(1), "profile B 的内容").expect("b");

    let hits_a = a.search("秘密", 10).expect("search a");
    let hits_b = b.search("秘密", 10).expect("search b");

    assert_eq!(hits_a.len(), 1, "A 能搜到自己的");
    assert!(hits_b.is_empty(), "B 不应搜到 A 的词");

    assert_eq!(a.doc_count().expect("a"), 1);
    assert_eq!(b.doc_count().expect("b"), 1, "统计也各算各的");
}

/// 清空后应彻底搜不到
#[test]
fn clear_removes_everything() {
    let (mut store, _dir) = LexicalStore::open_tempdir().expect("store");
    store.upsert_ball(BallId(1), "苹果香蕉").expect("1");
    store.upsert_ball(BallId(2), "汽车轮胎").expect("2");
    assert_eq!(store.doc_count().expect("count"), 2);

    store.clear().expect("clear");

    assert_eq!(store.doc_count().expect("count"), 0, "统计应归零");
    assert!(store.search("苹果", 10).expect("search").is_empty());
    assert!(store.search("汽车", 10).expect("search").is_empty());

    // 清空后还能重新写入
    store.upsert_ball(BallId(3), "苹果派").expect("re-add");
    assert_eq!(store.doc_count().expect("count"), 1);
    assert_eq!(store.search("苹果", 10).expect("search").len(), 1);
}

/// 重复索引同一个球不应让文档数虚增（upsert 语义）
///
/// 两段文本故意**不共享任何字**：分词是汉字 unigram + bigram，
/// 「第一次写入」与「第二次写入」共享「第」「次」两字，搜「第一次」
/// 仍会因 unigram 命中而返回非零分——那是设计使然，不是残留。
#[test]
fn reindex_does_not_double_count() {
    let (mut store, _dir) = LexicalStore::open_tempdir().expect("store");
    store.upsert_ball(BallId(7), "苹果香蕉").expect("1");
    store.upsert_ball(BallId(7), "汽车轮胎").expect("2");
    assert_eq!(store.doc_count().expect("count"), 1);

    let hits = store.search("苹果", 10).expect("search");
    assert!(hits.is_empty(), "旧文本的词应被清掉，实际 {hits:?}");
    let hits = store.search("汽车", 10).expect("search");
    assert_eq!(hits.len(), 1);
}
