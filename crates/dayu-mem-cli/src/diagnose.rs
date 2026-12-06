//! 诊断：从指标文件算真实信号
//!
//! 原先 `dayu diagnose` 输出一段硬编码 JSON（`ratio: 0.0`、`status: skeleton_ready`），
//! 那是「命令能跑」的占位，不是诊断——它永远说「一切正常」。
//!
//! 这里读 `{log_dir}/metrics.*.jsonl`，按指标名聚合，跑 `dayu_observability`
//! 里那三条纯函数规则，输出真实结论。没有指标文件时明确说「无数据」，
//! 而不是编一个 0.0 出来。

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use dayu_domain::types::Config;
use dayu_observability::{Diagnosis, diagnose_loss_dominant, diagnose_loss_saturation, diagnose_supplement_weak};
use serde_json::{Value, json};

/// 诊断结果
pub struct Report {
    pub samples: usize,
    pub files: usize,
    pub signals: Vec<Diagnosis>,
    /// 算出来的原始指标，便于人工核对
    pub metrics: HashMap<String, f64>,
}

/// 扫描 `log_dir` 下的 metrics 文件并诊断
pub fn run(log_dir: &Path, config: &Config) -> Result<Report> {
    let mut loss_dominant = Vec::new();
    let mut supplement_weak = Vec::new();
    let mut losses = Vec::new();
    let mut files = 0usize;

    if log_dir.is_dir() {
        for entry in std::fs::read_dir(log_dir).with_context(|| format!("读取日志目录失败：{}", log_dir.display()))?
        {
            let path = entry?.path();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if !name.starts_with("metrics.") || !name.ends_with(".jsonl") {
                continue;
            }
            files += 1;
            let text =
                std::fs::read_to_string(&path).with_context(|| format!("读取指标文件失败：{}", path.display()))?;
            for line in text.lines() {
                // 单行解析失败不该让整个诊断失败：文件可能正在被写入，
                // 最后一行常常是半截的。
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                collect(&v, &mut loss_dominant, &mut supplement_weak, &mut losses);
            }
        }
    }

    let mut metrics = HashMap::new();
    let mut signals = Vec::new();
    let samples = loss_dominant.len() + supplement_weak.len() + losses.len();

    if let Some(ratio) = mean(&loss_dominant) {
        metrics.insert("loss_dominant_ratio".into(), ratio);
        // 阈值取 0.6：超过一半以上的路径是「损失主导」，说明管道整体偏细
        signals.extend(diagnose_loss_dominant(ratio, 0.6));
    }
    if let Some(ratio) = mean(&supplement_weak) {
        metrics.insert("supplement_weak_ratio".into(), ratio);
        signals.extend(diagnose_supplement_weak(ratio, 0.5));
    }
    if let Some(p95) = percentile(&losses, 0.95) {
        metrics.insert("loss_p95".into(), p95);
        metrics.insert("loss_max".into(), config.loss_max);
        signals.extend(diagnose_loss_saturation(p95, config.loss_max, 0.95));
    }

    Ok(Report {
        samples,
        files,
        signals,
        metrics,
    })
}

fn collect(v: &Value, loss_dominant: &mut Vec<f64>, supplement_weak: &mut Vec<f64>, losses: &mut Vec<f64>) {
    let fields = &v["fields"];
    if v["target"].as_str() != Some("dayu::metric") {
        return;
    }
    let Some(value) = fields["value"].as_f64() else {
        return;
    };
    match fields["name"]
        .as_str()
        .unwrap_or("")
    {
        "path_supplement_loss_ratio" => {
            // labels 本身是一个 JSON 字符串，要二次解析
            let dominant = fields["labels"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|l| {
                    l["dominant"]
                        .as_str()
                        .map(str::to_string)
                })
                .unwrap_or_default();
            match dominant.as_str() {
                "loss" => loss_dominant.push(value),
                "supplement" => supplement_weak.push(value),
                _ => {}
            }
        }
        "flow_loss_by_pipe_weight" => losses.push(value),
        _ => {}
    }
}

fn mean(xs: &[f64]) -> Option<f64> {
    (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64)
}

/// 线性插值分位数（`q ∈ [0,1]`）
fn percentile(xs: &[f64], q: f64) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let mut sorted = xs.to_vec();
    sorted.sort_by(f64::total_cmp);
    let pos = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        Some(sorted[lo])
    } else {
        let w = pos - lo as f64;
        Some(sorted[lo] * (1.0 - w) + sorted[hi] * w)
    }
}

/// 渲染为 JSON（`format = "json"`）
pub fn to_json(r: &Report) -> Value {
    json!({
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "files": r.files,
        "samples": r.samples,
        "metrics": r.metrics,
        "signals": r.signals.iter().map(|d| json!({
            "rule": d.rule,
            "severity": format!("{:?}", d.severity),
            "suggestion": d.suggestion,
        })).collect::<Vec<_>>(),
        "status": if r.samples == 0 { "no_metrics" }
                  else if r.signals.is_empty() { "healthy" }
                  else { "attention" },
    })
}

/// 渲染为文本（`format = "text"`）
pub fn to_text(r: &Report) -> String {
    let mut out = format!("[diagnose] 指标文件 {} 个，样本 {} 条\n", r.files, r.samples);
    if r.samples == 0 {
        out.push_str("无指标数据：先跑一轮 recall，或检查 log_dir / metrics_enabled\n");
        return out;
    }
    for (k, v) in &r.metrics {
        out.push_str(&format!("  {k} = {v:.4}\n"));
    }
    if r.signals.is_empty() {
        out.push_str("未触发任何诊断规则\n");
    } else {
        for d in &r.signals {
            out.push_str(&format!("  [{:?}] {} — {}\n", d.severity, d.rule, d.suggestion));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_interpolates() {
        let xs = [0.0, 1.0, 2.0, 3.0, 4.0];
        assert_eq!(percentile(&xs, 0.0), Some(0.0));
        assert_eq!(percentile(&xs, 1.0), Some(4.0));
        assert_eq!(percentile(&xs, 0.5), Some(2.0));
    }

    #[test]
    fn percentile_of_empty_is_none() {
        assert_eq!(percentile(&[], 0.95), None);
    }

    #[test]
    fn mean_of_empty_is_none() {
        assert_eq!(mean(&[]), None);
    }

    #[test]
    fn collect_reads_dominant_label() {
        let v: Value = serde_json::from_str(
            r#"{"target":"dayu::metric","fields":{"name":"path_supplement_loss_ratio","value":0.8,"labels":"{\"dominant\":\"loss\"}"}}"#,
        )
        .unwrap();
        let (mut l, mut s, mut p) = (vec![], vec![], vec![]);
        collect(&v, &mut l, &mut s, &mut p);
        assert_eq!(l, vec![0.8]);
        assert!(s.is_empty());
    }

    #[test]
    fn collect_ignores_non_metric_target() {
        let v: Value =
            serde_json::from_str(r#"{"target":"other","fields":{"name":"flow_loss_by_pipe_weight","value":0.5}}"#)
                .unwrap();
        let (mut l, mut s, mut p) = (vec![], vec![], vec![]);
        collect(&v, &mut l, &mut s, &mut p);
        assert!(p.is_empty());
    }

    #[test]
    fn missing_dir_reports_no_metrics() {
        let cfg = Config::default();
        let r = run(Path::new("/definitely/not/a/dir"), &cfg).unwrap();
        assert_eq!(r.samples, 0);
        assert_eq!(to_json(&r)["status"], "no_metrics");
    }
}
