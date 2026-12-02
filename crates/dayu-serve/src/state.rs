//! Profile 注册表：一个 profile 一个独立的 TriviumDB 文件
//!
//! profile 回答「这份记忆属于谁」——默认 `human`，也可以是某个 agent 的角色名、
//! 名字，或一次会话里明说的对话对象。每个 profile 落在
//! `{store_dir}/{profile}_dayu_mem.tdb`（`.vec` / `.wal` / `.pld.<gen>` 等
//! 伴随文件由 triviumdb 自行追加）。
//!
//! 为什么按 profile 分库而不是分表/加前缀：
//! - `reset` 退化为删文件，无状态残留，评测问与问之间不可能互相污染
//! - 评测时 profile 数 = 样本数（100–500），单库几百 KB 到几 MB，磁盘压力可接受
//! - 不同 agent / 角色 / 对话对象天然隔离，互不可见
//!
//! 并发模型：评测 harness 用 4 个 worker 并行跑不同问题，每个 worker 独占一个
//! profile。因此注册表只需要保证「取状态」这一步互斥，取到 `Arc<ProfileState>`
//! 之后的所有操作都在锁外进行——不同 profile 之间完全不争用。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use dayu_core::DayuCore;
use dayu_domain::traits::EmbeddingBackend;
use dayu_domain::types::{BallId, Config, ConsolidationConfig};
use dayu_storage::TriviumStorage;

/// 单个 profile 的运行时状态
pub struct ProfileState {
    pub core: DayuCore,
    pub storage: TriviumStorage,
    /// 词面索引库（每个 profile 一个）
    ///
    /// 放在这里而不是 `Registry`：词面索引天然是「这个 profile 的记忆」
    /// 的一部分，共享会让 A 的球出现在 B 的检索结果里。生命周期跟着
    /// profile 走，同时保证库句柄不提前释放。
    pub lexical: Option<Arc<std::sync::RwLock<dayu_lexical::LexicalStore>>>,
    /// 每个 session 最后写入的球：用于把同一会话的相邻回合连成管道
    last_ball: Mutex<HashMap<String, BallId>>,
    /// 图布局缓存。`graph_version` 变则失效重算。
    ///
    /// 用 `ArcSwap` 而非 `RwLock`：布局结果只读、整体替换，
    /// 读侧永远不用等锁，写侧一次原子换指针。
    layout: arc_swap::ArcSwapOption<crate::layout::Layout>,
    /// 缓存对应的图版本号
    layout_version: std::sync::atomic::AtomicU64,
}

impl ProfileState {
    /// 取出并清空该 session 的上一个球
    pub fn take_last_ball(&self, session_id: &str) -> Option<BallId> {
        self.last_ball
            .lock()
            .ok()
            .and_then(|mut m| m.remove(session_id))
    }

    /// 取缓存的布局（版本不匹配时返回 `None`）
    pub fn cached_layout(&self, version: u64) -> Option<Arc<crate::layout::Layout>> {
        if self
            .layout_version
            .load(std::sync::atomic::Ordering::Acquire)
            != version
        {
            return None;
        }
        self.layout.load_full()
    }

