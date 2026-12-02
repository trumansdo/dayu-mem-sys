//! TriviumDB 存储实现（真实嵌入式三模引擎，v0.9.0）
//!
//! 映射关系：
//! - `Ball` → Node：`embedding` 存 Vector 字段，其余字段存 JSON payload
//! - `Pipe` → 双向 Edge（label = `pipe`）：`pipe_base_thickness` 存 edge weight，
//!   其余字段存 edge metadata。无向管道落成两条有向边，两个方向都能走通。
//!
//! 事务：`begin_transaction` 收集脏球/脏管，`commit` 时一次性写入 TriviumDB 并 flush。
//! 持久化：TriviumDB 的 WAL + checkpoint 负责，不再有 JSON 全量重写。

use dayu_domain::error::*;
use dayu_domain::multivec::MultiVector;
use dayu_domain::traits::*;
use dayu_domain::types::*;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use triviumdb::{Database, NodeId};

/// 无向管道的边标签
const PIPE_LABEL: &str = "pipe";

/// `BallId` → `NodeId`
///
/// TriviumDB 把 NodeId 0 留作内部哨兵，而大禹的 `BallId` 从 0 开始，
/// 所以统一偏移 1。payload 里保留原始 `BallId`，读回时以 payload 为准。
#[inline]
fn to_node(id: BallId) -> NodeId {
    id.0 + 1
}

/// `NodeId` → `BallId`
#[inline]
fn to_ball(id: NodeId) -> BallId {
    BallId(id.saturating_sub(1))
}

/// 读取持久化的图版本号；文件不存在或内容损坏时从 0 开始
///
/// 版本号只用于「流动期间图有没有被改过」的判定，读不到时退化为 0
/// 只会让第一次写之后必然判定为「变过」，代价是多一次重算，不会数据错误。
fn load_graph_version(db_path: &str) -> u64 {
    std::fs::read_to_string(format!("{db_path}.gver"))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}
/// 审计日志节点 ID
///
/// TriviumDB 的 NodeId 0 是内部哨兵，球的 NodeId = BallId + 1，实际不会接近
/// u64::MAX。用一个远离球空间的常量存审计日志：不需要新增表结构，
/// 且能随事务一起提交——这正是条目 87「日志与状态变更同事务」要求的。
const LOG_NODE: NodeId = u64::MAX - 1;

/// 注入快照节点 ID（条目 91）
///
/// 与审计日志分开：日志是「永久保留」，快照是「只留最近几轮」——
/// 混在一个节点里会让环形淘汰把日志也削掉。
const SNAPSHOT_NODE: NodeId = u64::MAX - 2;

/// 冷层节点基址（条目 85）：`COLD_BASE - ball_id`
///
/// 每球一个节点而不是一个大 map：内容列表超限是逐球发生的，
/// 单节点存全库冷内容会让「淘汰一条」变成「重写整张表」。
const COLD_BASE: NodeId = u64::MAX / 2;

fn cold_node(ball_id: BallId) -> NodeId {
    COLD_BASE - ball_id.0
}

/// 多向量节点基址（`docs/35` §5.1）：`MULTIVECTOR_BASE - ball_id`
///
/// 与冷层同理，每球一个节点：
/// - 向量是 128 KB 量级，与球本身（几百字节）差两个数量级，
///   混在一个 payload 里会让所有读球的路径都被迫拖着它
/// - 写多向量和写球可以各自独立成败（编码可能失败，球仍该写入）
///
/// 取 `u64::MAX / 3`：低于 `COLD_BASE`（/2）但高于 `INTERNAL_NODE_FLOOR`（/4），
/// 既能被 `is_internal_node` 正确排除，又不会与球节点（BallId + 1）冲突。
const MULTIVECTOR_BASE: NodeId = u64::MAX / 3;

fn multivec_node(ball_id: BallId) -> NodeId {
    MULTIVECTOR_BASE - ball_id.0
}

/// 内部节点（审计日志 / 注入快照 / 冷层）的下界
///
/// 球的 NodeId = BallId + 1，实际用量远小于此。遍历全库时必须跳过内部节点：
/// 它们的 payload 不是 `Ball`，解析必然失败——不跳过就是每次遍历都刷一堆
/// 「payload 无法解析」的警告，把真正的损坏信号淹没。
const INTERNAL_NODE_FLOOR: NodeId = u64::MAX / 4;

fn is_internal_node(id: NodeId) -> bool {
    id >= INTERNAL_NODE_FLOOR
}

/// 保留多少轮注入快照
///
/// 隐式纠正只在「下一轮」有意义（用户对刚注入的记忆做出反应），
/// 8 轮足够覆盖多轮对话的上下文，又不会让节点无限增长。
const SNAPSHOT_KEEP: usize = 8;

/// 读审计日志（节点不存在时返回空）
fn load_correction_logs(db: &Database<f32>) -> Result<Vec<CorrectionLog>, StorageError> {
    match db.get(LOG_NODE) {
        Ok(Some(view)) => serde_json::from_value(view.payload)
            .map_err(|e| StorageError::Serialization(format!("[CORRECTION_LOG] {e}"))),
        Ok(None) => Ok(Vec::new()),
        Err(e) => Err(StorageError::Io(format!("[TRIVIUM_LOG] {e}"))),
    }
}

/// 读某球的冷层内容（节点不存在时返回空）
fn load_cold(db: &Database<f32>, ball_id: BallId) -> Result<Vec<Content>, StorageError> {
    match db.get(cold_node(ball_id)) {
        Ok(Some(view)) => {
            serde_json::from_value(view.payload).map_err(|e| StorageError::Serialization(format!("[COLD] {e}")))
        }
        Ok(None) => Ok(Vec::new()),
        Err(e) => Err(StorageError::Io(format!("[TRIVIUM_COLD] {e}"))),
    }
}

/// 读注入快照（节点不存在时返回空）
fn load_snapshots(db: &Database<f32>) -> Result<Vec<InjectionSnapshot>, StorageError> {
    match db.get(SNAPSHOT_NODE) {
        Ok(Some(view)) => {
            serde_json::from_value(view.payload).map_err(|e| StorageError::Serialization(format!("[SNAPSHOT] {e}")))
        }
        Ok(None) => Ok(Vec::new()),
        Err(e) => Err(StorageError::Io(format!("[TRIVIUM_SNAPSHOT] {e}"))),
    }
}

/// 读某球的多向量（节点不存在时返回 `None`）
fn load_multivector(db: &Database<f32>, ball_id: BallId) -> Result<Option<MultiVector>, StorageError> {
    match db.get(multivec_node(ball_id)) {
        Ok(Some(view)) => serde_json::from_value(view.payload)
            .map(Some)
            .map_err(|e| StorageError::Serialization(format!("[MULTIVEC] {e}"))),
        Ok(None) => Ok(None),
        Err(e) => Err(StorageError::Io(format!("[TRIVIUM_MULTIVEC] {e}"))),
    }
}

/// 默认向量维度（与 `Config::embedding_dim` 默认值一致）
const DEFAULT_DIM: usize = 512;

/// 默认刷盘间隔（写事务数）
///
/// TriviumDB 的 `flush()` 无条件全量重写全部文件，555 MB 的库要 3-5 s。
/// 回放每轮调一次，归档耗时就全是这 3 秒。
///
/// 100 的理由：
/// - 摊销 = 3 s / 100 = 30 ms/轮，相对单轮归档 ~350 ms 只占 8%
/// - 崩溃最多丢 100 次写入的索引增量，`needs_rebuild` 阈值是 25%
///   （86000 球的 25% 是 21500 球），100 球远不到
/// - 记忆本体走 WAL，不受影响
const DEFAULT_FLUSH_EVERY_N: u64 = 100;

