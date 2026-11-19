//! 配置变更审计（`docs/01` 条目 9.7）
//!
//! 条目 9.7 要求「每次变更生成一个 `config_version`，写入 `param_change_log`
//! 表，记录 `{version, timestamp, parameter, old_value, new_value, trigger_signal,
//! operator}`」。
//!
//! **这里不进 TriviumDB，写日志文件。** 理由是存储形态而不是偷懒：
//!
//! - 现有 `correction_log` 存在**一个内部节点的 payload 里**（整个 `Vec` 序列化）。
//!   每次追加要「读全部 → 加一条 → 写回」，n 条日志时是 O(n²)。
//! - `correction_log` 没出问题是因为纠正操作很少。但配置审计是**每次启动都可能
//!   写一条**——一天重启 20 次，一个月 600 条，每条还带完整配置快照，会变成
//!   几 MB 的单个节点，把 `get(LOG_NODE)` 拖慢。
//! - 配置审计的用途是「上次是什么、这次改了什么、谁改的」——这是**运维日志**，
//!   不是记忆。记忆要能被检索、被注入；审计要能被 `rg`、被归档、被轮转。
//!
//! 所以：快照存 `{store}.config_snapshot.json`（只存一份，用于下次比对），
//! 变更事件走 `tracing`（`target = "dayu::config_audit"`），落到
//! `logs/dayu.<date>.log`，与其它运维日志同一套轮转。
//!
//! **不做热更新**：配置改变必须重启。重启时先校验嵌入模型指纹（阶段 18 的
//! `StoreMeta`），不符就中断并要求执行 `dayu reembed`——顺序不能反，否则会用
//! 新配置打开旧向量库。

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use dayu_domain::types::Config;
use serde::{Deserialize, Serialize};

use crate::ConfigError;

/// 快照文件名后缀：`{store}.config_snapshot.json`
const SNAPSHOT_SUFFIX: &str = ".config_snapshot.json";

/// 一个字段的变更
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldChange {
    /// 点分路径，如 `flow.base_loss`、`merge.threshold`
    pub path: String,
    /// 旧值的 JSON 表示
    pub old: serde_json::Value,
    /// 新值的 JSON 表示
    pub new: serde_json::Value,
}

/// 一次配置变更审计记录
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigAudit {
    /// 递增版本号（从快照里的 `version + 1` 来）
    pub version: u64,
    /// 检测到变更的时间
    pub timestamp: DateTime<Utc>,
    /// 变更的字段（可能多条）
    pub changes: Vec<FieldChange>,
    /// 操作者：取 `DAYU_OPERATOR` 环境变量，未设置时为 `<unknown>`
    ///
    /// 不自动推断用户名——CI、容器、不同机器的用户名不一致，猜出来反而误导。
    pub operator: String,
}

/// 快照文件的内容
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Snapshot {
    version: u64,
    timestamp: DateTime<Utc>,
    config: serde_json::Value,
}

/// 快照文件路径
pub fn snapshot_path(store_path: &str) -> PathBuf {
    let mut path = PathBuf::from(store_path);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "store".to_string());
    path.set_file_name(format!("{name}{SNAPSHOT_SUFFIX}"));
    path
}

/// 比对当前配置与上次快照，有变更则记录并更新快照
///
/// 返回 `None` 表示没有变更（或首次运行——首次只写快照，不产生审计记录：
/// 「第一次启动」不是「一次变更」）。
///
/// 快照文件损坏时**不阻断启动**：删掉旧快照重写一份，并打 warn。
/// 配置审计是运维辅助，不该成为启动的失败点。
pub fn check_and_record(config: &Config, store_path: &str) -> Result<Option<ConfigAudit>, ConfigError> {
    let path = snapshot_path(store_path);
    let current = serde_json::to_value(config)
        .map_err(|e| ConfigError::Validation(format!("[CONFIG_AUDIT] 序列化配置失败: {e}")))?;

    let previous = match read_snapshot(&path) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "配置快照读取失败，将重建");
            None
        }
    };

    let Some(prev) = previous else {
        write_snapshot(&path, 1, &current)?;
        tracing::debug!(path = %path.display(), "首次写入配置快照");
        return Ok(None);
    };

    let mut changes = Vec::new();
    diff_values("", &prev.config, &current, &mut changes);
    if changes.is_empty() {
        return Ok(None);
    }

    let audit = ConfigAudit {
        version: prev.version + 1,
        timestamp: Utc::now(),
        changes,
        operator: std::env::var("DAYU_OPERATOR").unwrap_or_else(|_| "<unknown>".to_string()),
    };

    // 审计先行：先记日志，再更新快照。反过来的话，写快照成功但日志失败
    // 就会丢掉这次变更的记录——和条目 7.1「审计先行」同一个理由。
    tracing::info!(
        target: "dayu::config_audit",
        version = audit.version,
        operator = %audit.operator,
        changed = audit.changes.len(),
        changes = %serde_json::to_string(&audit.changes).unwrap_or_default(),
        "配置已变更"
    );

    write_snapshot(&path, audit.version, &current)?;
    Ok(Some(audit))
}

