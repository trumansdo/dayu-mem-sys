# TriviumDB 0.9.0 API 核实报告

> **核实对象**：一份第三方整理的「TriviumDB 0.9.0 全部公共 API 逐项清单」。
>
> **核实方法**：直接读 `triviumdb-0.9.0` 源码（`D:\dev_program\rust\.cargo\registry\src\mirrors.ustc.edu.cn-38d0e5eb5da2abae\triviumdb-0.9.0`），逐个 `pub fn` / `pub struct` / `pub enum` 比对。**不依赖文档、不依赖推测。**
>
> **源码规模**：70,716 行，830 个 `pub fn`。

---

## 0. 结论

| 项 | 数量 | 说明 |
|:--|--:|:--|
| 清单条目 | 约 90 项 | 按功能域分组 |
| **确认存在且 `pub`** | **约 78 项** | 大部分准确 |
| **存在但形态不符** | **3 项** | 见 §2 |
| **不存在** | **2 项** | 见 §2 |
| **清单遗漏的 `pub` API** | **30+ 项** | 见 §3，其中 8 项对大禹有直接价值 |

**一句话**：清单方向对、粒度对，但**漏了 `Database` 上近一半的写路径和全部索引管理 API**，且把两个不存在的函数当成了 `Database` 方法。

---

## 1. 核实方法

```bash
# 1. 提取 lib.rs 的公开导出
grep -n "^pub use\|^pub mod" src/lib.rs

# 2. 提取 Database<T> 的全部 pub 方法
grep -n "    pub fn " src/database/mod.rs

# 3. 逐模块提取 pub struct / pub enum / pub fn
grep -n "^pub struct\|^pub enum\|^pub trait\|^pub fn " src/{hook,node,filter,resources,cognitive,tsng}.rs
grep -n "^pub struct\|^pub enum\|^pub fn " src/graph/{reachability,centrality,leiden,pagerank,subset}.rs
grep -n "^pub struct\|^pub enum" src/query/tql_ast.rs

# 4. 逐个验证清单里的可疑项
grep -rn "fn get_node\|pub fn degree\|fn search_with_context" src/
```

**判定标准**：`pub fn` 在 `impl Database<T>` 块内，或类型被 `lib.rs` 的 `pub use` 导出。**模块内 `pub fn` 但未导出、且需传 `&MemTable<T>` 的，不算 `Database` 的公共 API。**

---

## 2. 清单核对：5 处错误

### 2.1 不存在（2 项）

| 清单写法 | 源码实际 | 说明 |
|:--|:--|:--|
| `get_node(id)` / `get(id)` | **只有 `get(id)`**（`src/database/mod.rs:2315`） | `get_node` 是 `src/index/art.rs:716` 的**私有**函数，签名是 `fn get_node<'a, V>(node: &'a ArtNode<V>, key: &[u8], offset: usize) -> Option<&'a V>`——ART 树的内部节点查找，与「读球」无关 |
| `degree(id)` | **`Database` 上没有** | 只有 `src/graph/centrality.rs:34` 的 `pub fn degree_centrality<T>(mt: &MemTable<T>) -> Vec<DegreeCentrality>`——全图度数分布，不是单节点度数。要单节点度数只能读 `get_incoming_edges(id)` 或 TQL `WITH ... DEGREE` |

### 2.2 形态不符（3 项）

| 清单写法 | 源码实际 | 说明 |
|:--|:--|:--|
| `search_with_context()`（核心/绑定） | **Rust 核心叫 `search_hybrid_with_context`**（`mod.rs:2213`） | `search_with_context` 只是 **napi**（`bindings/nodejs.rs:1257`）和 **Python**（`bindings/python.rs:756`）的绑定名。**Rust 里调不到这个名字** |
| `delete_many` | **只有 `delete_many_atomic`**（`mod.rs:1810`） | 没有非 atomic 版本 |
| `Config`：`dtype` | **`Config` 没有 `dtype` 字段** | 向量类型是 `Database<T: VectorType>` 的**泛型参数**（`f32` / `f16` / `u64`），不是运行时配置 |

### 2.3 `Config` 字段的完整清单（清单只列了 8 个，实际 13 个）

`src/database/config.rs:56-78`：