    /// 写入布局缓存
    pub fn store_layout(&self, version: u64, layout: crate::layout::Layout) {
        self.layout
            .store(Some(Arc::new(layout)));
        self.layout_version
            .store(version, std::sync::atomic::Ordering::Release);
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

/// 默认 profile：不指定时所有 agent 共享同一份记忆
pub const DEFAULT_PROFILE: &str = "human";

pub struct Registry {
    config: Arc<Config>,
    backend: Arc<dyn EmbeddingBackend>,
    /// 多向量后端（`docs/35` §5）；`None` = 通道关闭
    multivec: Option<Arc<dyn dayu_domain::traits::MultiVectorBackend>>,
    /// BM25 词面索引参数（`docs/35` §3.5）；`None` = 通道关闭
    ///
    /// 只存参数不存索引：索引是每个 profile 一个，在 `state()` 里
    /// 按需打开。共享一份索引会让多 profile 互相污染，而索引全放
    /// 内存又随球数线性增长（10 万球 × 40 词 ≈ 2 万词节点）。
    lexical: Option<dayu_lexical::Bm25Params>,
    store_dir: PathBuf,
    dim: usize,
    /// `None` = 不连管道（纯余弦 Top-N 对照组）
    link_weight: Option<f64>,
    profiles: RwLock<HashMap<String, Arc<ProfileState>>>,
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
    /// 进程启动时刻：`/admin/health` 用它报 uptime
    started_at: std::time::Instant,
    /// 流动轨迹（内存环形 + 可选落盘）
    traces: crate::trace::TraceStore,
    /// 图事件广播（SSE 用）
    ///
    /// `broadcast` 而不是 `watch`：每次流动都是一个独立事件，
    /// 慢客户端只丢自己的旧消息，不影响别人。
    events: tokio::sync::broadcast::Sender<crate::event::GraphEvent>,
}

/// 广播容量：一次可视化会话里流动不密集，128 足够覆盖瞬时积压
const EVENT_BUFFER: usize = 128;

impl Registry {
    pub fn new(
        config: Arc<Config>,
        backend: Arc<dyn EmbeddingBackend>,
        store_dir: PathBuf,
        link_weight: Option<f64>,
    ) -> anyhow::Result<Self> {
        Self::with_channels(config, backend, None, None, store_dir, link_weight)
    }

    /// 带增强通道的构造（`docs/35`）
    ///
    /// `multivec` / `lexical` 为 `None` 时两条通道关闭，行为与 `new` 完全一致。
    ///
    /// # 为什么只有 multivec 在 `Registry` 层注入
    ///
    /// 多向量模型是全局唯一的（加载一次几十 MB 显存），且无状态——
    /// 同一份模型服务所有 profile 不会串味。词面索引相反：它是有状态的
    /// 倒排表，共享会让 profile A 的球出现在 profile B 的检索结果里，
    /// 所以只把 BM25 参数放这里，索引本体在 `state()` 里按 profile 打开。
    pub fn with_channels(
        config: Arc<Config>,
        backend: Arc<dyn EmbeddingBackend>,
        multivec: Option<Arc<dyn dayu_domain::traits::MultiVectorBackend>>,
        lexical: Option<dayu_lexical::Bm25Params>,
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
            multivec,
            lexical,
            store_dir,
            dim,
            link_weight,
            profiles: RwLock::new(HashMap::new()),
            embed_cache: Mutex::new(HashMap::new()),
            last_request_at: AtomicI64::new(now_unix()),
            clock,
            mock_clock,
            started_at: std::time::Instant::now(),
            traces: crate::trace::TraceStore::in_memory(),
            events: {
                let (tx, _) = tokio::sync::broadcast::channel(EVENT_BUFFER);
                tx
            },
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
        self.last_request_at
            .store(now_unix(), Ordering::Relaxed);
    }

    /// 距上次请求过了多少秒
    pub fn idle_secs(&self) -> i64 {
        now_unix()
            - self
                .last_request_at
                .load(Ordering::Relaxed)
    }

    /// 空闲是否达到阈值
    pub fn is_idle(&self, threshold_secs: u64) -> bool {
        self.idle_secs() >= threshold_secs as i64
    }

    pub fn consolidation_config(&self) -> &ConsolidationConfig {
        &self.config.consolidation
    }

    /// 已打开的 profile 名列表（巩固遍历用）
    ///
    /// 只返回已经 `state()` 过的——巩固不去主动创建 profile，
    /// 否则评测时会把上百个还没用到的库全部打开。
    pub fn profile_names(&self) -> Vec<String> {
        self.profiles
            .read()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// 轨迹存储
    pub fn traces(&self) -> &crate::trace::TraceStore {
        &self.traces
    }

    /// 订阅图事件（SSE）
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<crate::event::GraphEvent> {
        self.events.subscribe()
    }

    /// 广播一个事件
    ///
    /// 没有订阅者时返回 `Err`——这不是错误，只是没人在看，
    /// 所以刻意忽略返回值。
    pub fn publish(&self, event: crate::event::GraphEvent) {
        let _ = self.events.send(event);
    }

    /// 进程已运行秒数
    pub fn uptime_secs(&self) -> u64 {
        self.started_at
            .elapsed()
            .as_secs()
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    pub fn link_weight(&self) -> Option<f64> {
        self.link_weight
    }

    /// 嵌入后端。切分流水线（`dayu_chunk::chunk_text`）需要它算句级嵌入。
    pub fn backend(&self) -> &Arc<dyn EmbeddingBackend> {
        &self.backend
    }

    /// 取（必要时创建）profile 的状态
    ///
    /// # 为什么是「读锁 → 构建 → 写锁」而不是「写锁贯穿」
    ///
    /// 构建过程包含 `.await`（`rebuild_lexical_index`），而
    /// `std::sync::RwLockWriteGuard` 不是 `Send`——持锁跨 `.await`
    /// 会让整个 future 不是 `Send`，`tokio::spawn` 直接编译不过。
    ///
    /// 拆成两段短锁 + 中间无锁构建，代价是可能重复构建一次（并发开
    /// 同一 profile），但第二段写锁里的 double-check 会丢弃重复的那个。
    /// 重复构建的代价是白读一次库，比「所有 handler 都不能 spawn」轻得多。
    pub async fn state(&self, profile: &str) -> anyhow::Result<Arc<ProfileState>> {
        if let Some(st) = self
            .profiles
            .read()
            .map_err(|_| anyhow::anyhow!("profile 读锁被污染"))?
            .get(profile)
            .cloned()
        {
            return Ok(st);
        }

        let path = self.db_path(profile);
        let path_str = path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("store 路径非 UTF-8: {}", path.display()))?
            .to_string();

        // 无锁构建（含 await）
        let storage = dayu_core::store::open_store(&path_str, &self.config, self.backend.as_ref())
            .map_err(|e| anyhow::anyhow!("打开 profile 库失败（{profile}）：{e}"))?;
        let mut core = DayuCore::new(Arc::clone(&self.config), Arc::clone(&self.backend))
            .map_err(|e| anyhow::anyhow!("构造 DayuCore 失败（{profile}）：{e}"))?
            .with_clock(Arc::clone(&self.clock));
        let mut lexical: Option<Arc<std::sync::RwLock<dayu_lexical::LexicalStore>>> = None;
        if let Some(mv) = self.multivec.as_ref() {
            core = core.with_multivec(Arc::clone(mv));
        }
        if let Some(params) = self.lexical {
            // 每个 profile 一个词面库：路径跟着 profile 走，删库 = 删记忆
            let lex_path = self.store_dir.join(format!("{profile}_dayu_lex.tdb"));
            match dayu_lexical::LexicalStore::open(&lex_path, params) {
                Ok(store) => {
                    let store = Arc::new(std::sync::RwLock::new(store));
                    core = core.with_lexical(Arc::clone(&store));
                    lexical = Some(store);

                    // 首次建库（或库被删）时补建一次。
                    //
                    // 平时不重建：库已经落了盘，重启后直接能用，这正是
                    // 把索引从内存搬出来的目的。只有「主库有球、词面库为空」
                    // 这个组合才说明索引缺失，需要补。
                    let empty = core
                        .lexical_doc_count()
                        .map(|n| n == 0)
                        .unwrap_or(false);
                    if empty {
                        if let Err(e) = core.rebuild_lexical_index(&storage).await {
                            tracing::warn!(
                                error = %e, profile,
                                "词面库为空且补建失败，该 profile 的词面通道不可用"
                            );
                        } else {
                            tracing::info!(profile, "词面库首次建库完成");
                        }
                    }
                }
                // 打不开就把词面通道对这个 profile 关掉，不影响余弦主路
                Err(e) => tracing::warn!(
                    error = %e, profile,
                    "词面库打开失败，该 profile 的词面通道关闭"
                ),
            }
        }

        let st = Arc::new(ProfileState {
            core,
            storage,
            lexical,
            last_ball: Mutex::new(HashMap::new()),
            layout: arc_swap::ArcSwapOption::empty(),
            layout_version: std::sync::atomic::AtomicU64::new(u64::MAX),
        });

        // 双检：并发创建同一 profile 时只保留先入表的那个
        let mut guard = self
            .profiles
            .write()
            .map_err(|_| anyhow::anyhow!("profile 写锁被污染"))?;
        if let Some(existing) = guard.get(profile).cloned() {
            return Ok(existing);
        }
        guard.insert(profile.to_string(), Arc::clone(&st));
        Ok(st)
    }

    /// 退出前刷盘：每个 profile 无条件 flush 一次
    ///
    /// 存储后端按 `storage_flush_every_n` 降频，最多有 `n` 次写入的
    /// 索引增量未落盘。数据本体在 WAL 里不会丢，但索引不刷的话下次启动
    /// 要重建（555 MB 库 3-5 s）。这里补上最后一次。
    ///
    /// 不返回错误：退出路径上单个 profile 失败不该阻止其他 profile 刷盘。
    pub fn flush_all(&self) {
        let profiles = match self.profiles.read() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        for (name, ps) in profiles.iter() {
            match ps.core.flush_force(&ps.storage) {
                Ok(()) => tracing::info!(profile = name, "退出刷盘完成"),
                Err(e) => tracing::warn!(profile = name, error = %e, "退出刷盘失败"),
            }
        }
    }

    /// 清空 profile：先从注册表移除（Drop 释放文件锁），再删文件
    pub fn reset(&self, profile: &str) -> anyhow::Result<()> {
        let removed = self
            .profiles
            .write()
            .map_err(|_| anyhow::anyhow!("profile 写锁被污染"))?
            .remove(profile);

        // 必须显式 drop：Arc 释放 → TriviumStorage Drop → Database 关闭 → 锁文件释放
        drop(removed);

        self.delete_db_files(profile)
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

    /// 批量嵌入（带缓存）
    ///
    /// 与 [`Self::embed_cached`] 的区别：缓存未命中的部分**一次**编码，
    /// 而不是逐条 `embed`。
    ///
    /// # 为什么需要
    ///
    /// `GgufEmbeddingBackend::embed` 每条都新建一次 `LlamaContext`
    /// （分配 KV cache），实测单条 0.32s。`archive_batch` 里被切分跳过
    /// 的 turn（碎片、过渡语）会落到单条路径，400 条就是 128 秒。
    ///
    /// 顺序与输入一致；重复文本只编一次（缓存会命中）。
    pub async fn embed_batch_cached(&self, texts: &[&str]) -> anyhow::Result<Vec<Arc<Vec<f32>>>> {
        let mut out: Vec<Option<Arc<Vec<f32>>>> = vec![None; texts.len()];
        let mut misses: Vec<(usize, &str)> = Vec::new();

        {
            let cache = self
                .embed_cache
                .lock()
                .map_err(|_| anyhow::anyhow!("嵌入缓存锁被污染"))?;
            for (i, t) in texts.iter().enumerate() {
                if let Some(v) = cache.get(*t) {
                    out[i] = Some(Arc::clone(v));
                } else {
                    misses.push((i, *t));
                }
            }
        }

        if misses.is_empty() {
            return Ok(out
                .into_iter()
                .map(|v| v.expect("全部命中缓存"))
                .collect());
        }

        let owned: Vec<String> = misses
            .iter()
            .map(|(_, t)| (*t).to_string())
            .collect();
        let vecs = self
            .backend
            .embed_batch(&owned)
            .await
            .map_err(|e| anyhow::anyhow!("批量嵌入失败：{e}"))?;
        if vecs.len() != misses.len() {
            return Err(anyhow::anyhow!(
                "批量嵌入返回 {} 个，期望 {}",
                vecs.len(),
                misses.len()
            ));
        }

        {
            let mut cache = self
                .embed_cache
                .lock()
                .map_err(|_| anyhow::anyhow!("嵌入缓存锁被污染"))?;
            for ((i, t), v) in misses.into_iter().zip(vecs) {
                let arc = Arc::new(v);
                if cache.len() < EMBED_CACHE_MAX {
                    cache.insert(t.to_string(), Arc::clone(&arc));
                }
                out[i] = Some(arc);
            }
        }

        Ok(out
            .into_iter()
            .map(|v| v.expect("全部填充"))
            .collect())
    }

    /// profile 的库文件路径
    ///
    /// 固定中缀 `_dayu_mem` + 后缀 `.tdb`：同一 store 目录下多 profile 并存时
    /// 一眼能看出文件属于谁；`.vec` / `.wal` / `.pld.<gen>` 等伴随文件由
    /// triviumdb 自行追加。
    fn db_path(&self, profile: &str) -> PathBuf {
        self.store_dir
            .join(db_file_name(profile))
    }

    /// 删除 profile 的全部分片文件
    ///
    /// Windows 上文件句柄释放到真正可删之间有微小延迟，故带重试。
    fn delete_db_files(&self, profile: &str) -> anyhow::Result<()> {
        let prefix = db_file_name(profile);
        let entries = match std::fs::read_dir(&self.store_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(anyhow::anyhow!("读 store 目录失败：{e}")),
        };

        let targets: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&prefix)
            })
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
        last.map(|e| e.to_string())
            .unwrap_or_default()
    ))
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// profile 只允许安全字符，防止 `../` 之类穿越到 store 目录外
///
/// 用 Unicode-aware 的 `is_alphanumeric`：`小红`、`あい`、`Ж` 都是合法文件名，
/// 不能因为不是 ASCII 就被抹成下划线——否则不同中文角色名会撞到同一个库。
/// 空串回落到 `DEFAULT_PROFILE`，避免产出 `_dayu_mem.tdb` 这种无主文件。
fn sanitize(profile: &str) -> String {
    let s: String = profile
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if s.is_empty() { DEFAULT_PROFILE.to_string() } else { s }
}

/// profile → 库文件名（不含目录）
///
/// 固定中缀 `_dayu_mem` + 后缀 `.tdb`：同一 store 目录下多 profile 并存时
/// 一眼能看出文件属于谁；`.vec` / `.wal` / `.pld.<gen>` 等伴随文件由
/// triviumdb 自行追加。
fn db_file_name(profile: &str) -> String {
    format!("{}_dayu_mem.tdb", sanitize(profile))
}

/// 来源回合编码：写进 `Content.source: TurnId`，随球落库
#[derive(serde::Serialize, serde::Deserialize)]
pub struct SourceTurn {
    pub session_id: String,
    pub turn_idx: i64,
    #[serde(default)]
    pub session_idx: i64,
    /// 说话方：`user` / `assistant` / `tool`。
    ///
    /// 存进球的 `Content.source`，用于区分「用户陈述的事实」和「模型的推测」。
    /// `#[serde(default)]` 保证老数据的 source JSON 仍能反序列化。
    #[serde(default)]
    pub role: String,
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

