//! 测试骨架：配置初始化、后端加载、库打开、断言收集
//!
//! 约定：
//!   - 所有场景必须通过 `Harness::init` 初始化，禁止各自拼配置
//!   - 所有断言通过 `Checks` 收集，最终由 runner 读取 `meta.json.checks`

use std::path::PathBuf;
use std::sync::Arc;

use dayu_core::DayuCore;
use dayu_domain::traits::EmbeddingBackend;
use dayu_domain::types::Config;
use dayu_storage::TriviumStorage;

use crate::config::Check;
use crate::paths::{self, RunDir};

/// 一次运行的完整上下文
pub struct Harness {
    pub config: Arc<Config>,
    pub backend: Arc<dyn EmbeddingBackend>,
    pub store: TriviumStorage,
    pub core: DayuCore,
    pub run: RunDir,
    pub dim: usize,
    pub store_path: String,
}

impl Harness {
    /// 初始化一次运行。
    ///
    /// - `profile`：`test/config/<profile>.toml`；文件不存在时回退到 `base.toml`
    /// - `overrides`：在加载后的配置上覆盖字段（如 `write_threshold`）
    /// - `reuse_db`：true = 不清空库（长期库、离线复算）
    pub async fn init(
        profile: &str,
        run: RunDir,
        overrides: impl FnOnce(&mut Config),
        reuse_db: bool,
    ) -> anyhow::Result<Self> {
        ensure_ort_dylib();

        let db_path = run.db_path();
        let log_dir = run.log_dir();
        if !reuse_db {
            paths::clear_db(&db_path)?;
        }

        let mut config = load_config(profile)?;
        config.db_path = Some(paths::rel(&db_path));
        config.log_dir = paths::rel(&log_dir);
        config.log_level = "warn".to_string();
        overrides(&mut config);
        let config = Arc::new(config);

        let backend = dayu_core::load_embedding_backend(&config)
            .await
            .map_err(|e| anyhow::anyhow!("嵌入后端加载失败: {e}"))?;

        let store_path = paths::rel(&db_path);
        let store = dayu_core::store::open_store(&store_path, &config, backend.as_ref())
            .map_err(|e| anyhow::anyhow!("打开库失败: {e}"))?;

        let dim = backend.dimension();
        let core = DayuCore::new(config.clone(), backend.clone())
            .map_err(|e| anyhow::anyhow!("构造内核失败: {e}"))?;

        Ok(Self {
            config,
            backend,
            store,
            core,
            run,
            dim,
            store_path,
        })
    }

    /// 长期库（跨运行存活）
    pub async fn init_longterm(overrides: impl FnOnce(&mut Config)) -> anyhow::Result<Self> {
        ensure_ort_dylib();
        let db = paths::main_db();
        let run = RunDir {
            name: "longterm".to_string(),
            dir: paths::longterm_dir(),
        };
        if !db.exists() {
            anyhow::bail!(
                "长期库不存在：{}。先跑 `cargo run -p dayu-test -- smoke longterm --reset`",
                db.display()
            );
        }
        let mut config = load_config("onnx")?;
        config.db_path = Some(paths::rel(&db));
        config.log_dir = paths::rel(&paths::log_dir());
        config.log_level = "warn".to_string();
        overrides(&mut config);
        let config = Arc::new(config);

        let backend = dayu_core::load_embedding_backend(&config)
            .await
            .map_err(|e| anyhow::anyhow!("嵌入后端加载失败: {e}"))?;
        let store_path = paths::rel(&db);
        let store = dayu_core::store::open_store(&store_path, &config, backend.as_ref())
            .map_err(|e| anyhow::anyhow!("打开长期库失败: {e}"))?;
        let dim = backend.dimension();
        let core = DayuCore::new(config.clone(), backend.clone())
            .map_err(|e| anyhow::anyhow!("构造内核失败: {e}"))?;

        Ok(Self {
            config,
            backend,
            store,
            core,
            run,
            dim,
            store_path,
        })
    }

    /// 嵌入单条文本
    pub async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        self.backend
            .embed(text)
            .await
            .map_err(|e| anyhow::anyhow!("嵌入失败: {e}"))
    }
}