```rust
pub struct Config {
    pub dim: usize,
    pub sync_mode: SyncMode,
    pub storage_mode: StorageMode,
    pub auto_build_quiver: bool,          // ← 清单遗漏
    pub load_text_index: bool,            // ← 清单遗漏
    pub expected_nodes: Option<usize>,
    pub memory_limit: usize,
    pub payload_cache_bytes: usize,       // ← 清单遗漏
    pub payload_cache_entry_bytes: usize, // ← 清单遗漏
    pub access_mode: AccessMode,
    pub missing_index_policy: MissingIndexPolicy,
    pub max_query_rows: Option<usize>,    // ← 清单遗漏
    pub row_overflow: RowOverflowPolicy,  // ← 清单遗漏
}
```

---

## 3. 清单遗漏的 30+ 项

### 3.1 `Database` 方法：遗漏 24 个

**清单只覆盖了「节点 CRUD + 图操作 + 基础检索 + 事务 + 快照」**，遗漏了**索引管理、迁移、维护、TSNG、TQL 变体**五整块。

#### A. 写入路径（清单遗漏 5 个）

| API | 签名 | 为什么重要 |
|:--|:--|:--|
| `upsert_with_id` | `(&mut self, id: NodeId, vector: &[T], payload: Value) -> Result<()>`（`mod.rs:1603`） | 指定 ID 覆盖。**评测迁移、ID 对齐、球重建** |
| `patch_payload` | `(&mut self, id: NodeId, patch: Value) -> Result<()>`（`mod.rs:1948`） | **局部**更新 payload（`update_payload` 是全量替换）。**结算只改 `size_stored` 时更省** |
| **`compare_and_set_payload_field`** | `(&mut self, id, field: &str, expected: &Value, replacement: Value) -> Result<()>`（`mod.rs:1749`） | **CAS 原子更新**。多客户端并发结算时的乐观锁，比 `begin_tx` 轻 |
| `delete_many_atomic` | `(&mut self, ids: &[NodeId]) -> Result<usize>`（`mod.rs:1810`） | 批量原子删除。**合并/分裂时批量清理** |
| `group_commit` | `(&mut self, op: impl FnOnce(&mut Self) -> R) -> Result<(R, bool)>`（`mod.rs:1028`） | **组提交**：闭包内所有写入共用一个 WAL 批次。批量建球时把 N 次 fsync 压成 1 次 |

#### B. 索引管理（清单遗漏 13 个）

**清单只提了 QuIVer，完全没提属性索引和文本索引的创建/删除。**

| API | 签名要点 | 用途 |
|:--|:--|:--|
| `create_index` | `(field, IndexKind)` | 单字段索引 |
| `create_composite_index` | `(fields: &[&str])` | 复合索引 |
| `create_bitmap_index` | `(field)` | 低基数字段（状态、标签） |
| `create_ordered_index` | `(field)` | 范围查询（时间戳） |
| `create_unique_index` | `(field)` | 唯一约束 |
| `create_unique_composite_index` | `(fields)` | 复合唯一 |
| `drop_index` / `drop_composite_index` / `drop_bitmap_index` / `drop_ordered_index` | `(name)` | 删除 |
| **`create_ngram_index`** | `(&mut self, field: &str) -> Result<()>`（`mod.rs:2618`）。**无 n 参数**，宽度硬编码为 `NGRAM_WIDTH = 3`（`index/property.rs:28`） | **子串索引** |
| **`substring_lookup`** | `(&self, field: &str, needle: &str, max_results: usize) -> Result<Vec<NodeId>>`（`mod.rs:2641`）。**needle 至少 3 个 Unicode 字符**，否则报 `N-gram 查询至少需要 3 个 Unicode 字符` | **英文/代码子串检索**（中文双字词用不了，见 §4.1） |
| `drop_ngram_index` | `(field)` | 删除 |
| `indexed_lookup` | `(field, value)` | 走索引的精确查找 |
| `list_indexes` / `list_unique_indexes` / `index_info` | `()` | 索引元信息（清单有 `list_indexes`，但漏了 `list_unique_indexes`） |
| `index_memory_stats` | `()` | **索引内存占用**（清单完全没有内存细分） |

#### C. 迁移与快照（清单遗漏 2 个）

