//! 路径约定：所有产物位置的唯一来源
//!
//! 四类资产严格分离：
//!   test/verification/  可执行逻辑（分层：smoke / bench / eval / scenario / tools）
//!   test/data/          数据资产（跨运行存活，可复用，删了要重算）
//!   test/config/        配置（base + profiles + scenarios 声明）
//!   test/runs/          运行产物（每次运行一个自包含目录，整目录可删）
//!   test/logs/          跨运行的日志汇总（按天切分，只有长期库场景写这里）
//!
//! 所有对外路径返回相对仓库根的 POSIX 路径，因为 `db_path` / `log_dir`
//! 在配置文件里是相对仓库根写的。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// `test/` 目录（编译期已知，无需查找）
///
/// `CARGO_MANIFEST_DIR` 是 `test/verification/`（crate 根），上一级才是 `test/`。
pub fn test_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .canonicalize()
            .expect("解析 test/verification 目录失败")
            .parent()
            .expect("test/verification 没有父目录")
            .to_path_buf()
    })
}

/// 仓库根（`test/` 的父目录）
pub fn repo_root() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        test_dir()
            .parent()
            .expect("test/ 没有父目录")
            .to_path_buf()
    })
}

pub fn data_dir() -> PathBuf {
    test_dir().join("data")
}
pub fn config_dir() -> PathBuf {
    test_dir().join("config")
}
pub fn runs_dir() -> PathBuf {
    test_dir().join("runs")
}

/// 数据分层
pub fn cache_dir() -> PathBuf {
    data_dir().join("cache")
}
pub fn corpus_dir() -> PathBuf {
    data_dir().join("corpus")
}
pub fn dataset_dir() -> PathBuf {
    data_dir().join("datasets")
}
pub fn longterm_dir() -> PathBuf {
    data_dir().join("longterm")
}
pub fn snapshot_dir() -> PathBuf {
    data_dir().join("snapshots")
}

/// 场景声明与场景专用配置：`test/scenarios/`
///
/// 场景 json 是**输入**（由 `tools gen-dataset` 或人工写的 `pi-*.json`），
/// 配置是场景专用 toml。两者放一起，因为一个场景和它的配置总是成对修改。
pub fn scenario_dir() -> PathBuf {
    test_dir().join("scenarios")
}

/// `dayu-cli` 可执行文件路径
///
/// 场景矩阵需要「每档一个全新进程」，所以必须走子进程。找不到二进制时
/// 给出明确提示，而不是让 `Command::new` 抛一个没有上下文的 ENOENT。
pub fn cli_binary() -> anyhow::Result<PathBuf> {
    let exe = if cfg!(windows) { "dayu-cli.exe" } else { "dayu-cli" };
    let path = repo_root().join("target/debug").join(exe);
    anyhow::ensure!(
        path.exists(),
        "找不到 {}——先跑 ./build.sh build",
        path.display()
    );
    Ok(path)
}
/// 跨运行的日志目录：`test/logs/`
///
/// 只有长期库场景（`smoke longterm`）写这里——它的库是固定的
/// `data/longterm/main.tdb`，多次运行的指标要连续累积才能看出趋势
/// （球数是否单调、失败率是否漂移）。日志跟库走同一个生命周期。
///
/// 其余场景的日志写在各自的 `runs/<时间戳>/logs/`，随 run 目录一起删。
/// 放在 `test/logs/` 而不是 `test/data/logs/`：它是日志，不是数据资产——
/// `data/` 下的东西删了要重算（缓存）或有持久价值（长期库），日志不满足
/// 任何一条。
pub fn log_dir() -> PathBuf {
    test_dir().join("logs")
}

/// 长期全链路库（跨运行存活，模拟真实用户长期使用）
pub fn main_db() -> PathBuf {
    longterm_dir().join("main.tdb")
}
pub fn main_history() -> PathBuf {
    longterm_dir().join("main.history.jsonl")
}

/// 绝对路径 → 相对仓库根的 POSIX 路径
pub fn rel(p: &Path) -> String {
    let root = repo_root();
    let stripped = p.strip_prefix(root).unwrap_or(p);
    stripped
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// 本地时间戳 `YYYYMMDD-HHMMSS`，精确到秒
pub fn stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

/// 文件名片段：小写、非字母数字折叠成单短横线
pub fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_dash = true; // 抑制开头的短横线
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "x".to_string()
    } else {
        out
    }
}

/// 向量缓存路径
///
/// 键 = 后端 + 模型 + 维度 + 数据集 + 数据集来源哈希。
/// 不含记忆系统配置（水量、阻力、分配）——那些正是要靠缓存复用才跑得快的。
pub fn cache_path(identity: &CacheIdentity, dataset: &DatasetIdentity) -> PathBuf {
    let name = format!(
        "{}-{}-{}-{}-{}.jsonl",
        slug(&identity.backend),
        slug(&identity.model),
        identity.dim,
        slug(&dataset.id),
        &dataset.source_hash[..dataset.source_hash.len().min(8)],
    );
    cache_dir().join(name)
}