/// 加载 `test/config/<profile>.toml`，不存在时回退 `base.toml`
fn load_config(profile: &str) -> anyhow::Result<Config> {
    let dir = paths::config_dir();
    let candidate = dir.join(format!("{profile}.toml"));
    let path = if candidate.is_file() {
        candidate
    } else {
        let base = dir.join("base.toml");
        if !base.is_file() {
            anyhow::bail!("找不到配置文件：{}", base.display());
        }
        base
    };
    let mgr = dayu_config::ConfigManager::from_file(&path)
        .map_err(|e| anyhow::anyhow!("读取配置失败 {}: {e}", path.display()))?;
    Ok((*mgr.snapshot()).clone())
}

/// 断言收集器
#[derive(Default)]
pub struct Checks {
    items: Vec<Check>,
}

impl Checks {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一条断言，返回是否通过
    pub fn check(&mut self, ok: bool, name: impl Into<String>, detail: impl Into<String>) -> bool {
        let name = name.into();
        let detail = detail.into();
        self.items.push(if ok {
            Check::pass(name, detail)
        } else {
            Check::fail(name, detail)
        });
        ok
    }

    /// 断言相等
    pub fn eq<T: PartialEq + std::fmt::Debug>(
        &mut self,
        name: impl Into<String>,
        actual: T,
        expected: T,
    ) -> bool {
        let ok = actual == expected;
        self.check(
            ok,
            name,
            format!("期望 {expected:?}，实际 {actual:?}"),
        )
    }

    /// 断言成立
    pub fn is_true(&mut self, name: impl Into<String>, cond: bool, detail: impl Into<String>) -> bool {
        self.check(cond, name, detail)
    }

    pub fn all_ok(&self) -> bool {
        self.items.iter().all(|c| c.ok)
    }

    pub fn failed(&self) -> usize {
        self.items.iter().filter(|c| !c.ok).count()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn into_items(self) -> Vec<Check> {
        self.items
    }

    pub fn items(&self) -> &[Check] {
        &self.items
    }

    /// 打印到 stderr（与结果输出分离，避免污染 JSON）
    pub fn print(&self) {
        for c in &self.items {
            let mark = if c.ok { "✅" } else { "❌" };
            eprintln!("  {mark} {}  {}", c.name, c.detail);
        }
    }
}

/// 计时器
pub struct Timer {
    started: std::time::Instant,
    started_at: String,
}

impl Timer {
    pub fn start() -> Self {
        Self {
            started: std::time::Instant::now(),
            started_at: chrono::Local::now().to_rfc3339(),
        }
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub fn started_at(&self) -> &str {
        &self.started_at
    }
}

/// 把 `meta.json` 落盘。所有场景在结束前必须调用。
pub fn write_meta(
    run: &RunDir,
    scenario: &str,
    kind: crate::config::Kind,
    timer: &Timer,
    params: serde_json::Value,
    checks: &Checks,
) -> anyhow::Result<()> {
    let meta = crate::config::RunMeta {
        scenario: scenario.to_string(),
        kind,
        started_at: timer.started_at().to_string(),
        elapsed_ms: timer.elapsed_ms(),
        git: paths::git_commit(),
        params,
        checks: checks.items().to_vec(),
        checks_ok: checks.all_ok(),
    };
    paths::write_json(&run.meta_path(), &meta)
}

/// 在临时目录里建一个空库路径（用于单元测试，不污染 runs/）
pub fn temp_db(name: &str) -> anyhow::Result<PathBuf> {
    let dir = dayu_testkit::test_root().join(format!("{name}-{}", paths::stamp()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join("main.tdb"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_collect() {
        let mut c = Checks::new();
        c.check(true, "a", "ok");
        c.eq("b", 1, 1);
        c.is_true("c", true, "");
        assert!(c.all_ok());
        assert_eq!(c.len(), 3);

        c.eq("d", 1, 2);
        assert!(!c.all_ok());
        assert_eq!(c.failed(), 1);
    }
}

/// 让 ort 的 `load-dynamic` 找到仓库自带的 onnxruntime.dll
///
/// 不设这个变量时 ort 会去找系统 PATH 里的 `onnxruntime.dll`，很容易撞上
/// 版本不符的旧副本（实测会报 `expected >= 1.31.x, but got 1.17.1` 并 panic）。
/// 只在变量为空时设置，允许外部显式覆盖。
fn ensure_ort_dylib() {
    if std::env::var_os("ORT_DYLIB_PATH").is_some() {
        return;
    }
    let dll = paths::repo_root().join("models/onnxruntime/lib/onnxruntime.dll");
    if dll.exists() {
        // SAFETY: 各场景在单线程初始化阶段调用，无并发读写环境变量
        unsafe { std::env::set_var("ORT_DYLIB_PATH", dll) };
    }
}