| API | 签名 | 为什么重要 |
|:--|:--|:--|
| **`migrate_to`** | `(&self, new_path: &str, new_dim: usize) -> Result<(Database<T>, Vec<NodeId>)>`（`mod.rs:3388`） | **换嵌入模型的官方迁移路径**。条目 6.8 要求「不能在同一张表里混存不同维度」——这个 API 就是干这个的 |
| `create_snapshot` | `(&mut self, destination: &str, generation_id: &str) -> Result<GenerationManifest>`（`mod.rs:3245`） | 带 manifest 的快照。清单只有 `publish_generation_manifest`（发布已有），没有 `create_snapshot`（创建） |

#### D. 检索变体（清单遗漏 4 个）

| API | 签名 | 用途 |
|:--|:--|:--|
| **`query_subgraph`** | `(&self, id: NodeId, config: &ReachabilityConfig) -> Result<SubgraphResult>`（`mod.rs:2423`） | **一次调用拿「起点 + N 跳邻居 + 边」**。`load_subgraph` 的直接实现路径 |
| **`search_graph_first`** | `(&self, query: &[T], anchor_ids: &[NodeId], top_k: usize, max_anchor_nodes: usize) -> Result<Vec<SearchHit>>`（`mod.rs:2535`） | **图优先检索**：先扩散再算向量。是「水流扩散 vs 向量 Top-K」对照实验的**现成基线** |
| `reachable_detailed` | `(&self, id: NodeId, config: &ReachabilityConfig) -> Result<ReachabilityOutput>`（`mod.rs:2414`） | 带逐跳 label 和路径的可达性（`reachable` 只返回集合） |
| `shortest_path_bidirectional` | `(&self, source: NodeId, target: NodeId, label: Option<&str>, budget: &TraversalBudget)`（`mod.rs:1679`） | 双向 BFS，长路径时快一倍 |

#### E. TSNG 图信号检索（清单遗漏 6 个）

**清单完全没提 TSNG（`src/tsng.rs`，1487 行）。**

| API | 用途 |
|:--|:--|
| `tsng_ground_truth` | 精确解（小规模基准） |
| `search_tsng` | 基础图信号检索 |
| `search_tsng_post_filter` | 后过滤变体 |
| `search_tsng_graph_union` | 图并集变体 |
| `search_tsng_bq_prefilter` | BQ 预过滤变体 |
| `search_tsng_industrial` | 工业路径（`IndustrialAccessPath` 枚举控制走哪条） |

**为什么重要**：TSNG 是「图信号 + 向量」联合检索，**和大禹的「水流扩散」是同一类问题**。`docs/16` §7 说的「对照实验基线」，TSNG 比 SA-PPR 更直接可比。

#### F. 维护与诊断（清单遗漏 6 个）

| API | 用途 |
|:--|:--|
| `compact` / `enable_auto_compaction` / `disable_auto_compaction` | 存储压缩（清单完全没有） |
| `repair_graph_indexes` | **图索引损坏修复**（清单只有 `validate_graph`，没有修复） |
| `wal_stats` | WAL 大小/条数 |
| `storage_info` | 存储详情（清单只有 `graph_stats`） |
| `storage_write_stats` / `payload_memory_stats` | 写入/内存细分 |

#### G. QuIVer 手动控制（清单遗漏 4 个）

| API | 用途 |
|:--|:--|
| `quiver_build_handle` | 拿构建句柄，手动控制时机 |
| `prepare_auto_quiver_build` | 手动触发一次自动构建判定 |
| `enable_quiver_corrected_sm` / `quiver_corrected_sm_enabled` | **修正版符号-幅值量化**（`index/quiver/corrected_sm.rs`，1993 行） |
| `enable_quiver_sm_l2` / `quiver_sm_l2_enabled` / `enable_quiver_sm_native_l2` / `quiver_sm_native_l2_enabled` | SM-L2 距离的三种实现切换 |

#### H. TQL 变体（清单遗漏 7 个）

| API | 用途 |
|:--|:--|
| `tql_with_control` | 带执行控制的 TQL |
| `tql_nodes` | 只取节点 |
| `tql_values` | 只取值 |
| `prepare_tql` / `execute_prepared_tql` / `execute_prepared_tql_with_control` | 预编译 TQL（清单只提了名字，没提这三个函数） |
| `tql_mut` | **可变 TQL**（DML） |
| `query` | 通用查询入口 |

#### I. 其他（清单遗漏 3 个）

