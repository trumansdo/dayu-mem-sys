//! 命名空间注册表：一个 namespace 一个独立的 TriviumDB 文件
//!
//! 为什么按 namespace 分库而不是分表/加前缀：
//! - `reset` 退化为删文件，无状态残留，评测问与问之间不可能互相污染
//! - 评测时 namespace 数 = 样本数（100–500），单库几百 KB 到几 MB，磁盘压力可接受
//!
//! 并发模型：评测 harness 用 4 个 worker 并行跑不同问题，每个 worker 独占一个
//! namespace。因此注册表只需要保证「取状态」这一步互斥，取到 `Arc<NamespaceState>`
//! 之后的所有操作都在锁外进行——不同 namespace 之间完全不争用。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use dayu_core::DayuCore;
use dayu_domain::traits::EmbeddingBackend;
use dayu_domain::types::{BallId, Config, ConsolidationConfig};
use dayu_storage::TriviumStorage;

/// 单个 namespace 的运行时状态
pub struct NamespaceState {
    pub core: DayuCore,
    pub storage: TriviumStorage,
    /// 每个 session 最后写入的球：用于把同一会话的相邻回合连成管道
    last_ball: Mutex<HashMap<String, BallId>>,
}

impl NamespaceState {
    /// 取出并清空该 session 的上一个球
    pub fn take_last_ball(&self, session_id: &str) -> Option<BallId> {
        self.last_ball
            .lock()
            .ok()
            .and_then(|mut m| m.remove(session_id))
    }

    pub fn set_last_ball(&self, session_id: &str, id: BallId) {
        if let Ok(mut m) = self.last_ball.lock() {
            m.insert(session_id.to_string(), id);
        }
    }
}

/// 嵌入缓存上限：超过后不再写入新条目（只命中已有的）
///
/// 评测会为每个问题重建整个 haystack，同一批 turn 被重复嵌入 N 次；
/// 缓存把 N 次远程调用压成 1 次。上限存在的意义只是防止异常输入把内存打爆。
///
/// **这不是磁盘缓存**：条目只活在进程堆里，进程退出即消失，不读写任何文件。
/// 它等价于「同一进程内对纯函数的记忆化」——模型确定性保证命中与重算逐位相同。
/// 磁盘缓存只允许存在于 `test/lib/cache.cjs`（测试工具侧）；核心路径每次都必须
/// 真的走嵌入模型，否则换模型后会拿旧向量。CI 有一条 `No Disk Cache In Core`
/// 守着这条边界。
const EMBED_CACHE_MAX: usize = 200_000;

pub struct Registry {
    config: Arc<Config>,
    backend: Arc<dyn EmbeddingBackend>,
    store_dir: PathBuf,
    dim: usize,
    /// `None` = 不连管道（纯余弦 Top-N 对照组）
    link_weight: Option<f64>,
    namespaces: RwLock<HashMap<String, Arc<NamespaceState>>>,
    embed_cache: Mutex<HashMap<String, Arc<Vec<f32>>>>,
    /// 最后一次收到请求的 Unix 秒。离线巩固靠它判断「现在有没有人在用」
    last_request_at: AtomicI64,
    /// 统一时间源。
    ///
    /// 正常是 `SystemClock`；`DAYU_TEST_CLOCK=1` 时换成 `MockClock`，
    /// 让评测能把历史对话按真实时间轴重放（衰减、归档、强化都依赖它）。
    /// 生产环境绝不能启用——外部请求会把时钟拨走。
    clock: Arc<dyn dayu_domain::traits::Clock>,
    /// 假时钟的具体类型（`trait object` 无法 downcast，另存一份便于设置）
    mock_clock: Option<Arc<dayu_domain::traits::MockClock>>,
}