    /// 中文 / 日文 / 西里尔字母的 profile 名必须原样保留，
    /// 否则不同角色名会被抹成同一串下划线、撞进同一个库。
    #[test]
    fn sanitize_keeps_unicode_letters() {
        assert_eq!(sanitize("小红"), "小红");
        assert_eq!(sanitize("小明"), "小明");
        assert_ne!(sanitize("小红"), sanitize("小明"), "不同中文名不得撞库");
        assert_eq!(sanitize("あい"), "あい");
        assert_eq!(sanitize("Ж"), "Ж");
    }

    #[test]
    fn sanitize_falls_back_to_default_profile() {
        assert_eq!(sanitize(""), DEFAULT_PROFILE);
        assert_eq!(sanitize("///"), "___", "全是非法字符时保留占位，不回落");
    }

    #[test]
    fn db_file_name_has_profile_prefix_and_fixed_suffix() {
        assert_eq!(db_file_name("human"), "human_dayu_mem.tdb");
        assert_eq!(db_file_name("小红"), "小红_dayu_mem.tdb");
        assert_eq!(db_file_name(""), "human_dayu_mem.tdb");
        assert_eq!(db_file_name("a/b"), "a_b_dayu_mem.tdb");
    }

    /// 端到端：不同 profile 真的落到不同文件，且互不干扰
    #[tokio::test]
    async fn different_profiles_open_different_files() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            embedding_backend: "test".into(),
            embedding_dim: Some(16),
            ..Default::default()
        };
        let backend = dayu_core::load_embedding_backend(&cfg)
            .await
            .unwrap();
        let reg = Registry::new(Arc::new(cfg), backend, dir.path().to_path_buf(), None).unwrap();

