//! 路径约定：所有产物位置的唯一来源
//!
//! 四类资产严格分离：
//!   test/verification/  可执行逻辑（分层：smoke / bench / eval / scenario / tools）
//!   test/data/          数据资产（跨运行存活，可复用，删了要重算）
//!   test/config/        配置（base + profiles + scenarios 声明）
//!   test/artifacts/     运行产物（每次运行一个自包含目录，整目录可删）
//!   test/logs/          跨运行的日志汇总（按天切分，只有长期库场景写这里）
//!
//! # 两种 logs 的边界
//!
//! 判据只有一条：**日志的寿命等于它记录的库的寿命**。
//!
//! | 库 | 日志 | 写它的入口 |
//! |:--|:--|:--|
//! | `artifacts/<run>/db/`（每次新建） | `artifacts/<run>/logs/` | `Harness::init` |
//! | `data/longterm/main.tdb`（固定复用） | `test/logs/` | `Harness::init_longterm` |
//!
//! 前者的库随 run 一起删，日志也就没有独立存在的理由；后者的库跨 run 存活，
//! 日志必须跟着累积才能看出趋势（球数是否单调、失败率是否漂移）。
//!
//! 这条约束由「只有 `init_longterm` 调 `paths::log_dir()`」保证，不是靠
//! 开发者记得。新增场景一律用 `Harness::init`。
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
/// 运行产物根目录：`test/artifacts/`
///
/// 名字用 artifacts 而不是 runs：目录里装的是**产物**（配置快照、结果、
/// 断言、库、日志），不是「运行」这个动作。CI 领域的 artifacts 就是这个含义。
pub fn artifacts_dir() -> PathBuf {
    test_dir().join("artifacts")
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
/// 场景输入目录：`test/data/scenarios/`
///
/// 旧版指向 `test/scenarios/`——那个目录在重构时被清空了（里面的
/// `scenario.toml` 是一份误放的 config 副本），真正的场景 JSON 一直在
/// `data/scenarios/`。场景是**数据**，不是代码，所以归 data。
pub fn scenario_dir() -> PathBuf {
    data_dir().join("scenarios")
}

/// onnxruntime.dll 的仓库内路径
///
/// 不依赖系统 PATH：实测机器上常有一个 1.17.1 的旧副本，ort 2.0 要求
/// ≥ 1.31，撞上就 panic。仓库自带的那份是已知可用的。
pub fn ort_dylib() -> PathBuf {
    repo_root().join("models/onnxruntime/lib/onnxruntime.dll")
}

/// `dayu-mem-cli` 可执行文件路径
///
/// 场景矩阵需要「每档一个全新进程」，所以必须走子进程。找不到二进制时
/// 给出明确提示，而不是让 `Command::new` 抛一个没有上下文的 ENOENT。
pub fn cli_binary() -> anyhow::Result<PathBuf> {
    let exe = if cfg!(windows) { "dayu-mem.exe" } else { "dayu-mem" };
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

/// 一次运行的产物目录：`artifacts/<时间戳>-<场景>[-<标签>]/`
///
/// 目录自包含——配置快照、结果、断言、库、日志都在里面，删掉即彻底干净。
/// 这意味着 `log_dir()` 返回的日志与 `db_dir()` 返回的库同生共死，
/// 不会留下孤儿文件。
#[derive(Debug, Clone)]
pub struct ArtifactDir {
    pub name: String,
    pub dir: PathBuf,
}

impl ArtifactDir {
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
    /// 当次运行实际生效的完整配置快照
    ///
    /// 为什么不放 `meta.json`：`meta.json` 只有 `profile` 名字（如 "onnx"），
    /// 而实际生效的配置是 base.toml + profile 覆盖 + 场景 overrides + 运行时
    /// 注入的 db_path/log_dir 叠加的结果。只看 profile 名字无法复现一次运行。
    pub fn config_path(&self) -> PathBuf {
        self.dir.join("config.toml")
    }
}

/// 新建一次运行的产物目录：`artifacts/<时间戳>-<场景>[-<标签>]/`
///
/// 只建根目录，不建 `db/` 与 `logs/`——它们由实际写入方按需创建：
/// `Harness::init` 建两个（本次运行有独立库和日志），`init_longterm`
/// 一个都不建（库和日志都在固定位置，这里只存 `meta.json`）。
///
/// 这样「产物目录里有什么」就精确对应「这次运行产出了什么」：
/// longterm 的目录里只有一个 meta.json，不会被空的 db/ 误导。
pub fn new_artifact(script: &str, tag: Option<&str>) -> anyhow::Result<ArtifactDir> {
    let name = match tag {
        Some(t) if !t.is_empty() => format!("{}-{}-{}", stamp(), script, t),
        _ => format!("{}-{}", stamp(), script),
    };
    let dir = artifacts_dir().join(&name);
    std::fs::create_dir_all(&dir)?;
    Ok(ArtifactDir { name, dir })
}

/// 列出所有产物目录（新 → 旧），只保留有 `meta.json` 的
pub fn list_artifacts() -> anyhow::Result<Vec<ArtifactDir>> {
    let root = artifacts_dir();
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut runs: Vec<ArtifactDir> = std::fs::read_dir(&root)?
        .filter_map(Result::ok)
        .filter(|e| e.path().join("meta.json").is_file())
        .map(|e| ArtifactDir {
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
