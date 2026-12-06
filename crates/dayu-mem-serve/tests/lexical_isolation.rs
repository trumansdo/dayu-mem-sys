//! 词面索引按 profile 隔离
//!
//! # 为什么这个测试必须存在
//!
//! 词面索引从「全局一个 `Arc<RwLock<Bm25Index>>`」改成「每 profile 一个库」，
//! 唯一的动机就是**不串味**。这个性质一旦回退，症状是「A 的球出现在 B 的
//! 检索结果里」——不报错、不崩溃，只是 B 的答案开始莫名其妙地引用 A 的
//! 内容。没有测试守着，回退不会被发现。
//!
//! 所以这里不测「能搜到」，只测「搜不到不该搜到的」。

use std::sync::Arc;

use dayu_domain::types::{BallId, Config};
use dayu_domain::traits::EmbeddingBackend;
use dayu_embedding::TestEmbeddingBackend;
use dayu_lexical::Bm25Params;
use dayu_mem_serve::state::Registry;

fn registry(dir: &std::path::Path) -> Registry {
    let backend: Arc<dyn EmbeddingBackend> = Arc::new(TestEmbeddingBackend::new(16));
    Registry::with_channels(
        Arc::new(Config::default()),
        backend,
        None,
        Some(Bm25Params::default()),
        dir.to_path_buf(),
        None,
    )
    .expect("构造 Registry")
}

#[tokio::test]
async fn profiles_have_separate_lexical_indexes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let reg = registry(dir.path());

    let a = reg.state("alpha").await.expect("打开 alpha");
    let b = reg.state("beta").await.expect("打开 beta");

    let lex_a = a.lexical.as_ref().expect("alpha 应有词面索引");
    let lex_b = b.lexical.as_ref().expect("beta 应有词面索引");

    // 两个 profile 必须是两个不同的库实例，不能是同一份
    assert!(
        !Arc::ptr_eq(lex_a, lex_b),
        "两个 profile 共用了同一个词面库实例"
    );

    lex_a
        .write()
        .expect("写锁")
        .upsert_ball(BallId(1), "连接池耗尽 上游超时")
        .expect("写入 alpha");

    // beta 里搜同样的词必须搜不到
    let hits_b = lex_b
        .read()
        .expect("读锁")
        .search("连接池耗尽", 10)
        .expect("检索 beta");
    assert!(
        hits_b.is_empty(),
        "beta 搜到了 alpha 的内容：{hits_b:?}"
    );

    // alpha 自己搜得到
    let hits_a = lex_a
        .read()
        .expect("读锁")
        .search("连接池耗尽", 10)
        .expect("检索 alpha");
    assert_eq!(hits_a.len(), 1, "alpha 应搜到自己的球");
}

#[tokio::test]
async fn profile_indexes_land_in_separate_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let reg = registry(dir.path());

    let a = reg.state("alpha").await.expect("打开 alpha");
    a.lexical
        .as_ref()
        .expect("词面索引")
        .write()
        .expect("写锁")
        .upsert_ball(BallId(1), "连接池耗尽")
        .expect("写入");

    // 文件名是约定的一部分：`{profile}_dayu_lex.tdb`。
    // 改命名会让已部署的 profile 找不到自己的索引，等同于数据丢失。
    let expected = dir.path().join("alpha_dayu_lex.tdb");
    assert!(
        expected.exists(),
        "alpha 的词面库不在约定路径 {expected:?}"
    );

    let unexpected = dir.path().join("beta_dayu_lex.tdb");
    assert!(
        !unexpected.exists(),
        "未打开的 profile 不应创建词面库文件"
    );
}

#[tokio::test]
async fn same_profile_twice_returns_same_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    let reg = registry(dir.path());

    let first = reg.state("alpha").await.expect("第一次打开");
    first
        .lexical
        .as_ref()
        .expect("词面索引")
        .write()
        .expect("写锁")
        .upsert_ball(BallId(1), "连接池耗尽")
        .expect("写入");

    // `Registry::state` 有缓存，第二次应拿到同一份 `ProfileState`
    let second = reg.state("alpha").await.expect("第二次打开");
    assert!(
        Arc::ptr_eq(&first, &second),
        "同一 profile 两次打开应返回同一个 ProfileState"
    );

    let hits = second
        .lexical
        .as_ref()
        .expect("词面索引")
        .read()
        .expect("读锁")
        .search("连接池耗尽", 10)
        .expect("检索");
    assert_eq!(hits.len(), 1, "第二次打开后仍应搜得到");
}
