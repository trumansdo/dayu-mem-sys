//! 测试骨架：配置初始化、后端加载、库打开、断言收集
//!
//! 约定：
//!   - 所有场景必须通过 `Harness::init` 初始化，禁止各自拼配置
//!   - 所有断言通过 `Checks` 收集，最终由 runner 读取 `meta.json.checks`

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use dayu_core::DayuCore;
use dayu_domain::traits::EmbeddingBackend;
use dayu_domain::types::Config;
use dayu_storage::TriviumStorage;

use crate::config::Check;
use crate::paths::{self, ArtifactDir};

/// 一次运行的完整上下文
pub struct Harness {
    pub config: Arc<Config>,
    pub backend: Arc<dyn EmbeddingBackend>,
    pub store: TriviumStorage,
    pub core: DayuCore,
    pub run: ArtifactDir,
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
        run: ArtifactDir,
        overrides: impl FnOnce(&mut Config),
        reuse_db: bool,
    ) -> anyhow::Result<Self> {
        ensure_ort_dylib();
        // 日志是进程级资源（subscriber 只能装一次），目录由第一个调用的
        // 用例决定——一个 cargo test 进程 = 一次 run。
        crate::logging::init_once(Some(&run.log_dir()));

        let db_path = run.db_path();
        let log_dir = run.log_dir();
        // 目录由这里建，不是 `new_artifact`——只有真的写库/写日志的场景才需要它们。
        // `init_longterm` 走固定库和固定日志目录，不会走到这里。
        std::fs::create_dir_all(db_path.parent().unwrap_or(&db_path))?;
        std::fs::create_dir_all(&log_dir)?;
        if !reuse_db {
            paths::clear_db(&db_path)?;
        }

        let mut config = load_config(profile)?;
        config.db_path = Some(paths::rel(&db_path));
        config.log_dir = paths::rel(&log_dir);
        config.log_level = "warn".to_string();
        overrides(&mut config);
        dump_config(&run, &config)?;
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
        crate::logging::init_once(Some(&paths::log_dir()));
        let db = paths::main_db();
        let run = ArtifactDir {
            name: "longterm".to_string(),
            dir: paths::longterm_dir(),
        };
        if !db.exists() {
            anyhow::bail!(
                "长期库不存在：{}。先跑 `cargo run -p dayu-verification -- smoke longterm --reset`",
                db.display()
            );
        }
        let mut config = load_config("onnx")?;
        config.db_path = Some(paths::rel(&db));
        config.log_dir = paths::rel(&paths::log_dir());
        config.log_level = "warn".to_string();
        overrides(&mut config);
        dump_config(&run, &config)?;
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

    /// 批量嵌入（带缓存）
    ///
    /// `texts` 可以含重复项——内部先去重，算完再按原顺序回填。
    /// 返回的 `vectors[i]` 对应 `texts[i]`，长度严格相等。
    ///
    /// 缓存命中率在十万球基准里直接决定跑几分钟还是几十分钟，所以
    /// `chunk` 分批 + append-only 写入是必须的：中途失败只丢最后一批。
    pub async fn embed_cached(
        &self,
        texts: &[&str],
        meta: crate::cache::CacheMeta,
        chunk: usize,
    ) -> anyhow::Result<EmbedResult> {
        anyhow::ensure!(chunk > 0, "chunk 必须大于 0");
        let path = crate::paths::cache_dir().join(cache_file_name(&meta));
        let mut cache = crate::cache::Cache::open(path.clone(), meta)?;

        // 去重但保留首次出现顺序：顺序稳定，缓存缺失的批次就可预测
        let mut uniq: Vec<&str> = Vec::with_capacity(texts.len());
        let mut seen = std::collections::HashSet::with_capacity(texts.len());
        for t in texts {
            if seen.insert(*t) {
                uniq.push(*t);
            }
        }

        let missing: Vec<&str> = uniq
            .iter()
            .copied()
            .filter(|t| !cache.contains(t))
            .collect();

        let mut api_calls = 0usize;
        for part in missing.chunks(chunk) {
            // 后端接口收 `&[String]`（内部分批时自己持有所有权），
            // 这里必须拷一份；chunk=64 时开销可忽略。
            let owned: Vec<String> = part.iter().map(|s| (*s).to_string()).collect();
            let vectors = self
                .backend
                .embed_batch(&owned)
                .await
                .map_err(|e| anyhow::anyhow!("批量嵌入失败（{} 条）: {e}", part.len()))?;
            anyhow::ensure!(
                vectors.len() == part.len(),
                "后端返回 {} 个向量，但请求了 {} 条",
                vectors.len(),
                part.len()
            );
            let entries: Vec<(String, Vec<f32>)> = part
                .iter()
                .zip(vectors)
                .map(|(t, v)| ((*t).to_string(), v))
                .collect();
            cache.append(&entries)?;
            api_calls += 1;
        }

        let vectors: Vec<Vec<f32>> = texts
            .iter()
            .map(|t| {
                cache.get(t).cloned().with_context(|| {
                    format!("嵌入缓存缺少文本（前 40 字：{}）", &t[..t.len().min(40)])
                })
            })
            .collect::<anyhow::Result<_>>()?;

        Ok(EmbedResult {
            vectors,
            unique: uniq.len(),
            missing: missing.len(),
            api_calls,
            cache_path: crate::paths::rel(&path),
        })
    }

    /// 批量建球 + 批量连边
    ///
    /// 两个操作各开一个事务，而不是每条一个——十万球规模下逐条建球
    /// 会慢到不可用（每球一个事务）。
    ///
    /// `edges` 的下标指向 `mems`；端点越界的边直接丢弃而不是报错，
    /// 因为 `build_edges` 可能被独立测试过而 mems 被截断。
    pub async fn seed_graph(
        &self,
        mems: &[crate::dataset::Memory],
        vectors: &[Vec<f32>],
        edges: &crate::corpus::Edges,
    ) -> anyhow::Result<(Vec<dayu_domain::types::BallId>, usize)> {
        anyhow::ensure!(
            mems.len() == vectors.len(),
            "mems 与 vectors 长度不一致：{} vs {}",
            mems.len(),
            vectors.len()
        );

        let items: Vec<(String, Vec<f32>, f64)> = mems
            .iter()
            .zip(vectors)
            .map(|(m, v)| (m.text.clone(), v.clone(), 1.0))
            .collect();
        let ids = self
            .core
            .create_balls_batch(&self.store, &items)
            .await
            .map_err(|e| anyhow::anyhow!("批量建球失败: {e}"))?;

        let links: Vec<(dayu_domain::types::BallId, dayu_domain::types::BallId, f64)> = edges
            .a
            .iter()
            .zip(&edges.b)
            .zip(&edges.w)
            .filter(|((x, y), _)| **x < mems.len() && **y < mems.len())
            .map(|((x, y), w)| (ids[*x], ids[*y], *w as f64))
            .collect();
        let pipes = self
            .core
            .link_balls_batch(&self.store, &links)
            .await
            .map_err(|e| anyhow::anyhow!("批量连边失败: {e}"))?;

        Ok((ids, pipes))
    }
}