// ============================================================
// 编码 / 解码
// ============================================================

/// `Ball` → (vector, payload)；payload 里 `embedding` 置空，避免重复存储
///
/// 条目 84：`content_list` 的 `text` 在落盘前压缩（`content_codec`）。
/// 压缩发生在**存储层**而不是 `Content` 结构里——上层拿到的永远是明文，
/// 只有 payload 里的字节是压缩态。这样所有渲染/比较路径都不用关心编码。
fn ball_to_payload(ball: &Ball) -> Result<(Vec<f32>, serde_json::Value), StorageError> {
    let mut v = serde_json::to_value(ball).map_err(|e| StorageError::Serialization(e.to_string()))?;
    if let Some(obj) = v.as_object_mut() {
        obj.insert("embedding".into(), serde_json::json!([]));
        // 逐条编码内容；`text` 换成 base64(压缩字节)，`encoding` 同步更新
        if let Some(list) = obj
            .get_mut("content_list")
            .and_then(|c| c.as_array_mut())
        {
            for content in list.iter_mut() {
                let Some(text) = content
                    .get("text")
                    .and_then(|t| t.as_str())
                else {
                    continue;
                };
                let encoded = crate::content_codec::encode(text);
                let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &encoded.bytes);
                if let Some(c) = content.as_object_mut() {
                    c.insert("text".into(), serde_json::json!(b64));
                    c.insert(
                        "encoding".into(),
                        serde_json::to_value(encoded.encoding)
                            .map_err(|e| StorageError::Serialization(e.to_string()))?,
                    );
                }
            }
        }
    }
    Ok((ball.embedding.clone(), v))
}

/// (vector, payload) → `Ball`
fn payload_to_ball(vector: Vec<f32>, mut payload: serde_json::Value) -> Option<Ball> {
    let obj = payload.as_object_mut()?;
    obj.insert("embedding".into(), serde_json::json!(vector));
    // 条目 84：按编码标记解压。解不开时保留 base64 原文，不 panic
    if let Some(list) = obj
        .get_mut("content_list")
        .and_then(|c| c.as_array_mut())
    {
        for content in list.iter_mut() {
            let Some(c) = content.as_object_mut() else {
                continue;
            };
            let Some(b64) = c
                .get("text")
                .and_then(|t| t.as_str())
            else {
                continue;
            };
            let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64) else {
                continue;
            };
            let encoding: ContentEncoding = c
                .get("encoding")
                .and_then(|e| serde_json::from_value(e.clone()).ok())
                .unwrap_or(ContentEncoding::Raw);
            let text = crate::content_codec::decode(&bytes, encoding);
            c.insert("text".into(), serde_json::json!(text));
        }
    }
    serde_json::from_value(payload).ok()
}

/// `Pipe` → (src, dst, weight, metadata)
fn pipe_to_edge(pipe: &Pipe) -> Result<(NodeId, NodeId, f32, serde_json::Value), StorageError> {
    let meta = serde_json::to_value(pipe).map_err(|e| StorageError::Serialization(e.to_string()))?;
    Ok((to_node(pipe.a), to_node(pipe.b), pipe.pipe_base_thickness as f32, meta))
}

/// edge(weight, metadata) → `Pipe`
///
/// **metadata 里的 f64 才是权威值**：edge weight 是 f32，只有 7 位有效数字，
/// 用它回填会让 0.9 变成 0.8999999761581421，水量计算随之漂移。
/// weight 只作为 metadata 缺字段时的兜底。
fn edge_to_pipe(weight: f32, meta: serde_json::Value) -> Option<Pipe> {
    let mut pipe: Pipe = serde_json::from_value(meta).ok()?;
    if pipe.pipe_base_thickness <= 0.0 {
        pipe.pipe_base_thickness = weight as f64;
    }
    Some(pipe)
}

// ============================================================
// 存储后端
// ============================================================

/// TriviumDB 存储后端
pub struct TriviumStorage {
    db: Arc<Mutex<Database<f32>>>,
    next_ball_id: Arc<AtomicU64>,
    next_pipe_id: Arc<AtomicU64>,
    dim: usize,
    /// 图版本号（docs/01 条目 78）：每次成功写事务递增
    graph_version: Arc<AtomicU64>,
    /// 版本号落盘位置：`{db_path}.gver`
    version_path: Arc<std::path::PathBuf>,
    /// 距上次真正 `db.flush()` 的写事务数
    ///
    /// TriviumDB 的 `flush()` **无条件全量重写**全部文件（实测 555 MB 库
    /// 要 2.8-5.0 s，即使一次写入都没有）。回放每轮调一次 `flush()`，
    /// 归档耗时就被这 3 秒吃掉。
    ///
    /// 但 `flush()` 刷的是**派生物**（`.vec` / `.pld` / `.gidx` / `.quiver`），
    /// 记忆本体（球 / 管道 / 水）走 WAL，`upsert_ball` 内部已同步落盘。
    /// 所以延迟刷不会丢记忆，最坏情况是崩溃后重建索引。
    writes_since_flush: Arc<AtomicU64>,
    /// 每多少次写事务才真正 `db.flush()`。`0` = 每次都刷（旧行为）。
    flush_every_n: Arc<AtomicU64>,
}

impl TriviumStorage {
    /// 用默认维度打开数据库
    pub fn new(path: &str) -> Result<Self, StorageError> {
        Self::with_dim(path, DEFAULT_DIM)
    }

    /// 探测已有数据库的向量维度
    ///
    /// 换嵌入模型时（`docs/02` 条目 6.8「换嵌入模型需要显式迁移」）必须先知道
    /// 旧库是多少维，否则 `with_dim` 直接用新维度打开会失败。
    ///
    /// 返回：
    /// - `Ok(None)`：路径上还没有数据库（首次创建）
    /// - `Ok(Some(d))`：已有库的维度
    ///
    /// 实现方式是「用默认维度试开，失败时读 `DimensionMismatch.expected`」——
    /// TriviumDB 的主库没有可读的 manifest（只有 immutable artifact 有），
    /// 而错误类型恰好带着库的真实维度。这个错误在 `open` 阶段产生，
    /// 不会创建或修改任何文件。
    pub fn probe_dimension(path: &str) -> Result<Option<usize>, StorageError> {
        if !std::path::Path::new(path).exists() {
            return Ok(None);
        }
        match Database::<f32>::open(path, DEFAULT_DIM) {
            Ok(db) => {
                let dim = db.dim();
                // 显式 drop 释放文件锁：调用方通常紧接着要用真实维度重新打开
                drop(db);
                Ok(Some(dim))
            }
            Err(triviumdb::TriviumError::DimensionMismatch { expected, .. }) => Ok(Some(expected)),
            Err(e) => Err(StorageError::Io(format!("[TRIVIUM_PROBE] {e}"))),
        }
    }

    /// 用指定维度打开数据库（维度一旦创建不可更改）
    ///
    /// 不校验嵌入模型指纹。要校验请用 [`Self::open_checked`]。
    pub fn with_dim(path: &str, dim: usize) -> Result<Self, StorageError> {
        Self::open_checked(path, dim, None)
    }

    /// 打开数据库并校验嵌入模型指纹（`docs/02` 条目 6.8）
    ///
    /// `expected = None` 时跳过校验（测试、只读工具、`probe_dimension` 用）。
    ///
    /// 三档行为：
    /// - **无 meta**（旧库）：按维度校验，通过则补写 meta——迁移期宽容，
    ///   否则所有已有库都要手工加 meta 才能启动
    /// - **指纹一致**：正常打开
    /// - **指纹不符**：拒绝。维度可能相同（pizza 512 vs bge-small 512），
    ///   这种混用算出的余弦「看起来正常、语义全错」，必须拦在打开阶段
    pub fn open_checked(
        path: &str,
        dim: usize,
        expected: Option<&crate::meta::StoreMeta>,
    ) -> Result<Self, StorageError> {
        let db = Database::<f32>::open(path, dim).map_err(|e| StorageError::Io(format!("[TRIVIUM_OPEN] {e}")))?;

        // 扫描已有节点与边，恢复 ID 分配器
        let ids = db
            .all_node_ids()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_SCAN] {e}")))?;

