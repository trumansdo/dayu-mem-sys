//! 文本切分：把任意长度的自然语言文本切成可注入大禹的语义单元。
//!
//! 设计见 `docs/33-文本切分与注入.md` 第十一节（方案定稿 v2）。
//!
//! # 分层
//!
//! | 模块 | 职责 | 需要嵌入 |
//! |:--|:--|:--|
//! | [`tier`] | 长度分档 五个长度档 + 超大档 索引球 | 否 |
//! | [`sentence`] | 中文切句（代码块/引号/小数点保护） | 否 |
//! | [`boundary`] | 相邻句余弦 + 3 句平滑 | 是（传入向量） |
//! | [`merge`] | 语义合并 + 长度截断 | 是（传入向量） |
//! | [`tokenizer`] | 真实 token 计数 | 否 |
//! | [`pipeline`] | 全流程编排 | 是（调用后端） |
//!
//! 算法层（`sentence` / `boundary` / `merge` / `tier`）不持有嵌入后端，
//! 向量由调用方传入，因此可以脱离网络单测。只有 [`pipeline::chunk_text`]
//! 需要真实后端。
//!
//! # 快速上手
//!
//! ```ignore
//! let counter = TokenCounter::from_file("…/tokenizer.json")?;
//! let cfg = ChunkConfig::default().with_tokenizer(counter);
//! let tier_cfg = TierConfig::default();
//!
//! let outcome = chunk_text(text, &backend, &cfg, &tier_cfg, "user_input").await?;
//! for seg in outcome.segments {
//!     // seg.text / seg.embedding 直接喂给 create_turn_balls_batch
//! }
//! ```

pub mod boundary;
pub mod config;
pub mod error;
pub mod fragment;
pub mod merge;
pub mod pipeline;
pub mod script;
mod sentence;
pub mod strategies;
pub mod tier;
pub mod tokenizer;

pub use boundary::{ThresholdMode, cohesion, cosine, detect_boundaries, detect_boundaries_with};
pub use config::{ChunkConfig, LengthFn, char_length};
pub use error::ChunkError;
pub use merge::{Segment, build_segments, build_segments_from_cuts};
pub use pipeline::{
    ChunkOutcome, ChunkStrategy, MIN_COHESION, MIN_INFORMATION_DENSITY, Skipped, chunk_text, chunk_text_batch,
    chunk_text_with,
};
pub use script::{ScriptKind, detect_script};
pub use sentence::{Sentence, split_sentences};
pub use strategies::{WindowMinimaConfig, split_by_percentile, split_by_window_minima};
pub use tier::{IndexBall, Tier, TierConfig, build_index_ball, classify, information_density};
pub use tokenizer::TokenCounter;