/// 批量嵌入的返回
pub struct EmbedResult {
    /// 与输入 `texts` 等长、同序
    pub vectors: Vec<Vec<f32>>,
    /// 去重后的条数
    pub unique: usize,
    /// 缓存未命中的条数（= 真正调后端的条数）
    pub missing: usize,
    /// 调后端的批次数
    pub api_calls: usize,
    pub cache_path: String,
}

/// 缓存文件名：与 `paths::cache_path` 同构，但直接从 `CacheMeta` 取字段
fn cache_file_name(meta: &crate::cache::CacheMeta) -> String {
    format!(
        "{}-{}-{}-{}-{}.jsonl",
        crate::paths::slug(&meta.backend),
        crate::paths::slug(&meta.model),
        meta.dim,
        crate::paths::slug(&meta.dataset),
        &meta.source_hash[..meta.source_hash.len().min(8)],
    )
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
    run: &ArtifactDir,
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

/// 把当次运行实际生效的配置写成 `config.toml`
///
/// 为什么必须落盘：一次运行的完整输入是「代码版本 + 配置 + 数据 + 场景参数」。
/// 前三个里代码在 git 里、数据在 `data/` 里，只有配置是叠加出来的
/// （base.toml + profile + overrides + 运行时注入），事后无法重建。
/// 旧 cjs 版 `runner.cjs` 会拷一份，重写 harness 时丢了这个功能——
/// 导致「跑完一次却不知道它用的是哪套参数」。
///
/// 为什么不用 `toml::to_string(&config)` 直出：TOML 没有 null，
/// `Option::None` 会让序列化直接报错。而 `Config` 里有 8 个 Option 字段
/// （`db_path`、`embedding_dim`、各 `gpu_layers` 等），绝大多数时候是 None。
/// 所以先转 JSON，剔掉 null，再转 TOML——被剔的字段在反序列化时会回落到
/// `Default`，语义上等价于「没设」。
fn dump_config(run: &ArtifactDir, config: &Config) -> anyhow::Result<()> {
    let body = config_to_toml(config)?;
    let header = format!(
        "# 当次运行实际生效的配置\n\
         #\n\
         # 自动生成，不要手改。值 = config/base.toml + profile 覆盖\n\
         # + 场景 overrides + 运行时注入的 db_path/log_dir。\n\
         # 值为 null 的 Option 字段已剔除——反序列化时会回落到默认值。\n\
         # 想复现这次运行：用本文件作为 `--config` 即可。\n\
         \n"
    );
    std::fs::write(run.config_path(), header + &body)?;
    Ok(())
}

/// 把配置序列化成 TOML 文本（剔除 null）
///
/// 场景矩阵需要为每个参数组合生成一份临时配置传给 `dayu-mem-cli --config`，
/// 跟 `dump_config` 用的是同一套序列化规则——两边必须一致，
/// 否则「矩阵里的组合」和「手动跑的组合」会出现细微差异。
pub fn config_to_toml(config: &Config) -> anyhow::Result<String> {
    let mut value = serde_json::to_value(config)?;
    strip_nulls(&mut value);
    let toml_value: toml::Value = toml::Value::try_from(value)
        .map_err(|e| anyhow::anyhow!("配置转 TOML 失败: {e}"))?;
    toml::to_string_pretty(&toml_value)
        .map_err(|e| anyhow::anyhow!("配置序列化失败: {e}"))
}

/// 递归剔除 JSON 对象里的 null 值
fn strip_nulls(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            map.retain(|_, val| !val.is_null());
            for val in map.values_mut() {
                strip_nulls(val);
            }
        }
        serde_json::Value::Array(arr) => {
            for val in arr.iter_mut() {
                strip_nulls(val);
            }
        }
        _ => {}
    }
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

    /// 落盘的 config.toml 必须能被重新加载成同一个配置
    ///
    /// 这是「用本文件复现一次运行」这个承诺的唯一保障。
    /// 验证重点：`Option` 字段被剔除后能回落（而不是报缺字段）。
    #[test]
    fn dumped_config_roundtrips() {
        let dir = std::env::temp_dir().join(format!("cfg-roundtrip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = ArtifactDir {
            name: "roundtrip".to_string(),
            dir: dir.clone(),
        };

        let mut cfg = Config::default();
        cfg.total_water_budget = 7.25;
        cfg.db_path = Some("some/db.tdb".to_string().into());
        // `embedding_dim` / `embedding_gpu_layers` 保持 None——它们是
        // 最容易被 TOML 拒绝的字段
        assert!(cfg.embedding_dim.is_none());

        dump_config(&run, &cfg).unwrap();

        let text = std::fs::read_to_string(run.config_path()).unwrap();
        let back: Config = toml::from_str(&text).expect("落盘的 config.toml 无法重新加载");

        assert_eq!(back.total_water_budget, 7.25);
        assert_eq!(back.db_path, cfg.db_path);
        assert!(back.embedding_dim.is_none());
        // 抽查一个子表字段，确认嵌套没丢
        assert_eq!(back.merge.write_threshold, cfg.merge.write_threshold);

        std::fs::remove_dir_all(&dir).ok();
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
    let dll = paths::ort_dylib();
    if dll.exists() {
        // SAFETY: 各场景在单线程初始化阶段调用，无并发读写环境变量
        unsafe { std::env::set_var("ORT_DYLIB_PATH", dll) };
    }
}