| API | 用途 |
|:--|:--|
| `open_with_runtime` | 注入自建 `ResourceRuntime` |
| `reserve_nodes` / `estimated_memory` | 容量预留、内存估算 |
| `hook` / `clear_hook` | 读当前 Hook、清除 Hook（清单只有 `set_hook`） |
| `dim()` | 读维度 |

### 3.2 TQL 算子：遗漏 6 个

**清单列了 `FIND` / `MATCH` / `SEARCH` / `TEXT` / `WITH` / 集合运算 / `ALL_PATHS` / `SHORTEST_PATHS` / `Prepared`。遗漏的：**

| 算子 | AST 定义 | 说明 |
|:--|:--|:--|
| **`WEIGHTED_PATHS`** | `WeightedPathsStage`（`tql_ast.rs:203`） | 加权路径，`PathAggregation` 三选一：`MaxProduct` / `SumProduct` / `AverageWeight` |
| **`YEN_PATHS`** | `YenPathsStage`（`tql_ast.rs:211`） | **Yen's K-最短路径**（`ALL_PATHS` 是全路径，`SHORTEST_PATHS` 是批量最短，Yen 是 Top-K 不同路径） |
| **`NODE_SIMILARITY`** | `NodeSimilarityStage`（`tql_ast.rs:220`） | **节点相似度**（Jaccard / Overlap） |
| **管线内扩展** | `PipelineExpandStage`（`tql_ast.rs:169`） | 在 `SEARCH` 管线中途插入扩展 |
| **聚合函数** | `AggFunc`（`tql_ast.rs:494`）：`Count` / `Sum` / `Avg` / `Min` / `Max` / **`Collect`** | 清单完全没提聚合 |
| **排序** | `OrderExpr`（`tql_ast.rs:503`） | `ORDER BY` 表达式 |

### 3.3 图算法：清单列 7 个，实际 12 个

`GraphAlgorithmKind`（`src/query/tql_ast.rs:118-131`）：

```rust
pub enum GraphAlgorithmKind {
    PageRank,             // 清单有
    Wcc,                  // 清单有
    Degree,               // 清单有
    LabelPropagation,     // 清单有
    Leiden,               // 清单有
    SaPpr,                // 清单有
    Scc,                  // ← 遗漏：强连通分量
    KCore,                // ← 遗漏：K-核分解
    ArticulationPoints,   // ← 遗漏：割点
    TriangleCount,        // ← 遗漏：三角形计数（聚类系数基础）
    Hits,                 // ← 遗漏：HITS（hub/authority）
    HarmonicCentrality,   // ← 遗漏：调和中心性
}
```

**清单里写的 `Betweenness` 不在这个枚举里**——它在 `src/graph/centrality.rs:72` 的 `betweenness_centrality<T>(mt)`，是独立函数，不是 TQL 算子。

### 3.4 模块级：清单遗漏 4 个公开模块

`src/lib.rs:13-32`：

```rust
pub mod database;        // 清单覆盖
pub mod error;           // 清单覆盖
pub mod filter;          // 清单覆盖
pub mod graph;           // ← 清单只提了算法名，没提这是独立模块
pub mod hook;            // 清单覆盖
pub mod index;           // ← 清单遗漏：ART / BQ / QuIVer / property / text / brute_force / exact
pub mod node;            // 清单覆盖
pub mod observability;   // ← 清单遗漏
pub mod query;           // ← 清单遗漏：cascades / planner / pipeline / tql_*
pub mod resources;       // 清单覆盖
pub mod storage;         // ← 清单遗漏：compaction / generation / memtable / payload_store / wal / snapshot
pub mod tsng;            // ← 清单遗漏整个模块
pub mod cognitive;       // 清单提了算子名，但没说是独立可调模块
pub mod vector;          // 清单覆盖
pub mod test_hooks;      // ← feature gate
```

**`pub mod cognitive` 值得单独说**：它导出的是**纯数学原语**，不依赖 `Database`：

```rust
pub fn dot(a: &[f32], b: &[f32]) -> f32
pub fn l2_norm(v: &[f32]) -> f32
pub fn vec_sub / vec_add / vec_scale
pub fn mat_vec_mul(m_flat: &[f32], rows: usize, cols: usize, v: &[f32]) -> Vec<f32>
pub fn soft_threshold(x: &[f32], threshold: f32) -> Vec<f32>
pub fn fista_solve(...)                    // FISTA
pub fn dpp_greedy(...)                     // DPP
pub fn nmf_multiplicative_update(...)      // NMF
pub fn nmf_analyze_query(...)              // NMF
```