        // 元数据校验放在扫描之后：需要知道「库里有没有数据」才能区分
        // 「首次创建」与「来源不明的旧库」
        if let Some(meta) = expected
            && let Err(e) = Self::check_meta_or_fail(path, dim, meta, !ids.is_empty())
        {
            // 显式 drop 释放文件锁，否则调用方拿不到这个库
            drop(db);
            return Err(e);
        }
        // NodeId = BallId + 1，故下一个 BallId = max NodeId
        let max_node = ids
            .iter()
            .copied()
            .max()
            .unwrap_or(0);
        let mut max_pipe = 0u64;
        for id in &ids {
            // 读边失败必须向上报：吞掉的话 `max_pipe` 会偏小，`next_pipe_id`
            // 从 1 重新开始，新管道会与已有管道撞号（同一条边被两个 Pipe 覆盖）。
            let edges = db
                .get_edges(*id)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_SCAN_EDGES] {e}")))?;
            for e in edges
                .iter()
                .filter(|e| e.label == PIPE_LABEL)
            {
                if let Some(pid) = e
                    .metadata
                    .get("id")
                    .and_then(|v| v.as_u64())
                {
                    max_pipe = max_pipe.max(pid);
                }
            }
        }

        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            next_ball_id: Arc::new(AtomicU64::new(max_node.max(1))),
            next_pipe_id: Arc::new(AtomicU64::new(max_pipe + 1)),
            dim,
            graph_version: Arc::new(AtomicU64::new(load_graph_version(path))),
            version_path: Arc::new(std::path::PathBuf::from(format!("{path}.gver"))),
            writes_since_flush: Arc::new(AtomicU64::new(0)),
            flush_every_n: Arc::new(AtomicU64::new(DEFAULT_FLUSH_EVERY_N)),
        })
    }

    /// 指纹校验 + 旧库补写
    ///
    /// 维度不一致优先报维度错：那个错误信息更具体（告诉调用方实际多少维），
    /// 而且 `probe_dimension` 就是靠它工作的。
    fn check_meta_or_fail(
        path: &str,
        _dim: usize,
        expected: &crate::meta::StoreMeta,
        has_data: bool,
    ) -> Result<(), StorageError> {
        use crate::meta::{self, MetaCheck};

        match meta::check_meta(path, expected, has_data).map_err(|e| StorageError::Io(format!("[TRIVIUM_META] {e}")))? {
            MetaCheck::Match => Ok(()),
            // 空库：首次创建，写 meta 没有污染风险
            MetaCheck::Missing => {
                meta::write_meta(path, expected).map_err(|e| StorageError::Io(format!("[TRIVIUM_META] {e}")))?;
                tracing::info!(path, model = %expected.model_id, "新库已写入嵌入模型元数据");
                Ok(())
            }
            // 有数据但没 meta：来源不明。静默接管会让「用别的模型建的库」
            // 被当前模型认领，之后所有检索都是错的且查不出原因。
            MetaCheck::MissingButNotEmpty => Err(StorageError::Io(format!(
                "[TRIVIUM_META] 库里有数据但没有元数据，无法确认它是哪个嵌入模型建的：                 {path}
                 确认是同一模型后执行：dayu meta adopt --store {path} --model-id <模型标识>
                 换了模型请迁移：dayu reembed --store {path} --to <新库路径>"
            ))),
            MetaCheck::Mismatch { stored, current } => Err(StorageError::Io(format!(
                "[TRIVIUM_META] 嵌入模型不匹配：库里是 {stored}，当前配置是 {current}。                 换模型必须迁移：dayu reembed --store {path} --to <新库路径>"
            ))),
        }
    }

    /// 向量维度
    pub fn dimension(&self) -> usize {
        self.dim
    }

    /// 条件落盘：距上次真刷不足 `flush_every_n` 个写事务时直接返回
    ///
    /// `flush_every_n = 0` 时退化为「每次都刷」（旧行为，测试用）。
    pub fn flush(&self) -> Result<(), StorageError> {
        let every = self.flush_every_n.load(Ordering::Relaxed);
        if every > 0 && self.writes_since_flush.load(Ordering::Relaxed) < every {
            return Ok(());
        }
        self.flush_force()
    }

    /// 无条件落盘（测试、优雅关闭、`set_flush_every_n(0)` 用）
    ///
    /// 一次调用会重写 `.vec` / `.pld` / `.gidx` / `.quiver` / `.tdb`，
    /// 555 MB 的库要 3-5 s。只在真正需要持久化索引时调。
    pub fn flush_force(&self) -> Result<(), StorageError> {
        let mut db = self.lock()?;
        db.flush()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_FLUSH] {e}")))?;
        self.writes_since_flush.store(0, Ordering::Relaxed);
        Ok(())
    }

    /// 设置刷盘间隔（写事务数）。`0` = 每次写都刷。
    pub fn set_flush_every_n(&self, n: u64) {
        self.flush_every_n.store(n, Ordering::Relaxed);
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Database<f32>>, StorageError> {
        self.db
            .lock()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_LOCK] {e}")))
    }
}

#[async_trait::async_trait]
impl StorageBackend for TriviumStorage {
    fn flush(&self) -> Result<(), StorageError> {
        TriviumStorage::flush(self)
    }

    fn flush_force(&self) -> Result<(), StorageError> {
        TriviumStorage::flush_force(self)
    }

    async fn get_ball(&self, id: BallId) -> Result<Option<Ball>, StorageError> {
        let db = self.lock()?;
        match db.get(to_node(id)) {
            Ok(Some(view)) => Ok(payload_to_ball(view.vector, view.payload)),
            Ok(None) => Ok(None),
            Err(e) => Err(StorageError::Io(format!("[TRIVIUM_GET] {e}"))),
        }
    }