        reg.state("human")
            .await
            .unwrap();
        reg.state("小红").await.unwrap();

        assert!(
            dir.path()
                .join("human_dayu_mem.tdb")
                .exists(),
            "缺省 profile 应落到 human_dayu_mem.tdb"
        );
        assert!(
            dir.path()
                .join("小红_dayu_mem.tdb")
                .exists(),
            "中文 profile 应保留原名，不得抹成下划线"
        );
        assert_eq!(reg.profile_names().len(), 2, "两个 profile 各自独立注册");
    }

    #[test]
    fn source_turn_roundtrip() {
        let s = SourceTurn {
            session_id: "s|1".into(),
            turn_idx: 7,
            session_idx: 2,
            role: "assistant".into(),
        };
        let back = SourceTurn::decode(&s.encode()).unwrap();
        assert_eq!(back.session_id, "s|1", "分隔符不应参与编码");
        assert_eq!(back.turn_idx, 7);
        assert_eq!(back.session_idx, 2);
        assert_eq!(back.role, "assistant");
        assert!(SourceTurn::decode("").is_none());

        // 老数据的 source JSON 没有 role，必须仍能反序列化。
        let legacy = r#"{"session_id":"s","turn_idx":1,"session_idx":0}"#;
        let old = SourceTurn::decode(legacy).expect("老数据应可解码");
        assert_eq!(old.role, "", "缺 role 时默认空串");
    }
}
