//! 三种语义边界策略的独立实现，用于对比验证。
//!
//! 每个策略都是对某个真实库的**完整移植**，不做简化：
//!
//! - [`percentile`]：`chunkshop-rs 1.0.0-rc6` 的 `SemanticChunker`
//! - [`window_minima`]：`julienne 0.1.0` 的 `SemanticChunker`
//!
//! 与 [`crate::boundary::detect_boundaries`]（绝对阈值，本项目自写）并列，
//! 供 `tests/compare.rs` 做四方对比。
//!
//! # 为什么单独成模块
//!
//! 三者对「嵌入什么」的假设不同：
//!
//! | 策略 | 嵌入对象 | 判据 |
//! |:--|:--|:--|
//! | 绝对阈值 | 单句 | `cos < θ` |
//! | percentile | 单句 | `1-cos >= P95` |
//! | window_minima | **滑动窗口** | 平滑后**局部极小** |
//!
//! 嵌入对象不同意味着调用次数不同（窗口策略要重新嵌入窗口文本），
//! 无法共用一条流水线。分开实现，各自完整，才能公平对比。

pub mod percentile;
pub mod window_minima;

pub use percentile::split_by_percentile;
pub use window_minima::{WindowMinimaConfig, split_by_window_minima};