    async fn get_balls(&self, ids: &[BallId]) -> Result<Vec<Ball>, StorageError> {
        let db = self.lock()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Ok(Some(view)) = db.get(to_node(*id))
                && let Some(ball) = payload_to_ball(view.vector, view.payload)
            {
                out.push(ball);
            }
        }
        Ok(out)
    }

    async fn load_subgraph(&self, starts: &[BallId], depth: usize) -> Result<SubGraph, StorageError> {
        let db = self.lock()?;

        // BFS 收集 depth 跳内的节点
        let mut visited: HashSet<NodeId> = starts
            .iter()
            .map(|b| to_node(*b))
            .collect();
        let mut frontier: HashSet<NodeId> = visited.clone();
        for _ in 0..depth {
            if frontier.is_empty() {
                break;
            }
            let mut next = HashSet::new();
            for id in &frontier {
                let ns = db
                    .neighbors(*id, 1)
                    .map_err(|e| StorageError::Io(format!("[TRIVIUM_NEIGHBORS] {e}")))?;
                next.extend(ns);
            }
            next.retain(|id| !visited.contains(id));
            if next.is_empty() {
                break;
            }
            visited.extend(next.iter().copied());
            frontier = next;
        }

        // 读球
        //
        // 三种情况必须区分：节点不存在（边指向已删球，正常跳过）、
        // 读失败（I/O 错误，必须上报）、payload 损坏（记 warn 后跳过）。
        // 原先三种都当「跳过」处理，一次磁盘错误会静默变成「这个球不存在」。
        let mut balls = Vec::with_capacity(visited.len());
        for id in visited
            .iter()
            .filter(|id| !is_internal_node(**id))
        {
            match db.get(*id) {
                Ok(Some(view)) => match payload_to_ball(view.vector, view.payload) {
                    Some(ball) => balls.push(ball),
                    None => tracing::warn!(node_id = *id, "球 payload 无法解析，已跳过"),
                },
                Ok(None) => {}
                Err(e) => return Err(StorageError::Io(format!("[TRIVIUM_GET] {e}"))),
            }
        }

        // 读管道：双向边按 (min,max) 去重
        //
        // 只保留**两端都在子图内**的边。`db.get_edges(id)` 会返回跨出深度边界的边，
        // 直接收下就会得到一个悬空边（另一端没加载）——那等于绕过 `depth` 预算
        // 告诉调用方“外面还有个球”。当前两个消费者都做了防御跳过，但那是隐患：
        // 任何新消费者只要假设「子图是闭合的」就会读到不存在的球。
        let mut seen: HashSet<(u64, u64)> = HashSet::new();
        let mut pipes = Vec::new();
        for id in &visited {
            let edges = db
                .get_edges(*id)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_EDGES] {e}")))?;
            for e in edges
                .iter()
                .filter(|e| e.label == PIPE_LABEL)
            {
                if !visited.contains(&e.target_id) {
                    continue;
                }
                let key = if *id < e.target_id { (*id, e.target_id) } else { (e.target_id, *id) };
                if !seen.insert(key) {
                    continue;
                }
                if let Some(pipe) = edge_to_pipe(e.weight, e.metadata.clone()) {
                    pipes.push(pipe);
                }
            }
        }

        // 稳定顺序：TriviumDB 返回的边/节点顺序不保证稳定，而流动的 BFS 顺序会影响
        // 多源汇合结果（先到的路径先点亮）。按 id 排序保证同输入同输出（docs/26 第三层）。
        balls.sort_by_key(|b| b.id.0);
        pipes.sort_by_key(|p| p.id.0);
        Ok(SubGraph {
            balls,
            pipes,
            // 条目 78：子图带上加载时的图版本，供结算检测「流动期间图有没有被改过」
            graph_version: self
                .graph_version
                .load(Ordering::SeqCst),
        })
    }

    async fn search_by_embedding(&self, query: &[f32], top_k: usize) -> Result<Vec<(BallId, f32)>, StorageError> {
        if query.len() != self.dim {
            return Err(StorageError::DimensionMismatch {
                expected: self.dim,
                actual: query.len(),
            });
        }
        let db = self.lock()?;
        // expand_depth = 0：只做向量召回，图扩散由 FlowEngine 自己控制
        //
        // # 为什么多取一批
        //
        // 内部节点（多向量 / 冷层 / 快照）也是带零向量入库的，`search`
        // 会把它们一起排序。零向量的得分是 0，而真实球的余弦可能是负的——
        // 于是一批零分内部节点会占掉 `top_k` 的名额，再被下面的
        // `is_internal_node` 过滤掉，**净效果是有效候选变少**。
        // 实测：4833 球的库开多向量后节点翻倍，R@10 从 75% 掉到 35%，
        // 而重排通道根本没参与（`multivec.top_k=0` 时仍然掉）。
        //
        // 多取 `top_k` 倍再加固定余量，过滤后截回 `top_k`。
        let fetch = top_k.saturating_mul(4).saturating_add(256);
        let hits = db
            .search(query, fetch, 0, 0.0)
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_SEARCH] {e}")))?;

        let mut out = Vec::with_capacity(hits.len());
        for hit in hits {
            // 内部节点（冷层 / 注入快照 / 多向量）不参与向量召回。
            //
            // 它们写入时用的是零向量（`vec![0.0; dim]`），余弦为 0；
            // `start_ball_threshold` 允许配置成 0 时，这些节点会以
            // 0 分混进候选，再被 `to_ball` 反算成天文数字的 `BallId`。
            // 后续 `get_multivectors` 会拿这个假 ID 反查，撞上真球节点，
            // 报 `missing field` 之类的序列化错误。
            if is_internal_node(hit.id) {
                continue;
            }
            // 只排除 Deleted（软删）。
            //
            // Archived 仍要出现在结果里：条目 34 的「强线索唤醒」依赖
            // 「检索命中归档球 → 翻回 Active」这条路径。是否让它参与多跳扩散
            // 由流动层决定（`FlowEngine` 只把 Active/Contested 当起始球），
            // 存储层不该替上层做这个决定。
            let deleted = hit
                .payload
                .get("status")
                .and_then(|v| v.as_str())
                .is_some_and(|s| s == "Deleted");
            if !deleted {
                out.push((to_ball(hit.id), hit.score));
                if out.len() >= top_k {
                    break;
                }
            }
        }
        Ok(out)
    }

    async fn active_ball_count(&self) -> Result<usize, StorageError> {
        Ok(self
            .list_balls(Some(BallStatus::Active))
            .await?
            .len())
    }

    async fn allocate_ball_id(&self) -> Result<BallId, StorageError> {
        Ok(BallId(
            self.next_ball_id
                .fetch_add(1, Ordering::SeqCst),
        ))
    }

    async fn allocate_pipe_id(&self) -> Result<PipeId, StorageError> {
        Ok(PipeId(
            self.next_pipe_id
                .fetch_add(1, Ordering::SeqCst),
        ))
    }

    async fn list_balls(&self, status: Option<BallStatus>) -> Result<Vec<Ball>, StorageError> {
        let db = self.lock()?;
        let ids = db
            .all_node_ids()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_IDS] {e}")))?;
        let mut out = Vec::new();
        for id in ids
            .into_iter()
            .filter(|id| !is_internal_node(*id))
        {
            // 同 `load_subgraph`：读失败上报，不存在与 payload 损坏才跳过
            match db.get(id) {
                Ok(Some(view)) => match payload_to_ball(view.vector, view.payload) {
                    Some(ball) => {
                        if status.is_none_or(|s| ball.status == s) {
                            out.push(ball);
                        }
                    }
                    None => tracing::warn!(node_id = id, "球 payload 无法解析，已跳过"),
                },
                Ok(None) => {}
                Err(e) => return Err(StorageError::Io(format!("[TRIVIUM_GET] {e}"))),
            }
        }
        Ok(out)
    }

    async fn list_pipes(&self) -> Result<Vec<Pipe>, StorageError> {
        let db = self.lock()?;
        let ids = db
            .all_node_ids()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_IDS] {e}")))?;
        // 无向边在两端各存一条，按 (min,max) 去重
        let mut seen: HashSet<(u64, u64)> = HashSet::new();
        let mut out = Vec::new();
        for id in ids {
            let edges = db
                .get_edges(id)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_EDGES] {e}")))?;
            for e in edges
                .iter()
                .filter(|e| e.label == PIPE_LABEL)
            {
                let key = if id < e.target_id { (id, e.target_id) } else { (e.target_id, id) };
                if !seen.insert(key) {
                    continue;
                }
                if let Some(pipe) = edge_to_pipe(e.weight, e.metadata.clone()) {
                    out.push(pipe);
                }
            }
        }
        out.sort_by_key(|p| p.id.0);
        Ok(out)
    }

    async fn begin_transaction(&self) -> Result<Box<dyn StorageTx>, StorageError> {
        Ok(Box::new(TriviumTx {
            db: Arc::clone(&self.db),
            dirty_balls: HashMap::new(),
            dirty_pipes: HashMap::new(),
            ball_patches: HashMap::new(),
            pipe_patches: HashMap::new(),
            water_params: WaterParams::default(),
            commit_time: None,
            deleted_balls: Vec::new(),
            pending_logs: None,
            pending_snapshots: None,
            pending_cold: HashMap::new(),
            pending_multivec: HashMap::new(),
            dim: self.dim,
            next_ball_id: Arc::clone(&self.next_ball_id),
            next_pipe_id: Arc::clone(&self.next_pipe_id),
            graph_version: Arc::clone(&self.graph_version),
            version_path: Arc::clone(&self.version_path),
            writes_since_flush: Arc::clone(&self.writes_since_flush),
            flush_every_n: Arc::clone(&self.flush_every_n),
        }))
    }

    async fn graph_version(&self) -> Result<u64, StorageError> {
        Ok(self
            .graph_version
            .load(Ordering::SeqCst))
    }

    async fn load_cold_contents(&self, ball_id: BallId) -> Result<Vec<Content>, StorageError> {
        let db = self
            .db
            .lock()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_LOCK] {e}")))?;
        load_cold(&db, ball_id)
    }

    async fn load_cold_contents_batch(
        &self,
        ids: &[BallId],
    ) -> Result<Vec<(BallId, Vec<Content>)>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        // 一次加锁、循环读：TriviumDB 没有 `get_many`，能做到的只有这个。
        // 收益是让 recall 路径只占用临界区一次，而不是 N 次。
        let db = self
            .db
            .lock()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_LOCK] {e}")))?;
        let mut out = Vec::new();
        for id in ids {
            let contents = load_cold(&db, *id)?;
            if !contents.is_empty() {
                out.push((*id, contents));
            }
        }
        Ok(out)
    }

    async fn get_multivector(&self, ball_id: BallId) -> Result<Option<MultiVector>, StorageError> {
        let db = self
            .db
            .lock()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_LOCK] {e}")))?;
        load_multivector(&db, ball_id)
    }

    async fn get_multivectors(
        &self,
        ids: &[BallId],
    ) -> Result<Vec<Option<MultiVector>>, StorageError> {
        let db = self
            .db
            .lock()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_LOCK] {e}")))?;
        ids.iter().map(|id| load_multivector(&db, *id)).collect()
    }

    async fn latest_injection_snapshot(&self) -> Result<Option<InjectionSnapshot>, StorageError> {
        let db = self
            .db
            .lock()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_LOCK] {e}")))?;
        Ok(load_snapshots(&db)?.pop())
    }

    async fn list_correction_logs(&self) -> Result<Vec<CorrectionLog>, StorageError> {
        let db = self.lock()?;
        load_correction_logs(&db)
    }
}

