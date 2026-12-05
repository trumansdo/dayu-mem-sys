//! dayu 测试与基准
//!
//! 四类资产严格分离（见 `test/README.md`）：
//!   - `src/`      可执行逻辑
//!   - `data/`     数据资产（跨运行存活）
//!   - `config/`   配置与场景声明
//!   - `runs/`     运行产物（整目录可删）

pub mod bench;
pub mod cache;
pub mod config;
pub mod corpus;
pub mod corpus_data;
pub mod dataset;
pub mod eval;
pub mod harness;
pub mod logging;
pub mod paths;
pub mod scenario;
pub mod smoke;
pub mod stats;
pub mod synth;
pub mod tools;
pub mod synth_data;