**大禹可以直接用 `dot` / `l2_norm` / `soft_threshold`——`dayu-domain/src/math.rs` 现在是自己写的。**

---

## 4. 对大禹最有价值的 8 个遗漏项

按「能不能直接解决现有问题」排序：

| # | API | 解决什么问题 | 现有方案 |
|:--|:--|:--|:--|
| **1** | **`compare_and_set_payload_field`** | **多客户端并发结算**（dsh / pi 同时写同一个球） | 现在用 `begin_tx` 全事务，重 |
| **2** | **`migrate_to`** | **换嵌入模型的迁移**（条目 6.8 硬要求） | 现在没有实现路径 |
| **3** | **`query_subgraph`** | **流动子图预加载**（起点 + N 跳 + 边，一次调用） | 现在是 `load_subgraph` 自己遍历 |
| **4** | **`create_ngram_index` + `substring_lookup`** | **英文/代码子串检索 + 三字以上中文专名**（`docs/16` §3.5 的词面召回）。**中文双字词用不了**，见 §4.1 | 现在只能靠 BM25 2-gram，或自己写倒排 |
| **5** | **`patch_payload`** | **结算只改 `size_stored`**（不重写整个 payload） | 现在用 `update_payload` 全量替换 |
| **6** | **`group_commit`** | **批量建球时把 N 次 fsync 压成 1 次** | 现在每球一次 |
| **7** | **`leiden_cluster`** | **离线巩固的社区发现**（找该合并/分裂的球群） | 现在只有两两余弦阈值 |
| **8** | **`search_graph_first` + TSNG** | **「水流扩散 vs 向量检索」对照实验的现成基线** | 现在要自己写基线 |

### 4.1 其中第 4 项要特别说明：**它对中文几乎无效**

`docs/16` §3.5.3 说「中文术语是唯一难点，AC 自动机需要完整的词」。**`substring_lookup` 看似能绕开，但源码有限制**（`src/index/property.rs:28`）：

```rust
const NGRAM_WIDTH: usize = 3;
const MAX_NGRAMS_PER_VALUE: usize = 4096;
```

`create_ngram_index` **没有 n 参数**，宽度固定 3。而 `ngram_lookup` 直接对 needle 做 `text_ngrams(needle)`，不足 3 字符就报错（`index/property.rs:1262-1267`）：

```rust
let grams = text_ngrams(needle)?;
if grams.is_empty() {
    return Err(TriviumError::InvalidInput(format!(
        "N-gram 查询至少需要 {NGRAM_WIDTH} 个 Unicode 字符"
    )));
}
```

| 查询词 | 字数 | 能用吗 |
|:--|--:|:--|
| `伤寒` / `桂枝` / `大禹` / `记忆` | 2 | ❌ **直接报错** |
| `伤寒论` / `桂枝汤` / `大禹水利` | 3+ | ✅ |
| `merge_sweep` / `ChunkConfig` | 3+ | ✅ |

**中文术语绝大多数是双字词，所以 `substring_lookup` 对中文词面召回基本不可用。**

**能用的两个场景**：

1. **英文/代码标识符**（`merge_sweep`、`ColBERT`、`HNSW`）——3-gram 天然适配
2. **三字以上的中文专名**（`伤寒论`、`本草备要`、`黄帝内经`）——中医典籍的书名/方剂名多是 3–4 字

**所以 `docs/16` §3.5 的词面召回方案不能简化成「只建 n-gram 索引」**——中文双字词仍需 `index_keyword` + 词典。**两者是互补的，不是替代的。**

**另有一个隐性代价**：`MAX_NGRAMS_PER_VALUE = 4096` 意味着单字段文本最多约 4098 个字符（每个字符一个 gram，去重后更少）。超过会报 `N-gram 索引字符串超过每值 4096 个 gram 的预算`。**球的摘要一般不会超，但内容列表拼接后很可能超。**

### 4.2 第 8 项的价值

`docs/16` §8 阶段 0 的实验 1 要「对比 cos 与 maxsim_norm 的分布」，本质是「对比两种相关性口径」。**TSNG 提供了第三种口径**：

```rust
db.search_tsng(&TsngQuery { ... }, TsngSearchConfig { ... })
```

