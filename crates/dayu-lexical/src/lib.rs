//! 词面（BM25）索引的持久化存储
//!
//! # 为什么落库而不是内存
//!
//! 早期版本把倒排表放在内存（`HashMap<String, HashMap<BallId, u32>>`），
//! 进程启动时从球的 `content_list` 全量重建。三个问题：
//!
//! 1. **多 profile 串味**：索引是全局单例，`profile_a` 的词会出现在
//!    `profile_b` 的检索结果里，评测时 100 个 profile 互相污染
//! 2. **内存无上限**：10 万球 × 40 词 ≈ 200 MB，不可回收
//! 3. **重建昂贵**：读 10 万条 payload + 分词 + 建表，5–10 秒。
//!    评测 100 个 profile 就是 8–17 分钟纯等待
//!
//! 「可重建」是兜底手段，不是常规路径。落库之后：
//!
//! - 每个 profile 一个独立库文件，天然隔离
//! - 内存只剩 TriviumDB 的 memtable 缓存，可控
//! - 启动即用，不需要重建
//!
//! # 数据模型
//!
//! 全部用 `payload` 存，向量填零（词面不需要向量，但 TriviumDB 是向量库）：
//!
//! | 节点 | NodeId | payload |
//! |:--|:--|:--|
//! | 词节点 | `fnv("lex:t:{term}")` | `{"t": term, "p": {"<ball>": tf}}` |
//! | 球词表 | `fnv("lex:b:{ball}")` | `{"n": len, "t": [term, ...]}` |
//! | 统计 | `fnv("lex:stats")` | `{"n": doc_count, "l": total_len}` |
//!
//! 球词表节点是**更新必需的**：改一个球的文本时要知道它上一次有哪些词，
//! 否则旧词永远留在倒排表里，`df` 越算越大，`idf` 越算越小。
//!
//! # 写入为什么能接受
//!
//! 一个球约 40 个词，一次写入要读 40 个词节点 + 写回。听起来慢，但：
//!
//! - 全部在**一个事务**里，一次 fsync（`docs/36` §`commit_tx`）
//! - 一轮归档 20 个球 = 800 次内存读写 + 1 次落盘
//!
//! 真正贵的是 fsync 次数，不是读写次数。

mod store;
mod token;

pub use store::{denormalize_bm25, Bm25Params, LexicalStore, LEX_DIM, NORMALIZE_SCALE};
pub use token::tokenize;

use thiserror::Error;

/// 词面索引错误
#[derive(Debug, Error)]
pub enum LexicalError {
    /// TriviumDB 操作失败
    #[error("词面索引库操作失败：{0}")]
    Db(String),
    /// payload 结构不符合预期（库里被外部写坏了）
    #[error("词面索引 payload 损坏：{0}")]
    Corrupt(String),
    /// 词典版本与库不一致
    ///
    /// 不自动重建：重建要重读全部球，代价大且需要球内容，`LexicalStore`
    /// 自己没有。交给调用方决定——建库时清空重建，生产时报警人工处理。
    #[error("词典版本不一致：库内 {stored}，当前 {current}。需要重建词面索引")]
    DictMismatch { stored: String, current: String },
}
