//! 配置与场景声明
//!
//! 场景声明在 `test/config/scenarios/*.toml`，是**数据不是代码**：
//! 改参数不用重编译。Rust 侧只负责反序列化与分发。

use serde::{Deserialize, Serialize};
use std::path::Path;

/// 场景类别。这个枚举就是「冒烟 vs 基准」的显式边界。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// 有断言、可进 CI、失败即阻断
    Smoke,
    /// 只产数字，不判定对错
    Bench,
    /// 公开基准（Locomo / LongMemEval）
    Eval,
    /// 长跑场景（时间跨度模拟）
    Scenario,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Smoke => "smoke",
            Kind::Bench => "bench",
            Kind::Eval => "eval",
            Kind::Scenario => "scenario",
        }
    }
}

/// 一个场景的完整声明
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ScenarioDecl {
    pub meta: Meta,
    #[serde(default)]
    pub run: Run,
    #[serde(default)]
    pub assert: Assert,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Meta {
    pub name: String,
    pub kind: Kind,
    #[serde(default)]
    pub desc: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Run {
    /// 嵌入后端 profile（onnx / lms / http / gguf）
    #[serde(default)]
    pub profile: Option<String>,
    /// 透传给场景实现的参数
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Assert {
    #[serde(default)]
    pub exit_code: i32,
    /// 是否要求场景落盘 `checks` 字段。冒烟必须为 true。
    #[serde(default)]
    pub require_checks: bool,
}

impl Default for Assert {
    fn default() -> Self {
        Self {
            exit_code: 0,
            require_checks: false,
        }
    }
}

impl ScenarioDecl {
    /// 从 TOML 文件加载
    pub fn from_file(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("读取场景声明失败 {}: {e}", path.display()))?;
        let decl: Self = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("解析场景声明失败 {}: {e}", path.display()))?;
        Ok(decl)
    }

    /// 加载 `test/config/scenarios/` 下全部声明（按名字排序）
    pub fn load_all() -> anyhow::Result<Vec<(std::path::PathBuf, Self)>> {
        let dir = super::paths::config_dir().join("scenarios");
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            out.push((path.clone(), Self::from_file(&path)?));
        }
        out.sort_by(|a, b| a.1.meta.name.cmp(&b.1.meta.name));
        Ok(out)
    }

    /// 按名字查找
    pub fn find(name: &str) -> anyhow::Result<Self> {
        Self::load_all()?
            .into_iter()
            .find(|(_, d)| d.meta.name == name)
            .map(|(_, d)| d)
            .ok_or_else(|| {
                let names: Vec<String> = Self::load_all()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(_, d)| d.meta.name)
                    .collect();
                anyhow::anyhow!("找不到场景 `{name}`。可用：{}", names.join(", "))
            })
    }
}

/// 一次运行的元数据快照，写到 `runs/<dir>/meta.json`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunMeta {
    pub scenario: String,
    pub kind: Kind,
    pub started_at: String,
    pub elapsed_ms: u64,
    pub git: super::paths::GitInfo,
    #[serde(default)]
    pub params: serde_json::Value,
    #[serde(default)]
    pub checks: Vec<Check>,
    /// 全部断言是否通过。冒烟的 `[assert].require_checks` 读这个字段。
    #[serde(default)]
    pub checks_ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    #[serde(default)]
    pub detail: String,
}

impl Check {
    pub fn pass(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ok: true,
            detail: detail.into(),
        }
    }
    pub fn fail(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ok: false,
            detail: detail.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_smoke_decl() {
        let text = r#"
[meta]
name = "smoke-probe"
kind = "smoke"
desc = "部署守门员"

[run]
profile = "gguf"
args = ["--profile", "gguf"]

[assert]
exit_code = 0
require_checks = true
"#;
        let d: ScenarioDecl = toml::from_str(text).unwrap();
        assert_eq!(d.meta.name, "smoke-probe");
        assert_eq!(d.meta.kind, Kind::Smoke);
        assert!(d.assert.require_checks);
        assert_eq!(d.run.args, vec!["--profile", "gguf"]);
    }

    #[test]
    fn defaults_are_empty() {
        let text = r#"
[meta]
name = "x"
kind = "bench"
"#;
        let d: ScenarioDecl = toml::from_str(text).unwrap();
        assert!(d.run.args.is_empty());
        assert_eq!(d.assert.exit_code, 0);
        assert!(!d.assert.require_checks);
    }
}
