//! 切分错误。

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ChunkError {
    /// 嵌入后端失败。`split` 会把这种情况降级为纯规则切分，只有调用方显式
    /// 要求「嵌入不可降级」时才向上抛出。
    #[error("嵌入失败：{0}")]
    Embedding(String),

    /// 配置非法（阈值越界、上限为零等）。在 `ChunkConfig::validate` 中前置检查。
    #[error("配置非法：{0}")]
    Config(String),

    /// 切分结果违反物理不变量（偏移越界、拼接不等于原文）。
    /// 这是内部实现缺陷，正常输入不应触发。
    #[error("切分结果不合法：{0}")]
    Invariant(String),

    /// tokenizer 加载或编码失败。
    #[error("tokenizer 失败：{0}")]
    Tokenizer(String),
}

impl From<dayu_domain::error::EmbeddingError> for ChunkError {
    fn from(e: dayu_domain::error::EmbeddingError) -> Self {
        ChunkError::Embedding(e.to_string())
    }
}