// ============================================================
// 写事务
// ============================================================

struct TriviumTx {
    db: Arc<Mutex<Database<f32>>>,
    dirty_balls: HashMap<BallId, Ball>,
    dirty_pipes: HashMap<PipeId, Pipe>,
    /// 球字段级补丁（累加型）：commit 持锁后基于**最新值**合并
    ball_patches: HashMap<BallId, BallPatch>,
    /// 管道字段级补丁（累加型）
    pipe_patches: HashMap<PipeId, PipePatch>,
    /// 结算参数（由 `add_ball_water` 注入）
    water_params: WaterParams,
    /// 本事务的合并时刻（取所有 `now` 的最大值，保证衰减基准单调）
    commit_time: Option<chrono::DateTime<chrono::Utc>>,
    graph_version: Arc<AtomicU64>,
    version_path: Arc<std::path::PathBuf>,
    /// 提交成功后递增；`TriviumStorage::flush()` 据此判断要不要真刷
    writes_since_flush: Arc<AtomicU64>,
    /// 刷盘间隔（写事务数）。`0` = 每次写都刷
    flush_every_n: Arc<AtomicU64>,
    /// 待物理删除的球（`docs/32` R6），保序以便日志可读
    deleted_balls: Vec<BallId>,
    /// 本事务内已追加的审计日志（None = 还没读过）
    pending_logs: Option<Vec<CorrectionLog>>,
    /// 本事务内要写入的注入快照（None = 没写过）
    pending_snapshots: Option<Vec<InjectionSnapshot>>,
    /// 本事务内要转入冷层的内容，按球分组
    pending_cold: HashMap<BallId, Vec<Content>>,
    /// 本事务内要写入的多向量（`docs/35` §5.1）
    pending_multivec: HashMap<BallId, MultiVector>,
    /// 向量维度：审计日志节点也要写向量，必须与库维度一致
    dim: usize,
    /// 与存储共享的 ID 计数器。commit 时把计数器推到 `max(id) + 1`——
    /// 否则任何带显式 ID 的写入（seed、导入、合并）之后 `allocate_*_id`
    /// 都会发一个已被占用的 ID，直接覆盖别人的数据。
    next_ball_id: Arc<AtomicU64>,
    next_pipe_id: Arc<AtomicU64>,
}

#[async_trait::async_trait]
impl StorageTx for TriviumTx {
    async fn upsert_ball(&mut self, ball: &Ball) -> Result<(), StorageError> {
        self.dirty_balls
            .insert(ball.id, ball.clone());
        Ok(())
    }

    async fn add_ball_water(
        &mut self,
        id: BallId,
        raw_delta: f64,
        strengthen: bool,
        now: chrono::DateTime<chrono::Utc>,
        params: &WaterParams,
    ) -> Result<(), StorageError> {
        // 只记变化量：基线、衰减、`room` 全部推到 commit 持锁后算。
        // 这样两个并发结算各自累加自己的水量，commit 顺序应用时互不覆盖。
        self.water_params = *params;
        let patch = self
            .ball_patches
            .entry(id)
            .or_default();
        patch.raw_size += raw_delta;
        if strengthen {
            patch.raw_stability += raw_delta;
        }
        patch.watered_at = Some(
            patch
                .watered_at
                .map_or(now, |t| t.max(now)),
        );
        self.commit_time = Some(
            self.commit_time
                .map_or(now, |t| t.max(now)),
        );
        Ok(())
    }

    async fn append_cold_contents(&mut self, ball_id: BallId, contents: Vec<Content>) -> Result<(), StorageError> {
        self.pending_cold
            .entry(ball_id)
            .or_default()
            .extend(contents);
        Ok(())
    }

    async fn upsert_multivector(
        &mut self,
        ball_id: BallId,
        mv: &MultiVector,
    ) -> Result<(), StorageError> {
        self.pending_multivec
            .insert(ball_id, mv.clone());
        Ok(())
    }

    async fn append_injection_snapshot(&mut self, snapshot: InjectionSnapshot) -> Result<(), StorageError> {
        let mut snaps = match self.pending_snapshots.take() {
            Some(v) => v,
            None => {
                let db = self
                    .db
                    .lock()
                    .map_err(|e| StorageError::Io(format!("[TRIVIUM_LOCK] {e}")))?;
                load_snapshots(&db)?
            }
        };
        snaps.push(snapshot);
        // 环形淘汰：只留最近 SNAPSHOT_KEEP 轮
        if snaps.len() > SNAPSHOT_KEEP {
            let drop = snaps.len() - SNAPSHOT_KEEP;
            snaps.drain(..drop);
        }
        self.pending_snapshots = Some(snaps);
        Ok(())
    }

    async fn append_correction_log(&mut self, log: CorrectionLog) -> Result<(), StorageError> {
        // 追加到节点 payload 里。同事务内多次 append 会互相覆盖，
        // 所以每次先读「已提交 + 本事务已追加」的最新列表。
        let mut logs = match self.pending_logs.take() {
            Some(v) => v,
            None => {
                let db = self
                    .db
                    .lock()
                    .map_err(|e| StorageError::Io(format!("[TRIVIUM_LOCK] {e}")))?;
                load_correction_logs(&db)?
            }
        };
        logs.push(log);
        self.pending_logs = Some(logs);
        Ok(())
    }