#[derive(Debug, Clone)]
pub struct CacheIdentity {
    pub backend: String,
    pub model: String,
    pub dim: usize,
}

#[derive(Debug, Clone)]
pub struct DatasetIdentity {
    pub id: String,
    pub source_hash: String,
}

/// 一次运行的产物目录
#[derive(Debug, Clone)]
pub struct RunDir {
    pub name: String,
    pub dir: PathBuf,
}

impl RunDir {
    pub fn db_dir(&self) -> PathBuf {
        self.dir.join("db")
    }
    pub fn log_dir(&self) -> PathBuf {
        self.dir.join("logs")
    }
    pub fn db_path(&self) -> PathBuf {
        self.db_dir().join("main.tdb")
    }
    pub fn meta_path(&self) -> PathBuf {
        self.dir.join("meta.json")
    }
    pub fn result_path(&self) -> PathBuf {
        self.dir.join("result.json")
    }
    pub fn scenario_path(&self) -> PathBuf {
        self.dir.join("scenario.json")
    }
}

/// 新建一次运行的产物目录：`runs/<时间戳>-<脚本>[-<标签>]/`
///
/// 若设置了 `DAYU_RUN_DIR`（由 runner 注入），沿用它——runner 已经建好目录。
pub fn new_run(script: &str, tag: Option<&str>) -> anyhow::Result<RunDir> {
    let name = match tag {
        Some(t) if !t.is_empty() => format!("{}-{}-{}", stamp(), script, t),
        _ => format!("{}-{}", stamp(), script),
    };
    let dir = match std::env::var_os("DAYU_RUN_DIR") {
        Some(d) => PathBuf::from(d),
        None => runs_dir().join(&name),
    };
    std::fs::create_dir_all(dir.join("db"))?;
    std::fs::create_dir_all(dir.join("logs"))?;
    Ok(RunDir { name, dir })
}

/// 列出所有运行目录（新 → 旧），只保留有 `meta.json` 的
pub fn list_runs() -> anyhow::Result<Vec<RunDir>> {
    let root = runs_dir();
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut runs: Vec<RunDir> = std::fs::read_dir(&root)?
        .filter_map(Result::ok)
        .filter(|e| e.path().join("meta.json").is_file())
        .map(|e| RunDir {
            name: e.file_name().to_string_lossy().into_owned(),
            dir: e.path(),
        })
        .collect();
    runs.sort_by(|a, b| b.name.cmp(&a.name));
    Ok(runs)
}

pub fn read_json<T: serde::de::DeserializeOwned>(p: &Path) -> anyhow::Result<Option<T>> {
    match std::fs::read_to_string(p) {
        Ok(s) => Ok(Some(serde_json::from_str(&s)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn write_json<T: serde::Serialize>(p: &Path, value: &T) -> anyhow::Result<()> {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(p, serde_json::to_string_pretty(value)?)?;
    Ok(())
}

/// 当前 git 提交（把结果钉到代码版本上）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GitInfo {
    pub commit: String,
    pub dirty: Option<bool>,
}

pub fn git_commit() -> GitInfo {
    let run = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(repo_root())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let commit = run(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let dirty = run(&["status", "--porcelain"]).map(|s| !s.is_empty());
    GitInfo { commit, dirty }
}

/// 清空某个库的全部分片文件，返回删除数
pub fn clear_db(db_path: &Path) -> anyhow::Result<usize> {
    let dir = db_path.parent().unwrap_or(Path::new("."));
    let base = db_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !dir.exists() {
        return Ok(0);
    }
    let mut n = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == base || name.starts_with(&format!("{base}.")) {
            std::fs::remove_file(entry.path())?;
            n += 1;
        }
    }
    Ok(n)
}

/// 某个库当前占用的全部字节数
pub fn db_bytes(db_path: &Path) -> anyhow::Result<u64> {
    let dir = db_path.parent().unwrap_or(Path::new("."));
    let base = db_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !dir.exists() {
        return Ok(0);
    }
    let mut total = 0u64;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == base || name.starts_with(&format!("{base}.")) {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_folds_punctuation() {
        assert_eq!(slug("BGE-M3 / v1.5"), "bge-m3-v1-5");
        assert_eq!(slug("---"), "x");
        assert_eq!(slug(""), "x");
    }

    #[test]
    fn rel_is_posix() {
        let p = repo_root().join("test").join("data").join("x.jsonl");
        assert_eq!(rel(&p), "test/data/x.jsonl");
    }
}
