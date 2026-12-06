//! dayu-embedding: 嵌入抽象与后端实现
//!
//! 提供 [`EmbeddingBackend`](dayu_domain::traits::EmbeddingBackend) 的四种实现：
//!
//! | 模块 | 类型 | 需 feature | 说明 |
//! |:--|:--|:--|:--|
//! | `ort` | `OrtEmbeddingBackend` | `onnx` | ONNX Runtime，需 `.onnx` + `.onnx_data` |
//! | `http` | `HttpBackend` | `http` | OpenAI 兼容 HTTP API |
//! | `gguf` | `GgufEmbeddingBackend` | `gguf` | 进程内 GGUF（`llama-cpp-2`） |
//! | `test` | `TestEmbeddingBackend` | `test-support` | 确定性哈希，仅测试 |
//!
//! 多向量（token 级）能力单独由
//! [`MultiVectorBackend`](dayu_domain::traits::MultiVectorBackend) 表达，
//! 目前只有 `gguf` 模块实现。
//!
//! # 为什么 GGUF 要自己编译 llama.cpp
//!
//! `llama-cpp-2` 的 `llama-cpp-sys-2` 用 cmake 编译 vendored llama.cpp 源码。
//! 尝试链接预编译的 `llama.dll` 会失败：符号都在，但结构体布局不兼容
//! （上游改字段即崩），表现为段错误而非链接错误。所以必须从源码编译。
//!
//! 代价：首次构建 10–20 分钟，需要 cmake + C++ 工具链。因此 `gguf`
//! **不是默认 feature**——只有 `dayu-mem-serve` 在需要本地模型时打开。

#[cfg(feature = "gguf")]
pub mod colbert;

#[cfg(feature = "gguf")]
pub mod gguf;
#[cfg(feature = "gguf")]
pub mod rerank;

#[cfg(feature = "onnx")]
pub mod ort;
#[cfg(feature = "onnx")]
pub use ort::OrtEmbeddingBackend;

#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "http")]
pub use http::HttpBackend;

#[cfg(feature = "gguf")]
pub use colbert::ColbertLinear;
#[cfg(feature = "gguf")]
pub use gguf::{GgufConfig, GgufEmbeddingBackend, GgufLogitScorer, GgufMultiVectorBackend, SlotScoreRequest, SlotScores};
#[cfg(feature = "gguf")]
pub use rerank::{GgufRerankBackend, RerankConfig};

#[cfg(feature = "test-support")]
pub mod test;
#[cfg(feature = "test-support")]
pub use test::TestEmbeddingBackend;