    async fn increment_lit_count(&mut self, id: BallId, cap: usize) -> Result<(), StorageError> {
        // 只记增量，不读基线——与 `add_ball_water` 同理，避免并发覆盖。
        // 条目 25：不碰 last_watered / size / S。
        let patch = self
            .ball_patches
            .entry(id)
            .or_default();
        patch.lit_delta += 1;
        patch.lit_cap = cap.max(1) as u64;
        Ok(())
    }

    async fn update_ball_status(&mut self, id: BallId, status: BallStatus) -> Result<(), StorageError> {
        // 状态是覆盖语义，但也走 patch：避免把整对象写进 dirty_balls
        // 而把并发的 size 增量冲掉。
        self.ball_patches
            .entry(id)
            .or_default()
            .status = Some(status);
        Ok(())
    }

    async fn add_pipe_weight(
        &mut self,
        id: PipeId,
        a: BallId,
        b: BallId,
        delta: f64,
        now: chrono::DateTime<chrono::Utc>,
        ceiling: f64,
    ) -> Result<(), StorageError> {
        let patch = self
            .pipe_patches
            .entry(id)
            .or_default();
        patch.a = Some(a);
        patch.b = Some(b);
        patch.raw_weight += delta;
        patch.weight_ceiling = ceiling;
        patch.flowed_at = Some(
            patch
                .flowed_at
                .map_or(now, |t| t.max(now)),
        );
        self.commit_time = Some(
            self.commit_time
                .map_or(now, |t| t.max(now)),
        );
        Ok(())
    }

    async fn add_pipe_blocked(
        &mut self,
        id: PipeId,
        a: BallId,
        b: BallId,
        count: u32,
        now: chrono::DateTime<chrono::Utc>,
        cap: u32,
        decay_days: f64,
    ) -> Result<(), StorageError> {
        let patch = self
            .pipe_patches
            .entry(id)
            .or_default();
        patch.a = Some(a);
        patch.b = Some(b);
        patch.blocked_delta += count;
        patch.blocked_cap = cap;
        patch.blocked_decay_days = decay_days;
        patch.blocked_at = Some(
            patch
                .blocked_at
                .map_or(now, |t| t.max(now)),
        );
        self.commit_time = Some(
            self.commit_time
                .map_or(now, |t| t.max(now)),
        );
        Ok(())
    }

    async fn upsert_pipe(&mut self, pipe: &Pipe) -> Result<(), StorageError> {
        self.dirty_pipes
            .insert(pipe.id, pipe.clone());
        Ok(())
    }

    async fn delete_ball(&mut self, id: BallId) -> Result<(), StorageError> {
        // 同事务内先 upsert 又删除 = 抵消：连写入都不必发生
        self.dirty_balls.remove(&id);
        // 涉及该球的待写管道一并丢弃，否则 commit 时会重新建出悬挂边
        self.dirty_pipes
            .retain(|_, p| p.a != id && p.b != id);
        if !self.deleted_balls.contains(&id) {
            self.deleted_balls.push(id);
        }
        Ok(())
    }

    async fn commit(mut self: Box<Self>) -> Result<(), StorageError> {
        let mut db = self
            .db
            .lock()
            .map_err(|e| StorageError::Io(format!("[TRIVIUM_LOCK] {e}")))?;

        // ---- 先合并字段级补丁（`docs/01` 条目 4.1）----
        //
        // 补丁里只有「加了多少水」，没有「结果是多少」。基线、衰减、`room`
        // 全部用此刻锁内的最新值现算。两个并发结算顺序应用时，第二次会看到
        // 第一次写回的 size，于是用更小的 `room` 叠加——两次强化都落下。
        let now = self
            .commit_time
            .unwrap_or_else(chrono::Utc::now);

        for (id, patch) in std::mem::take(&mut self.ball_patches) {
            // 基线：本事务的完整覆盖优先（新建/合并），否则读库最新
            let base = self
                .dirty_balls
                .get(&id)
                .cloned()
                .or_else(|| {
                    db.get(to_node(id))
                        .ok()
                        .flatten()
                        .and_then(|v| payload_to_ball(v.vector, v.payload))
                });
            // 球已不存在（被并发删除）：跳过，幂等
            let Some(mut ball) = base else { continue };
            ball.apply_patch(&patch, now, &self.water_params);
            self.dirty_balls
                .insert(id, ball);
        }

        for (id, patch) in std::mem::take(&mut self.pipe_patches) {
            let base = self
                .dirty_pipes
                .get(&id)
                .cloned()
                .or_else(|| {
                    let (Some(a), Some(b)) = (patch.a, patch.b) else {
                        return None;
                    };
                    let (lo, hi) = if a.0 <= b.0 { (a, b) } else { (b, a) };
                    db.get_edges(to_node(lo))
                        .ok()?
                        .into_iter()
                        .find(|e| e.label == PIPE_LABEL && e.target_id == to_node(hi))
                        .and_then(|e| edge_to_pipe(e.weight, e.metadata))
                });
            let Some(mut pipe) = base else { continue };
            pipe.apply_patch(&patch, now);
            self.dirty_pipes
                .insert(id, pipe);
        }

        // 先把计数器推到所有已写入 ID 之上，再落盘。写在前面是为了让
        // 「写入失败」也不会留下一个低于已用 ID 的计数器。
        if let Some(max) = self
            .dirty_balls
            .keys()
            .map(|id| id.0)
            .max()
        {
            self.next_ball_id
                .fetch_max(max + 1, Ordering::SeqCst);
        }
        if let Some(max) = self
            .dirty_pipes
            .keys()
            .map(|id| id.0)
            .max()
        {
            self.next_pipe_id
                .fetch_max(max + 1, Ordering::SeqCst);
        }

        // ---- 批量写入（`docs/38`）----
        //
        // 旧实现逐条调 `db.upsert_with_id` / `db.upsert_edge`。每个
        // `upsert_with_id` 内部都新建一个 `TxBuilder` 并调一次 `commit_tx`，
        // 即一次完整 WAL 写入 + 五阶段应用。2000 段 = 2000 次 fsync。
        //
        // 改成收集到一个 `TxBuilder` 后 `commit_tx` 一次：
        // 实测 4000 条写入从 7.8 秒降到 0.17 秒（46 倍）。
        //
        // `insert_with_id` 对已存在 ID 返回 `NodeAlreadyExists`，
        // 所以必须先判断存在性——这与 `upsert_with_id` 的内部逻辑一致。
        let t_tx = std::time::Instant::now();
        let mut tb = triviumdb::database::TxBuilder::<f32>::new();

        for ball in self.dirty_balls.values() {
            let (vector, payload) = ball_to_payload(ball)?;
            let node = to_node(ball.id);
            if db
                .get(node)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_GET] {e}")))?
                .is_some()
            {
                tb.update_vector(node, &vector);
                tb.update_payload(node, payload);
            } else {
                tb.insert_with_id(node, &vector, payload);
            }
        }

