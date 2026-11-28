//! 离线分析：只读 `test/artifacts/` 下的历史产物，不建库、不调引擎
//!
//! 这些场景的共同点：**不需要重新跑引擎**，只是把已有 `meta.json` /
//! `result.json` 聚合起来。所以它们不占 GPU、不耗嵌入配额，可以随时跑。
//!
//! ```text
//! cargo xt bench compare --scenario bench-scale --field hitRate
//! cargo xt bench rate --last 10
//! ```

use anyhow::Result;

use crate::config::Kind;
use crate::harness::{write_meta, Checks, Timer};
use crate::paths::{self, ArtifactDir};

/// 一次历史运行的元信息 + 结果，按需读取
struct Run {
    dir_name: String,
    started_at: String,
    elapsed_ms: u64,
    result: Option<serde_json::Value>,
}

impl Run {
    fn load(d: &ArtifactDir) -> Self {
        let meta: serde_json::Value = paths::read_json(&d.meta_path())
            .ok()
            .flatten()
            .unwrap_or(serde_json::Value::Null);
        let result = paths::read_json::<serde_json::Value>(&d.result_path())
            .ok()
            .flatten();
        Self {
            dir_name: d.name.clone(),
            started_at: meta["startedAt"]
                .as_str()
                .unwrap_or(&d.name)
                .to_string(),
            elapsed_ms: meta["elapsedMs"].as_u64().unwrap_or(0),
            result,
        }
    }
}

/// 读全部历史运行，按 `startedAt` 升序（目录名兜底），取最近 `last` 条
fn load_recent(scenario: &str, last: usize) -> Result<Vec<Run>> {
    let mut runs: Vec<Run> = paths::list_artifacts()?
        .iter()
        .map(Run::load)
        .filter(|r| r.dir_name.starts_with(scenario))
        .collect();
    runs.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    let n = runs.len();
    Ok(runs.split_off(n.saturating_sub(last)))
}

// ==================== compare ====================

/// 对比同场景多次运行：把 `result.json` 里某个数值字段拉成表
///
/// 不做统计检验：同场景多次运行通常是**参数不同**，不是同分布的重复采样，
/// 算置信区间没有意义。看趋势就行。
pub async fn compare(args: &[String]) -> Result<bool> {
    let scenario = crate::smoke::probe::arg_value(args, "--scenario")
        .unwrap_or_else(|| "bench-scale".to_string());
    let field =
        crate::smoke::probe::arg_value(args, "--field").unwrap_or_else(|| "hitRate".to_string());
    let last: usize = crate::smoke::probe::arg_num(args, "--last").unwrap_or(20);

    let runs = load_recent(&scenario, last)?;
    anyhow::ensure!(!runs.is_empty(), "没有找到场景 `{scenario}` 的历史运行");

    println!("\n{:<40} {:>12} {:>10}", "运行", field, "耗时ms");
    println!("{}", "-".repeat(64));
    let mut series = Vec::new();
    for r in &runs {
        let v = r
            .result
            .as_ref()
            .and_then(|x| get_path(x, &field))
            .and_then(|x| x.as_f64());
        println!(
            "{:<40} {:>12} {:>10}",
            r.dir_name,
            v.map(|x| format!("{x:.4}")).unwrap_or_else(|| "-".into()),
            r.elapsed_ms
        );
        series.push(serde_json::json!({
            "run": r.dir_name,
            "value": v,
            "elapsedMs": r.elapsed_ms,
        }));
    }
    println!();

    let out = paths::new_artifact("compare", Some(&format!("{scenario}-{field}")))?;
    paths::write_json(&out.result_path(), &series)?;
    write_meta(
        &out,
        "bench-compare",
        Kind::Bench,
        &Timer::start(),
        serde_json::json!({ "scenario": scenario, "field": field, "count": series.len() }),
        &Checks::new(),
    )?;
    Ok(true)
}

/// 按 `a.b.c` 取嵌套字段
fn get_path<'a>(v: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    path.split('.').try_fold(v, |acc, k| acc.get(k))
}

// ==================== rate ====================

/// 相关率趋势：从 `bench-relevance` 历史里拉 `overall.*` 指标
///
/// `--merge` 跑出来的也混在里面，靠 `merged` 字段区分，不靠目录名——
/// 目录名会随 tag 格式变。
pub async fn rate(args: &[String]) -> Result<bool> {
    let last: usize = crate::smoke::probe::arg_num(args, "--last").unwrap_or(20);

    let runs: Vec<Run> = load_recent("relevance", last)?
        .into_iter()
        .filter(|r| r.result.is_some())
        .collect();
    anyhow::ensure!(!runs.is_empty(), "没有 relevance 历史运行");

    println!(
        "\n{:<40} {:>6} {:>8} {:>8} {:>9} {:>9} {:>6}",
        "运行", "球数", "meanCos", "p50", "precision", "recall", "合并"
    );
    println!("{}", "-".repeat(92));

    let mut rows = Vec::new();
    for r in &runs {
        let res = r.result.as_ref().expect("已过滤");
        let o = &res["overall"];
        let num = |k: &str| o[k].as_f64();
        let f = |k: &str| {
            num(k)
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "-".into())
        };
        let merged = res["merged"].as_bool().unwrap_or(false);
        println!(
            "{:<40} {:>6} {:>8} {:>8} {:>9} {:>9} {:>6}",
            r.dir_name,
            res["balls"].as_u64().unwrap_or(0),
            f("meanCos"),
            f("cosP50"),
            f("precision20"),
            f("recall20"),
            if merged { "是" } else { "否" }
        );
        rows.push(serde_json::json!({
            "run": r.dir_name,
            "balls": res["balls"],
            "merged": merged,
            "meanCos": num("meanCos"),
            "cosP50": num("cosP50"),
            "precision20": num("precision20"),
            "recall20": num("recall20"),
            "randomBaselineCos": num("randomBaselineCos"),
        }));
    }
    println!();

    let out = paths::new_artifact("relevance-rate", None)?;
    paths::write_json(&out.result_path(), &rows)?;
    write_meta(
        &out,
        "bench-relevance-rate",
        Kind::Bench,
        &Timer::start(),
        serde_json::json!({ "count": rows.len() }),
        &Checks::new(),
    )?;
    Ok(true)
}
