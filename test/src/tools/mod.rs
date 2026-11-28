//! 数据与语料工具：不跑测试，只造数据 / 迁移缓存
//!
//! 与 `bench`/`eval` 的分工：这些命令产出的东西**跨运行存活**（数据集、
//! 语料库、迁移后的缓存），而不是一次运行的数字。

use anyhow::Result;

pub mod gen_dataset;
pub mod scenario_gen;
pub mod scenario_queries;

pub fn dispatch(name: &str, args: &[String]) -> Result<()> {
    match name {
        "gen-dataset" => gen_dataset::run(args),
        "scenario-gen" => scenario_gen::run(args),
        "scenario-queries" => scenario_queries::run(args),
        other => anyhow::bail!(
            "未知工具 `{other}`。可用：gen-dataset / scenario-gen / scenario-queries\n\
             （corpus 已内联到 corpus_data.rs；migrate-cache 无迁移对象，已删除）"
        ),
    }
}