impl Registry {
    pub fn new(
        config: Arc<Config>,
        backend: Arc<dyn EmbeddingBackend>,
        store_dir: PathBuf,
        link_weight: Option<f64>,
    ) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&store_dir)?;
        // 条目 9.7：配置变更审计。serve 是长驻进程，配置只在启动时读一次，
        // 所以「这次启动的配置」与「上次启动的配置」比对就是完整的变更历史。
        let audit_path = store_dir.join(".config_snapshot");
        if let Some(p) = audit_path.to_str() {
            match dayu_config::audit::check_and_record(&config, p) {
                Ok(Some(a)) => tracing::info!(
                    version = a.version,
                    changed = a.changes.len(),
                    "配置已变更（详见 dayu::config_audit 日志）"
                ),
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "配置审计失败，继续启动"),
            }
        }
        let dim = backend.dimension();
        let mock_clock = if std::env::var("DAYU_TEST_CLOCK").as_deref() == Ok("1") {
            tracing::warn!("DAYU_TEST_CLOCK=1：使用可设置的假时钟（仅限评测）");
            Some(Arc::new(dayu_domain::traits::MockClock::new()))
        } else {
            None
        };
        let clock: Arc<dyn dayu_domain::traits::Clock> = match &mock_clock {
            Some(m) => Arc::clone(m) as Arc<dyn dayu_domain::traits::Clock>,
            None => Arc::new(dayu_domain::traits::SystemClock),
        };
        Ok(Self {
            config,
            backend,
            store_dir,
            dim,
            link_weight,
            namespaces: RwLock::new(HashMap::new()),
            embed_cache: Mutex::new(HashMap::new()),
            last_request_at: AtomicI64::new(now_unix()),
            clock,
            mock_clock,
        })
    }

    /// 把时钟拨到指定时刻；非假时钟时为 no-op
    ///
    /// 用 `downcast` 而不是在 `Registry` 里存 `Option<Arc<MockClock>>`：
    /// 时钟只有一个来源，多存一份引用就有两个真相。
    pub fn set_clock(&self, t: chrono::DateTime<chrono::Utc>) {
        if let Some(mock) = self.clock_as_mock() {
            mock.set(t);
        }
    }

    fn clock_as_mock(&self) -> Option<&dayu_domain::traits::MockClock> {
        self.mock_clock.as_deref()
    }

    /// 记一次请求（离线巩固靠它判断空闲）
    pub fn touch(&self) {
        self.last_request_at.store(now_unix(), Ordering::Relaxed);
    }

    /// 距上次请求过了多少秒
    pub fn idle_secs(&self) -> i64 {
        now_unix() - self.last_request_at.load(Ordering::Relaxed)
    }

    /// 空闲是否达到阈值
    pub fn is_idle(&self, threshold_secs: u64) -> bool {
        self.idle_secs() >= threshold_secs as i64
    }

    pub fn consolidation_config(&self) -> &ConsolidationConfig {
        &self.config.consolidation
    }

    /// 已打开的 namespace 名列表（巩固遍历用）
    ///
    /// 只返回已经 `state()` 过的——巩固不去主动创建 namespace，
    /// 否则评测时会把上百个还没用到的库全部打开。
    pub fn namespace_names(&self) -> Vec<String> {
        self.namespaces
            .read()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    pub fn link_weight(&self) -> Option<f64> {
        self.link_weight
    }

    /// 取（必要时创建）namespace 的状态
    pub async fn state(&self, namespace: &str) -> anyhow::Result<Arc<NamespaceState>> {
        if let Some(st) = self
            .namespaces
            .read()
            .map_err(|_| anyhow::anyhow!("namespace 读锁被污染"))?
            .get(namespace)
            .cloned()
        {
            return Ok(st);
        }

        // 双检：并发创建同一 namespace 时只有一个真正 open
        let mut guard = self
            .namespaces
            .write()
            .map_err(|_| anyhow::anyhow!("namespace 写锁被污染"))?;
        if let Some(st) = guard.get(namespace).cloned() {
            return Ok(st);
        }

        let path = self.db_path(namespace);
        let path_str = path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("store 路径非 UTF-8: {}", path.display()))?;

        // 走统一入口：维度取后端实际值 + 校验嵌入模型指纹
        let storage = dayu_core::store::open_store(path_str, &self.config, self.backend.as_ref())
            .map_err(|e| anyhow::anyhow!("打开 namespace 库失败（{namespace}）：{e}"))?;
        let core = DayuCore::new(Arc::clone(&self.config), Arc::clone(&self.backend))
            .map_err(|e| anyhow::anyhow!("构造 DayuCore 失败（{namespace}）：{e}"))?
            .with_clock(Arc::clone(&self.clock));

        let st = Arc::new(NamespaceState {
            core,
            storage,
            last_ball: Mutex::new(HashMap::new()),
        });
        guard.insert(namespace.to_string(), Arc::clone(&st));
        Ok(st)
    }

    /// 清空 namespace：先从注册表移除（Drop 释放文件锁），再删文件
    pub fn reset(&self, namespace: &str) -> anyhow::Result<()> {
        let removed = self
            .namespaces
            .write()
            .map_err(|_| anyhow::anyhow!("namespace 写锁被污染"))?
            .remove(namespace);

        // 必须显式 drop：Arc 释放 → TriviumStorage Drop → Database 关闭 → 锁文件释放
        drop(removed);

        self.delete_db_files(namespace)
    }

    /// 向量：带内容缓存（相同文本只嵌入一次）
    pub async fn embed_cached(&self, text: &str) -> anyhow::Result<Arc<Vec<f32>>> {
        if let Some(v) = self
            .embed_cache
            .lock()
            .map_err(|_| anyhow::anyhow!("嵌入缓存锁被污染"))?
            .get(text)
            .cloned()
        {
            return Ok(v);
        }

        let vec = Arc::new(
            self.backend
                .embed(text)
                .await
                .map_err(|e| anyhow::anyhow!("嵌入失败：{e}"))?,
        );

        let mut cache = self
            .embed_cache
            .lock()
            .map_err(|_| anyhow::anyhow!("嵌入缓存锁被污染"))?;
        if cache.len() < EMBED_CACHE_MAX {
            cache.insert(text.to_string(), Arc::clone(&vec));
        }
        Ok(vec)
    }

    fn db_path(&self, namespace: &str) -> PathBuf {
        self.store_dir.join(format!("{}.tdb", sanitize(namespace)))
    }

    /// 删除 namespace 的全部分片文件
    ///
    /// Windows 上文件句柄释放到真正可删之间有微小延迟，故带重试。
    fn delete_db_files(&self, namespace: &str) -> anyhow::Result<()> {
        let prefix = format!("{}.tdb", sanitize(namespace));
        let entries = match std::fs::read_dir(&self.store_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(anyhow::anyhow!("读 store 目录失败：{e}")),
        };

        let targets: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            .map(|e| e.path())
            .collect();

        for path in targets {
            remove_with_retry(&path)?;
        }
        Ok(())
    }
}