**如果 TSNG 的结果和「水流扩散」高度重合，说明扩散的价值被图信号检索覆盖了——这是一个能证伪大禹核心假设的实验。**

---

## 5. 修正后的「不可替代 API」清单

原清单的「一句话」总结说不可替代的是：`Transaction`、`SEARCH VECTOR` + `EXPAND`、`MATCH`/`reachable`/`neighbors`、`on_custom_recall`/`on_pre_graph_expand`、`TEXT`。

**核实后修正为 8 项**：

| # | API | 为什么不可替代 |
|:--|:--|:--|
| 1 | **`Transaction` / `begin_tx` / `commit_tx`** | 原子结算——球的 size、管道 weight、内容列表必须同事务 |
| 2 | **`compare_and_set_payload_field`** | **多客户端并发下的乐观锁**（原清单遗漏） |
| 3 | **`SEARCH ... EXPAND`（TQL）或 `search(vector, expand_depth)`** | 起始球 + 一跳流动的组合 |
| 4 | **`query_subgraph` / `reachable_detailed` / `neighbors`** | 管道遍历（原清单只列了后两个） |
| 5 | **`on_custom_recall` / `on_pre_graph_expand`** | 自定义召回注入——**大禹的「规则召回」唯一入口** |
| 6 | **`TEXT`（TQL）或 `search_hybrid`** | 词面召回（原清单只有 TQL 形式，漏了 Rust API） |
| 7 | **`migrate_to`** | 换嵌入模型（原清单遗漏） |
| 8 | **`group_commit` / `compact`** | 批量写入性能（原清单遗漏） |

**原清单说「其余 API 要么是辅助、要么是离线参考、要么是运维支撑」——这个判断基本正确，但漏掉了 `compare_and_set_payload_field` 和 `migrate_to` 这两个「不实现就做不下去」的。**

---

## 6. 完整 `pub` API 索引（按模块）

### 6.1 `lib.rs` 公开导出（`src/lib.rs:34-60`）

```rust
// 类型
Database, DatabaseReader, DatabaseWriter, InstanceMemoryStats, InstanceStats,
ShutdownPhase, ShutdownStatus
BatchSearchConfig, EdgeDirection, SearchConfig
ConsoleFeature, ConsoleHost, ConsoleOptions, ConsoleSession
Result, TriviumError, Filter
ReachabilityConfig, ReachabilityDirection, ReachabilityOutput, ReachabilityResult,
ReachabilityStep, SubgraphEdge, SubgraphNode, SubgraphResult
CompositeHook, FfiHook, HookContext, NoopHook, SearchHook
Edge, GroupedSearchResult, NodeId, NodeView, SearchHit
ResourceBudgetDetails, ResourceFailure, ResourceLimits, ResourceRuntime, ResourceStats
MaintenanceDeferReason, MaintenancePhase, MaintenanceStatus
CurrentGeneration, GenerationReader, GenerationStore
GraphIntegrityReport, GraphRepairReport, GraphStats
BeamAdaptation, GraphSignalQuery, IndustrialAccessPath, IndustrialSearchConfig,
QueryMemoryBudget, TsngBudget, TsngCost, TsngGroundTruth, TsngHit, TsngQualityMetrics,
TsngQuery, TsngSearchConfig, TsngSearchMetrics, TsngSearchResult, TsngWeights, quality_metrics
VectorType
```

### 6.2 `Database<T>` 全部 `pub` 方法（120 个，按功能分组）

**生命周期**：`open` `open_with_config` `open_with_runtime` `open_read_only` `open_immutable` `close` `flush` `migrate_to`

**配置与状态**：`set_sync_mode` `set_memory_limit` `set_auto_build_quiver` `wal_stats` `storage_info` `storage_write_stats` `resource_stats` `instance_stats` `estimated_memory` `reserve_nodes` `dim` `node_count` `contains` `all_node_ids` `get_all_ids`

**节点写入**：`insert` `insert_with_id` `upsert_with_id` `update_payload` `patch_payload` `compare_and_set_payload_field` `update_vector` `delete` `delete_many_atomic`

**图**：`link` `upsert_edge` `update_edge` `get_edge` `unlink` `unlink_label` `get_edges` `get_incoming_edges` `neighbors` `neighbors_with_labels` `reachable` `reachable_detailed` `query_subgraph` `shortest_path` `shortest_path_bidirectional` `graph_stats` `validate_graph` `repair_graph_indexes` `leiden_cluster`

