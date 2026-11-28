//! 基准：只产数字，不判定对错
//!
//! 与 `smoke` 的分工：smoke 有断言、失败即红、可进 CI；bench 永远退出码 0，
//! 产物是一张表。这个区别由场景声明的 `[assert]` 段显式承载，而不是靠目录名。

pub mod dedupe_threshold;
pub mod merge_offline;
pub mod merge_write;
pub mod offline;
pub mod scale;
pub mod sweep;
pub mod relevance;
pub mod matrix;
pub mod reinforce_check;
pub mod scale_density;
pub mod synth_check;
pub mod tune;
