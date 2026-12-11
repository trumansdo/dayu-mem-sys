//! 错误类型定义
//!
//! 每个模块有独立错误枚举，通过 thiserror 派生 Display + Error。

use crate::types::{BallId, PipeId};
use thiserror::Error;

// ============================================================
// 值错误（newtype 构造失败）
// ============================================================

#[derive(Debug, Error)]
pub enum ValueError {
    #[error("管道粗细超出范围：{0}，要求 (0, 1]")]
    PipeWeightOutOfRange(f64),

    #[error("水量为负：{0}")]
    NegativeWater(f64),

    #[error("相关性超出范围：{0}，要求 [0, 1]")]
    RelevanceOutOfRange(f64),

    #[error("球大小为负：{0}")]
    NegativeSize(f64),

    #[error("损失率超出范围：{0}，要求 [0, 1)")]
    LossRateOutOfRange(f64),
}

// ============================================================
// 存储错误
// ============================================================

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("球不存在：{0:?}")]
    BallNotFound(BallId),

    #[error("管道不存在：{0:?}")]
    PipeNotFound(PipeId),

    #[error("事务失败：{0}")]
    TransactionFailed(String),

    /// 版本冲突：期望 {expected}，实际 {actual}
    ///
    /// **无抛出点**。早期设计里由结算事务的 revision 比对产生，该方案未实现
    /// （见 `Ball::revision` 的说明与 `docs/07` §3.5），并发安全靠「写入侧
    /// 不读旧值」而非事后检测。保留变体是为了不动 `StorageError` 的 match
    /// 面，将来如果真需要冲突检测再启用。
    #[error("版本冲突：期望 {expected}，实际 {actual}")]
    VersionConflict { expected: u64, actual: u64 },

    #[error("I/O 错误：{0}")]
    Io(String),

    #[error("序列化错误：{0}")]
    Serialization(String),

    #[error("内部错误：{0}")]
    Internal(String),

    #[error("维度不匹配：期望 {expected}，实际 {actual}")]
    DimensionMismatch { expected: usize, actual: usize },

    #[error("操作未实现（骨架占位）")]
    Unsupported,
}

// ============================================================
// 判别器错误
// ============================================================

#[derive(Debug, Error)]
pub enum JudgeError {
    #[error("模型未加载")]
    ModelNotLoaded,

    #[error("推理失败：{0}")]
    InferenceFailed(String),

    #[error("输出解析失败：{0}")]
    OutputParseFailed(String),

    #[error("输入过长：{tokens} token，上限 {limit}")]
    InputTooLong { tokens: usize, limit: usize },

    #[error("后端不可用")]
    BackendUnavailable,

    /// 后端初始化失败（加载模型、校验 tokenizer、配置缺失等）
    ///
    /// 与 [`JudgeError::BackendUnavailable`] 的区别：后者是「能力不存在」
    /// （如没开 `onnx` feature），前者是「能力存在但这次没起来」，
    /// 通常带有可操作的细节（路径、token id、缺哪个字段）。
    #[error("后端初始化失败：{0}")]
    BackendInit(String),
}

// ============================================================
// 嵌入错误
// ============================================================

#[derive(Debug, Error)]
pub enum EmbeddingError {
    #[error("模型未加载")]
    ModelNotLoaded,

    #[error("分词失败：{0}")]
    TokenizationFailed(String),

    #[error("推理失败：{0}")]
    InferenceFailed(String),

    #[error("维度不匹配：期望 {expected}，实际 {actual}")]
    DimensionMismatch { expected: usize, actual: usize },
}

// ============================================================
// 流动/结算错误
// ============================================================

#[derive(Debug, Error)]
pub enum FlowError {
    #[error("没有起始球（无球超过阈值，正常状态非故障）")]
    NoStartingBalls,

    #[error("超过最大流动深度：{0}")]
    MaxDepthExceeded(usize),

    #[error("超过最大点亮球数：{0}")]
    MaxLitBallsExceeded(usize),

    #[error("存储错误：{0}")]
    Storage(#[from] StorageError),

    #[error("嵌入错误：{0}")]
    Embedding(#[from] EmbeddingError),
}

#[derive(Debug, Error)]
pub enum SettleError {
    #[error("没有可结算的点亮球")]
    NoLitBalls,

    #[error("存储错误：{0}")]
    Storage(#[from] StorageError),

    #[error("结算时版本冲突")]
    VersionConflict,
}

// ============================================================
// 核心错误（dayu-core 门面）
// ============================================================

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("存储：{0}")]
    Storage(#[from] StorageError),

    #[error("判别器：{0}")]
    Judge(#[from] JudgeError),

    #[error("嵌入：{0}")]
    Embedding(#[from] EmbeddingError),

    #[error("流动：{0}")]
    Flow(#[from] FlowError),

    #[error("结算：{0}")]
    Settle(#[from] SettleError),

    #[error("取值：{0}")]
    ValueError(#[from] ValueError),

    #[error("配置：{0}")]
    Config(String),

    #[error("未初始化")]
    NotInitialized,
}