        // 条目 87：审计日志与状态变更同事务落盘。
        // 日志节点用一个远离球空间的固定 NodeId，payload 是全量数组。
        if let Some(logs) = self.pending_logs.as_ref() {
            let payload =
                serde_json::to_value(logs).map_err(|e| StorageError::Serialization(format!("[CORRECTION_LOG] {e}")))?;
            // 审计日志不参与相似度检索，但向量长度必须与库维度一致
            let zero = vec![0.0f32; self.dim];
            if db
                .get(LOG_NODE)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_GET] {e}")))?
                .is_some()
            {
                tb.update_vector(LOG_NODE, &zero);
                tb.update_payload(LOG_NODE, payload);
            } else {
                tb.insert_with_id(LOG_NODE, &zero, payload);
            }
        }

        // 冷层（条目 85）：淘汰的内容按球追加，与球的 content_list 变更同事务
        for (ball_id, contents) in self.pending_cold.iter() {
            let mut all = load_cold(&db, *ball_id)?;
            all.extend(contents.iter().cloned());
            let payload = serde_json::to_value(&all).map_err(|e| StorageError::Serialization(format!("[COLD] {e}")))?;
            let zero = vec![0.0f32; self.dim];
            let node = cold_node(*ball_id);
            if db
                .get(node)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_GET] {e}")))?
                .is_some()
            {
                tb.update_vector(node, &zero);
                tb.update_payload(node, payload);
            } else {
                tb.insert_with_id(node, &zero, payload);
            }
        }

        // 注入快照（条目 91）：与注入本身同事务落盘
        if let Some(snaps) = self.pending_snapshots.as_ref() {
            let payload =
                serde_json::to_value(snaps).map_err(|e| StorageError::Serialization(format!("[SNAPSHOT] {e}")))?;
            let zero = vec![0.0f32; self.dim];
            if db
                .get(SNAPSHOT_NODE)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_GET] {e}")))?
                .is_some()
            {
                tb.update_vector(SNAPSHOT_NODE, &zero);
                tb.update_payload(SNAPSHOT_NODE, payload);
            } else {
                tb.insert_with_id(SNAPSHOT_NODE, &zero, payload);
            }
        }

        // 多向量（docs/35 §5.1）：每球一个独立节点，与球写入同事务
        //
        // 不写向量而是写 `None` 时保留旧节点：球的 content_list 可能没变，
        // 旧多向量仍有效（靠 content_fingerprint 判定）。
        for (ball_id, mv) in self.pending_multivec.iter() {
            let payload =
                serde_json::to_value(mv).map_err(|e| StorageError::Serialization(format!("[MULTIVEC] {e}")))?;
            let zero = vec![0.0f32; self.dim];
            let node = multivec_node(*ball_id);
            if db
                .get(node)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_GET] {e}")))?
                .is_some()
            {
                tb.update_vector(node, &zero);
                tb.update_payload(node, payload);
            } else {
                tb.insert_with_id(node, &zero, payload);
            }
        }

        for pipe in self.dirty_pipes.values() {
            let (a, b, weight, meta) = pipe_to_edge(pipe)?;
            // 无向管道落成双向边，两个方向都能走通。
            // `TxOp::Link` 本身就是 upsert 语义，不需要判存在性。
            tb.upsert_edge(a, b, PIPE_LABEL, weight, meta.clone());
            tb.upsert_edge(b, a, PIPE_LABEL, weight, meta);
        }

        // ---- 物理删除（docs/32 R6）----
        // 顺序：先断边，再删节点。不依赖底层 delete 的级联行为——
        // 自己断干净，无论 triviumdb 是否级联都不会留悬挂边。
        let mut to_delete: Vec<NodeId> = Vec::with_capacity(self.deleted_balls.len());
        for id in &self.deleted_balls {
            let node = to_node(*id);
            // 幂等：库里已经没有就直接跳过（delete_many_atomic 对不存在的节点
            // 返回 NodeNotFound，会让整批失败）
            if db
                .get(node)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_GET] {e}")))?
                .is_none()
            {
                continue;
            }
            let edges = db
                .get_edges(node)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_EDGES] {e}")))?;
            for e in edges
                .iter()
                .filter(|e| e.label == PIPE_LABEL)
            {
                tb.unlink(node, e.target_id);
            }
            to_delete.push(node);
        }

        // 一次提交：WAL 写入 + 五阶段应用只发生一次
        let pending = tb.pending_count();
        if pending > 0 {
            db.commit_tx(tb)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_COMMIT_TX] {e}")))?;
        }

        if !to_delete.is_empty() {
            db.delete_many_atomic(&to_delete)
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_DELETE] {e}")))?;
        }

        // 只有真正写过东西才算一次写事务。空事务（只读的 begin/commit）
        // 不该推高 `flush()` 的计数器——否则每轮召回都会让刷盘提前触发。
        if pending > 0 || !to_delete.is_empty() {
            self.writes_since_flush
                .fetch_add(1, Ordering::Relaxed);
        }

        tracing::debug!(
            ops = pending,
            balls = self.dirty_balls.len(),
            pipes = self.dirty_pipes.len(),
            multivec = self.pending_multivec.len(),
            deleted = to_delete.len(),
            tx_ms = t_tx.elapsed().as_millis(),
            "存储事务提交"
        );

        // 这里原本无条件 `db.flush()`——而 TriviumDB 的 flush 是**全量重写**
        // 全部文件（`.vec` / `.pld` / `.gidx` / `.quiver` / `.tdb`），
        // 555 MB 的库一次要 2.8-5.0 秒，即使只写了一个球。回放每轮一次
        // 事务，归档耗时就被这 3 秒吃掉（实测 `tests/flush_cost.rs`）。
        //
        // 记忆本体不靠它：上面的 `commit_tx` 已经把球 / 管道 / 水写进
        // WAL 并同步落盘。flush 刷的是**索引派生物**，丢了能从 WAL 重建。
        // 所以按 `flush_every_n` 降频（默认 100）。
        let every = self.flush_every_n.load(Ordering::Relaxed);
        let written = pending > 0 || !to_delete.is_empty();
        if every == 0 || (written && self.writes_since_flush.load(Ordering::Relaxed) >= every) {
            db.flush()
                .map_err(|e| StorageError::Io(format!("[TRIVIUM_FLUSH] {e}")))?;
            self.writes_since_flush.store(0, Ordering::Relaxed);
        }

        // 条目 78「版本冲突重算」：只要有 ball/pipe 变更就递增版本。
        // 写版本文件失败不阻断——版本号是「检测并发冲突」的优化，
        // 不是数据正确性的前提；阻断会让调用方误以为写入失败而重试。
        let changed = !self.dirty_balls.is_empty() || !self.dirty_pipes.is_empty() || !self.deleted_balls.is_empty();
        if changed {
            let v = self
                .graph_version
                .fetch_add(1, Ordering::SeqCst)
                + 1;
            if let Err(e) = std::fs::write(self.version_path.as_ref(), v.to_string()) {
                eprintln!("[dayu] 图版本号写入失败（不影响数据）: {e}");
            }
        }
        Ok(())
    }

    async fn rollback(self: Box<Self>) -> Result<(), StorageError> {
        // 脏数据只在内存里，丢弃即可
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayu_testkit::*;

    fn temp_store() -> (TriviumStorage, std::path::PathBuf) {
        let dir = dayu_testkit::temp_dir("store-");
        let path = dir.join("test.tdb");
        let store = TriviumStorage::new(path.to_str().unwrap()).unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn trivium_storage_insert_and_get() {
        let (store, _dir) = temp_store();
        let ball = sample_ball(1, 3.0, vec![0.1; 512]);

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&ball)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let got = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.id, BallId(1));
        assert!((got.ball_stored_size - 3.0).abs() < 1e-9);
        assert_eq!(got.embedding.len(), 512);
    }

    #[tokio::test]
    async fn trivium_storage_rollback() {
        let (store, _dir) = temp_store();
        let ball = sample_ball(1, 3.0, vec![0.1; 512]);

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&ball)
            .await
            .unwrap();
        tx.rollback().await.unwrap();

        assert!(
            store
                .get_ball(BallId(1))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn trivium_storage_persistence() {
        let dir = dayu_testkit::temp_dir("store-");
        let path = dir.join("test.tdb");
        let path_str = path
            .to_str()
            .unwrap()
            .to_string();

        {
            let store = TriviumStorage::new(&path_str).unwrap();
            let ball = sample_ball(7, 4.5, vec![0.2; 512]);
            let mut tx = store
                .begin_transaction()
                .await
                .unwrap();
            tx.upsert_ball(&ball)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            store.flush().unwrap();
        }

        // 重开：数据必须还在
        let store = TriviumStorage::new(&path_str).unwrap();
        let got = store
            .get_ball(BallId(7))
            .await
            .unwrap()
            .unwrap();
        assert!((got.ball_stored_size - 4.5).abs() < 1e-9);
    }

    // ---------- 物理删除（docs/32 R6）----------

    #[tokio::test]
    async fn delete_ball_removes_ball_and_its_pipes() {
        let (store, _dir) = temp_store();
        let a = sample_ball(1, 1.0, vec![0.1; 512]);
        let b = sample_ball(2, 1.0, vec![0.2; 512]);
        let pipe = sample_pipe(1, 1, 2, 0.5);

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&a)
            .await
            .unwrap();
        tx.upsert_ball(&b)
            .await
            .unwrap();
        tx.upsert_pipe(&pipe)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(
            store
                .list_pipes()
                .await
                .unwrap()
                .len(),
            1
        );

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.delete_ball(BallId(1))
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert!(
            store
                .get_ball(BallId(1))
                .await
                .unwrap()
                .is_none(),
            "被删的球必须查不到"
        );
        assert!(
            store
                .get_ball(BallId(2))
                .await
                .unwrap()
                .is_some(),
            "邻居球不能受牵连"
        );
        assert!(
            store
                .list_pipes()
                .await
                .unwrap()
                .is_empty(),
            "与被删球相连的管道必须一起消失，不留悬挂边"
        );
    }

    #[tokio::test]
    async fn delete_ball_is_idempotent() {
        let (store, _dir) = temp_store();
        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&sample_ball(1, 1.0, vec![0.1; 512]))
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.delete_ball(BallId(1))
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // 第二次删同一个球：不报错（合并流程里同一球可能被多簇引用）
        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.delete_ball(BallId(1))
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // 删一个从未存在过的球：同样不报错
        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.delete_ball(BallId(999))
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn upsert_then_delete_in_one_tx_leaves_nothing() {
        let (store, _dir) = temp_store();
        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&sample_ball(1, 1.0, vec![0.1; 512]))
            .await
            .unwrap();
        tx.delete_ball(BallId(1))
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert!(
            store
                .get_ball(BallId(1))
                .await
                .unwrap()
                .is_none(),
            "同事务内先写后删必须抵消，球不应落库"
        );
    }

    #[tokio::test]
    async fn delete_ball_drops_pending_pipes_of_that_ball() {
        let (store, _dir) = temp_store();
        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&sample_ball(1, 1.0, vec![0.1; 512]))
            .await
            .unwrap();
        tx.upsert_ball(&sample_ball(2, 1.0, vec![0.2; 512]))
            .await
            .unwrap();
        tx.upsert_pipe(&sample_pipe(1, 1, 2, 0.5))
            .await
            .unwrap();
        tx.delete_ball(BallId(1))
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert!(
            store
                .list_pipes()
                .await
                .unwrap()
                .is_empty(),
            "删除球时，该事务里尚未落库的管道也必须丢弃"
        );
    }

    #[tokio::test]
    async fn trivium_storage_increment_size() {
        let (store, _dir) = temp_store();
        let ball = sample_ball(1, 3.0, vec![0.1; 512]);
        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&ball)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        // size_gamma = 0 → room^0 = 1，退化为「不乘饱和因子」的纯增量
        tx.add_ball_water(
            BallId(1),
            2.0,
            true,
            chrono::Utc::now(),
            &WaterParams {
                size_gamma: 0.0,
                s_decay_days: 0.0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let got = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert!((got.ball_stored_size - 5.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn trivium_storage_increment_clamped() {
        let (store, _dir) = temp_store();
        let mut ball = sample_ball(1, 3.0, vec![0.1; 512]);
        ball.ball_size_ceiling = 5.0;
        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&ball)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.add_ball_water(
            BallId(1),
            10.0,
            true,
            chrono::Utc::now(),
            &WaterParams {
                size_gamma: 0.0,
                s_decay_days: 0.0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let got = store
            .get_ball(BallId(1))
            .await
            .unwrap()
            .unwrap();
        assert!((got.ball_stored_size - 5.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn trivium_storage_load_subgraph_chain() {
        let (store, _dir) = temp_store();
        let a = sample_ball(1, 1.0, vec![0.1; 512]);
        let b = sample_ball(2, 1.0, vec![0.2; 512]);
        let pipe = sample_pipe(1, 1, 2, 0.7);

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&a)
            .await
            .unwrap();
        tx.upsert_ball(&b)
            .await
            .unwrap();
        tx.upsert_pipe(&pipe)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let sub = store
            .load_subgraph(&[BallId(1)], 1)
            .await
            .unwrap();
        assert_eq!(sub.balls.len(), 2);
        assert_eq!(sub.pipes.len(), 1, "无向管道去重后只应有一条");
        assert!((sub.pipes[0].pipe_base_thickness - 0.7).abs() < 1e-6);
    }

    #[tokio::test]
    async fn trivium_storage_search_by_embedding() {
        let (store, _dir) = temp_store();
        let mut a = sample_ball(1, 1.0, vec![0.0; 512]);
        a.embedding[0] = 1.0;
        let mut b = sample_ball(2, 1.0, vec![0.0; 512]);
        b.embedding[1] = 1.0;

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&a)
            .await
            .unwrap();
        tx.upsert_ball(&b)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let mut q = vec![0.0f32; 512];
        q[0] = 1.0;
        let hits = store
            .search_by_embedding(&q, 2)
            .await
            .unwrap();
        assert_eq!(hits[0].0, BallId(1), "同向球应排第一");
        println!(
            "DEBUG scores: {:?}",
            hits.iter()
                .map(|(id, s)| (id.0, s))
                .collect::<Vec<_>>()
        );
        assert!((hits[0].1 - 1.0).abs() < 1e-3, "同向向量余弦应为 1.0，实际 {}", hits[0].1);
    }

    #[tokio::test]
    async fn trivium_storage_active_ball_count() {
        let (store, _dir) = temp_store();
        let a = sample_ball(1, 1.0, vec![0.1; 512]);
        let mut b = sample_ball(2, 1.0, vec![0.2; 512]);
        b.status = BallStatus::Archived;

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&a)
            .await
            .unwrap();
        tx.upsert_ball(&b)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(
            store
                .active_ball_count()
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn trivium_storage_pipe_operations() {
        let (store, _dir) = temp_store();
        let a = sample_ball(1, 1.0, vec![0.1; 512]);
        let b = sample_ball(2, 1.0, vec![0.2; 512]);
        let mut pipe = sample_pipe(1, 1, 2, 0.5);

        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_ball(&a)
            .await
            .unwrap();
        tx.upsert_ball(&b)
            .await
            .unwrap();
        tx.upsert_pipe(&pipe)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // 加粗后应读到新值
        pipe.pipe_base_thickness = 0.9;
        let mut tx = store
            .begin_transaction()
            .await
            .unwrap();
        tx.upsert_pipe(&pipe)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let sub = store
            .load_subgraph(&[BallId(2)], 1)
            .await
            .unwrap();
        let got = sub
            .pipes
            .iter()
            .find(|p| p.id == PipeId(1))
            .unwrap();
        assert!((got.pipe_base_thickness - 0.9).abs() < 1e-6);
    }

    #[tokio::test]
    async fn trivium_storage_dimension_mismatch_rejected() {
        let (store, _dir) = temp_store();
        let err = store
            .search_by_embedding(&[0.1; 8], 5)
            .await;
        assert!(matches!(err, Err(StorageError::DimensionMismatch { .. })));
    }
}
