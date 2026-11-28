//! 数据集加载
//!
//! 数据源是 `test/data/datasets/<id>.json`，由 `tools gen-dataset` 从
//! `data/corpus/l1/` 的语料展开而来。结构：
//!
//! ```json
//! { "id": "main", "sourceHash": "a46f982a...", "counts": {...},
//!   "memories": [{ "text": "...", "domain": "编程技术" }, ...],
//!   "queries":  [{ "q": "...", "expect": "..." }, ...] }
//! ```
//!
//! **前缀性质**：`memories(n)` 永远是 `memories(m)` 的前 n 项（n < m）。
//! 所有规模基准都依赖它——同一批球在不同规模下必须是同一批，
//! 否则「规模 × 指标」的对比没有意义。
//!
//! 这里不校验 `sourceHash`：语料一变，数据集就该重新生成，而重新生成
//! 是 `tools` 子命令的职责。加载阶段做校验只会让离线分析历史产物变难。

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Memory {
    pub text: String,
    #[serde(default)]
    pub domain: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Query {
    /// 查询文本
    pub q: String,
    /// 期望命中的领域。`scale` 用它算 domainHitRate。
    #[serde(default)]
    pub domain: String,
    /// 期望命中的具体记忆文本。`scenario` 用它算精确命中。
    /// 两者互斥：领域级基准看 `domain`，场景级基准看 `expect`。
    #[serde(default)]
    pub expect: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Dataset {
    pub id: String,
    #[serde(rename = "sourceHash", default)]
    pub source_hash: String,
    #[serde(default)]
    pub generator: serde_json::Value,
    #[serde(default)]
    pub counts: serde_json::Value,
    #[serde(default)]
    pub domains: Vec<String>,
    pub memories: Vec<Memory>,
    pub queries: Vec<Query>,
}

impl Dataset {
    /// 从 `test/data/datasets/<id>.json` 加载
    pub fn load(id: &str) -> Result<Self> {
        let path = dataset_path(id);
        let raw = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "读不到数据集 {}\n\
                 生成：./build.sh test-run -- tools gen-dataset {id} 100000",
                path.display()
            )
        })?;
        let ds: Dataset = serde_json::from_str(&raw)
            .with_context(|| format!("数据集 {} 解析失败", path.display()))?;
        Ok(ds)
    }

    /// 前 `n` 条记忆。超出总量时明确报错而不是静默截断——
    /// 静默截断会让「10 万球」的基准实际只跑了 8 万，数字还照样出。
    pub fn memories(&self, n: usize) -> Result<&[Memory]> {
        anyhow::ensure!(
            n <= self.memories.len(),
            "数据集 {} 只有 {} 条记忆，取不到 {n} 条",
            self.id,
            self.memories.len()
        );
        Ok(&self.memories[..n])
    }

    /// 前 `n` 条记忆的文本 + 全部查询文本。用于批量预计算向量。
    pub fn texts(&self, n: usize) -> Result<Vec<&str>> {
        let mut out: Vec<&str> = self.memories(n)?.iter().map(|m| m.text.as_str()).collect();
        out.extend(self.queries.iter().map(|q| q.q.as_str()));
        Ok(out)
    }

    /// 数据集体量摘要，写进 meta
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "sourceHash": self.source_hash,
            "memories": self.memories.len(),
            "queries": self.queries.len(),
            "domains": self.domains.len(),
        })
    }
}

pub fn dataset_path(id: &str) -> PathBuf {
    crate::paths::dataset_dir().join(format!("{id}.json"))
}