/// 递归比较两个 JSON 值，把叶子差异收集成点分路径
///
/// 只比较**两边都有**的字段——新增/删除字段也记，因为配置结构变化同样重要。
fn diff_values(prefix: &str, old: &serde_json::Value, new: &serde_json::Value, out: &mut Vec<FieldChange>) {
    match (old, new) {
        (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
            for (k, av) in a {
                let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                match b.get(k) {
                    Some(bv) => diff_values(&path, av, bv, out),
                    None => out.push(FieldChange {
                        path,
                        old: av.clone(),
                        new: serde_json::Value::Null,
                    }),
                }
            }
            for (k, bv) in b {
                if !a.contains_key(k) {
                    let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                    out.push(FieldChange {
                        path,
                        old: serde_json::Value::Null,
                        new: bv.clone(),
                    });
                }
            }
        }
        (a, b) if a != b => out.push(FieldChange {
            path: prefix.to_string(),
            old: a.clone(),
            new: b.clone(),
        }),
        _ => {}
    }
}

fn read_snapshot(path: &Path) -> Result<Option<Snapshot>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| e.to_string())
}

fn write_snapshot(path: &Path, version: u64, config: &serde_json::Value) -> Result<(), ConfigError> {
    let snapshot = Snapshot {
        version,
        timestamp: Utc::now(),
        config: config.clone(),
    };
    let text = serde_json::to_string_pretty(&snapshot)
        .map_err(|e| ConfigError::Validation(format!("[CONFIG_AUDIT] 序列化快照失败: {e}")))?;
    std::fs::write(path, text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_path(dir: &tempfile::TempDir) -> String {
        dir.path()
            .join("dayu.tdb")
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn first_run_writes_snapshot_without_audit() {
        let dir = tempfile::tempdir().unwrap();
        let p = store_path(&dir);
        assert!(
            check_and_record(&Config::default(), &p)
                .unwrap()
                .is_none()
        );
        assert!(snapshot_path(&p).exists(), "首次运行必须写快照");
    }

    #[test]
    fn unchanged_config_produces_no_audit() {
        let dir = tempfile::tempdir().unwrap();
        let p = store_path(&dir);
        let config = Config::default();
        check_and_record(&config, &p).unwrap();
        assert!(
            check_and_record(&config, &p)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn changed_scalar_is_recorded_with_path_and_values() {
        let dir = tempfile::tempdir().unwrap();
        let p = store_path(&dir);
        check_and_record(&Config::default(), &p).unwrap();

        let next = Config {
            base_loss: 0.42,
            ..Config::default()
        };
        let audit = check_and_record(&next, &p)
            .unwrap()
            .expect("应记录变更");

        assert_eq!(audit.version, 2, "版本号必须递增");
        assert_eq!(audit.changes.len(), 1);
        assert_eq!(audit.changes[0].path, "base_loss");
        assert_eq!(audit.changes[0].new, serde_json::json!(0.42));
        assert_ne!(audit.changes[0].old, audit.changes[0].new);
    }

    #[test]
    fn nested_field_change_uses_dotted_path() {
        let dir = tempfile::tempdir().unwrap();
        let p = store_path(&dir);
        check_and_record(&Config::default(), &p).unwrap();

        let next = Config {
            merge: dayu_domain::types::MergeConfig {
                write_threshold: 0.75,
                ..Config::default().merge
            },
            ..Config::default()
        };
        let audit = check_and_record(&next, &p)
            .unwrap()
            .expect("应记录变更");
        assert_eq!(audit.changes[0].path, "merge.write_threshold");
    }

    #[test]
    fn version_keeps_incrementing_across_runs() {
        let dir = tempfile::tempdir().unwrap();
        let p = store_path(&dir);
        check_and_record(&Config::default(), &p).unwrap();

        let a1 = Config {
            base_loss: 0.1,
            ..Config::default()
        };
        assert_eq!(
            check_and_record(&a1, &p)
                .unwrap()
                .unwrap()
                .version,
            2
        );

        let a2 = Config {
            base_loss: 0.2,
            ..Config::default()
        };
        assert_eq!(
            check_and_record(&a2, &p)
                .unwrap()
                .unwrap()
                .version,
            3
        );
    }

    #[test]
    fn corrupted_snapshot_is_rebuilt_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let p = store_path(&dir);
        std::fs::write(snapshot_path(&p), b"{ this is not json").unwrap();

        // 不返回错误，而是重建快照
        assert!(
            check_and_record(&Config::default(), &p)
                .unwrap()
                .is_none()
        );
        let text = std::fs::read_to_string(snapshot_path(&p)).unwrap();
        assert!(text.contains("\"version\""), "快照必须被重写");
    }

    #[test]
    fn operator_comes_from_env() {
        let dir = tempfile::tempdir().unwrap();
        let p = store_path(&dir);
        check_and_record(&Config::default(), &p).unwrap();

        // SAFETY: 单线程测试内设置环境变量；其它测试不读 DAYU_OPERATOR
        unsafe { std::env::set_var("DAYU_OPERATOR", "tester") };
        let next = Config {
            base_loss: 0.33,
            ..Config::default()
        };
        let audit = check_and_record(&next, &p)
            .unwrap()
            .unwrap();
        assert_eq!(audit.operator, "tester");
        unsafe { std::env::remove_var("DAYU_OPERATOR") };
    }

    #[test]
    fn diff_detects_added_and_removed_keys() {
        let mut out = Vec::new();
        diff_values("", &serde_json::json!({"a": 1, "b": 2}), &serde_json::json!({"a": 1, "c": 3}), &mut out);
        let paths: Vec<&str> = out
            .iter()
            .map(|c| c.path.as_str())
            .collect();
        assert!(paths.contains(&"b"), "删除的字段要记");
        assert!(paths.contains(&"c"), "新增的字段要记");
        assert!(!paths.contains(&"a"), "未变的字段不记");
    }
}