fn remove_with_retry(path: &Path) -> anyhow::Result<()> {
    const ATTEMPTS: usize = 20;
    let mut last: Option<std::io::Error> = None;
    for i in 0..ATTEMPTS {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(10 * (i as u64 + 1)));
            }
        }
    }
    Err(anyhow::anyhow!(
        "删除 {} 失败（文件可能仍被占用）：{}",
        path.display(),
        last.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// namespace 只允许安全字符，防止 `../` 之类穿越到 store 目录外
fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn sanitize(namespace: &str) -> String {
    namespace
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 来源回合编码：写进 `Content.source: TurnId`，随球落库
#[derive(serde::Serialize, serde::Deserialize)]
pub struct SourceTurn {
    pub session_id: String,
    pub turn_idx: i64,
    #[serde(default)]
    pub session_idx: i64,
}

impl SourceTurn {
    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn decode(raw: &str) -> Option<Self> {
        if raw.is_empty() {
            return None;
        }
        serde_json::from_str(raw).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_blocks_path_traversal() {
        assert_eq!(sanitize("../etc/passwd"), "___etc_passwd");
        assert_eq!(sanitize("mceval-a1b2c3"), "mceval-a1b2c3");
    }

    #[test]
    fn source_turn_roundtrip() {
        let s = SourceTurn {
            session_id: "s|1".into(),
            turn_idx: 7,
            session_idx: 2,
        };
        let back = SourceTurn::decode(&s.encode()).unwrap();
        assert_eq!(back.session_id, "s|1", "分隔符不应参与编码");
        assert_eq!(back.turn_idx, 7);
        assert_eq!(back.session_idx, 2);
        assert!(SourceTurn::decode("").is_none());
    }
}