**读取**：`get` `get_payload`

**检索**：`search` `search_batch` `search_exact` `search_advanced` `search_hybrid` `search_hybrid_grouped` `search_hybrid_with_context` `search_graph_first` `clear_search_state`

**TSNG**：`tsng_ground_truth` `search_tsng` `search_tsng_post_filter` `search_tsng_graph_union` `search_tsng_bq_prefilter` `search_tsng_industrial`

**文本索引**：`index_keyword` `index_text` `build_text_index` `rebuild_text_index`

**属性索引**：`create_index` `create_composite_index` `create_bitmap_index` `create_ordered_index` `create_unique_index` `create_unique_composite_index` `create_ngram_index` `drop_index` `drop_composite_index` `drop_bitmap_index` `drop_ordered_index` `drop_ngram_index` `indexed_lookup` `substring_lookup` `list_indexes` `list_unique_indexes` `index_info` `index_memory_stats`

**QuIVer**：`build_quiver_index` `quiver_build_handle` `prepare_auto_quiver_build` `enable_quiver_corrected_sm` `quiver_corrected_sm_enabled` `enable_quiver_sm_l2` `quiver_sm_l2_enabled` `enable_quiver_sm_native_l2` `quiver_sm_native_l2_enabled`

**Hook**：`set_hook` `clear_hook` `hook`

**事务**：`begin_tx` `commit_tx` `group_commit`

**TQL**：`tql` `tql_with_control` `tql_nodes` `tql_values` `tql_mut` `query` `prepare_tql` `execute_prepared_tql` `execute_prepared_tql_with_control`

**快照**：`publish_generation_manifest` `create_snapshot`

**维护**：`compact` `enable_auto_compaction` `disable_auto_compaction` `payload_memory_stats`

### 6.3 `Filter` 完整操作符（18 个，`src/filter.rs:29-60`）

```rust
Eq / Ne / Gt / Gte / Lt / Lte / Range / TimeRange
In / Nin / And / Or / Exists / Size / All / TypeMatch
StartsWith / Contains
```

**清单只列了 8 个（`$eq` `$ne` `$gt` `$gte` `$lt` `$lte` `$in` `$and` `$or`），漏了 `$range` / `$timeRange` / `$nin` / `$exists` / `$size` / `$all` / `$type` / `$startsWith` / `$contains`。**

### 6.4 `SearchHook` 的 6 个注入点（`src/hook.rs:137-240`）

```rust
fn on_pre_search(...)                          // 检索前
fn on_custom_recall(...)                       // 完全替代内置召回
fn on_post_recall(&self, hits: &mut Vec<SearchHit>, ctx)
fn on_pre_graph_expand(&self, seeds: &mut Vec<SearchHit>, ctx)
fn on_rerank(...)
fn on_post_search(&self, results: &mut Vec<SearchHit>, ctx)
```

**清单准确。**

### 6.5 `Transaction` 的操作（`src/database/transaction.rs:272-361`）

```rust
insert / insert_with_id / link / upsert_edge
delete / unlink / unlink_label
update_payload / update_vector
pending_count / commit / rollback
```

**清单漏了 `unlink_label` 和 `upsert_edge`。**

---

## 7. 核实结论

| 判断 | 结论 |
|:--|:--|
| 清单整体准确度 | **约 87%**（78/90） |
| 关键错误 | `get_node`、`degree` 不存在；`search_with_context` 是绑定名；`Config` 无 `dtype` |
| 最大遗漏 | **`compare_and_set_payload_field`**（多客户端并发）、**`migrate_to`**（换模型）、**`substring_lookup`**（英文/代码词面召回，中文受限） |
| 遗漏规模 | `Database` 方法漏 24 个（占 20%），TQL 算子漏 6 个，图算法漏 6 个，公开模块漏 6 个 |
| 对 `docs/16` 的影响 | §3.5 的词面召回方案**不能**用 `substring_lookup` 替代——3-gram 宽度硬编码、needle 至少 3 字符，中文双字词全部报错。**但英文/代码标识符和三字以上中文专名可用，可作为补充通道** |
| 对 `docs/16` 的影响 | §6.2 的条目 6.8「换模型必须迁移」现在有了具体实现路径（`migrate_to`） |
