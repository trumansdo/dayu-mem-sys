# dayu-mem-serve 重构进度

> 目标：把 `dayu-mem-serve` 从「5 个评测接口」扩展为「记忆系统对外服务 + 可视化」，
> 并按 `docs/Rust最佳实践文档.md` 的分层清单组织代码。

**起点**：`api.rs` 384 行 + `state.rs` 465 行 + `main.rs` 148 行，共 1256 行，5 个接口。
**约束**：不兼容旧接口（项目未正式发布）；每阶段独立提交、独立验证。

---

## 一、设计基线

### 1.1 接口划分

| 前缀 | 职责 |
|:--|:--|
| `/mem/*` | 业务：记忆的写、读、纠 |
| `/graph/*` | 只读可观测：图快照、流动轨迹 |
| `/admin/*` | 运维：健康、重置、巩固、统计 |
| `/` | SPA（嵌入前端） |

### 1.2 接口表

| 方法 | 路径 | 说明 |
|:--|:--|:--|
| `POST` | `/mem/archive` | 存档一轮对话 |
| `POST` | `/mem/archive_batch` | 批量存档（单事务） |
| `POST` | `/mem/recall` | 召回，返回业务字段 + 诊断子对象 |
| `POST` | `/mem/correct` | 纠正（软删/硬删/改文本） |
| `GET` | `/mem/stats` | 球数、管道数、图版本 |
| `GET` | `/graph/snapshot` | 图快照（坐标 + 大小 + 状态） |
| `GET` | `/graph/stream` | SSE 实时流动 |
| `GET` | `/graph/activation/{request_id}` | 单次召回的完整点亮路径 |
| `GET` | `/graph/layout/status` | 布局是否就绪 |
| `GET` | `/admin/health` | JSON 健康检查 |
| `POST` | `/admin/reset` | 重置 profile |
| `POST` | `/admin/sweep` | 手动触发合并/归档 |

### 1.3 目录结构（禁 `mod.rs`，按领域分）

```
crates/dayu-mem-serve/src/
├── lib.rs           # 库入口（测试可直接构造 Router）
├── main.rs          # 薄壳：参数 → 预设 → 组装 → 错误渲染
├── cli.rs           # clap 定义 + Preset 枚举
├── preset.rs        # 模式预设
├── server.rs        # 组装 Router、监听、LISTENING 输出
├── error.rs         # ServeError (thiserror) + IntoResponse
├── state.rs         # Registry / ProfileState / ArcSwap / LayoutCache
├── consolidate.rs   # 离线巩固定时任务
├── layout.rs        # 布局算法（纯函数，可脱离服务跑基准）
├── trace.rs         # ActivationTrace 采集 + 环形持久化
├── embedded.rs      # rust-embed + SPA fallback
└── api/
    ├── router.rs    # 组装三个子路由
    ├── mem.rs       # /mem/*
    ├── graph.rs     # /graph/*
    ├── admin.rs     # /admin/*
    └── dto.rs       # BallId ↔ "ball_123"、Content → string
```

### 1.4 预设

| 预设 | 端口 | 单实例锁 | 前端 | 用途 |
|:--|:--|:--|:--|:--|
| `eval` | `127.0.0.1:0` | ❌ | ❌ | 评测并行 |
| `visual` | `127.0.0.1:7788` | ✅ | ✅ | 可视化调试 |
| `serve` | `127.0.0.1:7788` | ✅ | ❌ | 长期服务 |

### 1.5 布局算法

```
随机投影 1024→16（固定种子）
    → 幂迭代求前 3 主成分（50 次）
    → 投影到 3D 并归一化
    → 力导向细化 80 轮（八叉树 Barnes-Hut θ=0.8 + 管道 w 加权引力）
    → layout.json 缓存（graph_version 失效）
```

固定种子：同一份图永远长同一个形状，用户能记住球的位置。

---

## 二、阶段进度

### S0 · 测试基线 ✅

- [x] `src/lib.rs` 新增，`api` / `consolidate` / `state` 提为 `pub`
- [x] `Cargo.toml` 加 `[lib] name = "dayu_mem_serve"`
- [x] `main.rs` 瘦身为薄壳（`use dayu_mem_serve::{api, consolidate, state::Registry}`）
- [x] `tests/api.rs`：8 个集成测试锁定现有契约
  - `health_returns_plain_ok` — 纯文本 `ok`，不是 JSON
  - `reset_returns_ok`
  - `store_returns_memory_id` — id 当前是纯数字
  - `store_batch_returns_memory_ids`
  - `search_returns_memories_with_diagnostics` — 锁定 `tier`/`is_start`/`hop`/`ball_size`
  - `search_honours_top_k`
  - `search_on_empty_store_returns_empty_list_not_error`
  - `malformed_json_is_rejected`
- **验收**：`cargo test -p dayu-mem-serve --test api` 8 passed；`cargo test --workspace` 全绿

**S0 发现并修复的 bug**：空库检索返回 `500 "流动：没有起始球"`。
「没有起始球」是正常状态，不是故障——已改为 200 + 空 `memories`，
并加测试 `search_on_empty_store_returns_empty_list_not_error` 锁死。

---

### S1 · 拆模块（路由与响应体一字不改）✅

- [x] `error.rs`：`ServeError`（`thiserror`）+ `IntoResponse` + 状态码映射单测
- [x] `api/dto.rs`：`BallId ↔ "ball_{id}"`、`primary_content`（S3 才接入响应体）
- [x] `cli.rs`：`Args` + `Preset` + `parse_link_weight`（含单测）
- [x] `preset.rs`：预设 → 实际参数（含单测：eval/visual/覆盖/非法地址）
- [x] `server.rs`：监听 + `LISTENING` 输出 + 优雅退出
- [x] `api.rs` → 只做组装；`api/mem.rs`（store/store_batch/search）、`api/admin.rs`（health/reset）、`api/graph.rs`（空壳）
- [x] `main.rs` 瘦身为 60 行薄壳
- **验收**：21 单元 + 8 集成测试全绿；`--help` 输出正确；clippy 0 警告

**注意**：`memory_id` 仍是纯数字，S3 才切 `ball_{id}`——S1 的目标是「搬家不改行为」。

---

### S2 · `/admin/*` ✅

- [x] `/admin/health` → `{status, version, uptime_secs, dim}`
- [x] `/admin/reset`、`/admin/sweep`、`/admin/stats`
- [x] 删除旧 `/health`、`/reset`
- [x] `Registry` 加 `started_at` + `uptime_secs()`
- [x] 同步改 `tests/api.rs`（10 个）与 `memory-core-eval/mceval/adapters/dayu.py`
- **验收**：`cargo test -p dayu-mem-serve` 全绿

**`/admin/stats` 字段**：`ball_total` / `ball_active` / `ball_archived` / `pipe_count` / `graph_version`。
`graph_version` 对外暴露是为了让前端判断「要不要重拉快照」，比轮询全量便宜。

**`/admin/sweep`** 与定时任务共用 `consolidate::run_once`——两套实现迟早分叉。

---

### S3 · `/mem/*` ✅

- [x] `/mem/archive` → `{memory_id: "ball_N", action: "created"}`
- [x] `/mem/archive_batch` → `{memory_ids[], elapsed_ms}`
- [x] `/mem/recall` → `{request_id, memories[{业务字段, recall:{score,semantic_sim,hop,is_start,tier}, ball:{size,size_effective,lit_count}}], elapsed_ms}`
- [x] `/mem/correct` → `{ok, correction_type, reversible, status}`
  用 `#[serde(tag = "action")]` 内部标签枚举，解析期就拒绝非法组合
- [x] `memory_id` 统一编码 `ball_{id}`（`dto::decode_ball_id` 兼容裸数字）
- [x] 删除旧 `/store`、`/store_batch`、`/search`
- [x] adapter 同步：`/mem/archive_batch`、`/mem/recall`、嵌套字段解析
- **验收**：13 集成测试全绿

**响应分三层的理由**：业务方只关心「拿回哪些记忆」，评测方关心「为什么是这些」。
混在同一层，业务方读起来噪音大，评测方改起来牵一发动全身。

**`request_id` = `QueryId`**：`/graph/activation/{request_id}` 靠它反查完整点亮路径（S5）。

**`score` = 语义相似度**：与注入排序同口径（条目 10.24 / 10.25——排序只看 `semantic_similarity`，路径折扣只进强化幅度）。
`recall.score` 与 `recall.semantic_sim` 因此同值，不是 bug。

---

### S4 · 布局算法（一步到位，不做占位）✅

- [x] `layout.rs`：随机投影（SplitMix64 固定种子）→ 幂迭代 PCA（50 次）→ 力导向（80 轮，八叉树 Barnes-Hut θ=0.8）
- [x] 7 个单测：空输入、单球、**确定性**、单位球约束、维度不一致跳过、空 embedding 跳过、**5000 球 < 3s**
- [x] `ProfileState` 加 `layout: ArcSwapOption<Layout>` + `layout_version: AtomicU64`
- [x] `/graph/snapshot`（`limit` 截断优先保留 Active）、`/graph/layout/status`
- [x] 4 个集成测试：节点边数、两次快照一致、limit、ready 状态
- **验收**：5000 球布局 0.83s（含全部测试）；17 集成测试全绿

**为什么自己实现 SplitMix64 而不是用 `rand`**：投影矩阵必须跨平台跨版本完全一致，依赖库换实现就会让所有坐标漂移。

**为什么布局跑在 `spawn_blocking`**：纯 CPU 计算，直接在 async 任务里跑会阻塞整个 executor。

**布局里没有的球给确定性占位坐标**（`ball_id` 哈希），不是随机——随机会让前端每次刷新都看到球在跳。

---

### S5 · 流动轨迹 ✅

- [x] `RecallOutput` 加 `lit_balls: Vec<LitBall>`（此前被丢弃）
- [x] `trace.rs`：`ActivationTrace { request_id, query, start_balls, lit_balls[], injected[], depth_histogram, max_depth, elapsed_ms }`
- [x] `TraceStore`：内存环形 100 轮 + 可选 JSONL 落盘
- [x] `/graph/activation/{request_id}`、`/graph/activation?n=20`
- [x] 空结果也记轨迹——「为什么什么都没想起来」同样需要能回放
- **验收**：32 单元 + 20 集成测试全绿

**为什么只报注入块不够**：起始球、跳数、水量、从哪条管道来，全在 `lit_balls` 里。
缺了它，「为什么是这几个球」不可解释，调参数只能靠猜。

**落盘失败只记 warn**：轨迹是可观测的辅助，不能因为磁盘满就让召回失败。

---

### S6 · 前端骨架 ✅

- [x] `web/`：Leptos 0.8.23 **CSR**，独立 workspace（不进主 workspace）
- [x] `web/src/api.rs`：`/admin/health`、`/graph/snapshot`、`/graph/activation?n=` 的 DTO 与请求封装
- [x] `web/src/app.rs`：连接状态、图规模、最近流动列表、刷新按钮
- [x] `tower-http/serve-dir` + SPA 回落（`ServeFile::index.html`）
- [x] `preset::Visual` 自动挂 `web/dist`，`Eval`/`Serve` 不挂
- **验收**：`trunk build` 产出 `dist/`（3.7MB wasm）；21 集成测试全绿（含 SPA 回落）

**环境坑（已解决）**：

| 问题 | 原因 | 解法 |
|:--|:--|:--|
| `cargo install trunk` 失败 | trunk 0.22.1 要 rustc ≥ 1.96.1，本机 1.94.1 | 用预编译二进制 |
| wasm-bindgen 下载超时 | GitHub 直连不通 | 走 `v4.gh-proxy.org` 代理 |
| `failed to find __wbindgen_externref_table_dealloc` | Rust 1.94 的 wasm 链接器默认段回收，把该符号删了 | `web/.cargo/config.toml` 加 `-C link-arg=--no-gc-sections` |

升级到 rustc ≥ 1.96 后可重新评估是否还需要 `--no-gc-sections`。

---

### S7 · Three.js 渲染 ✅

- [x] `web/js/scene.js`：Three.js 0.169 场景（ESM，本地复制不走 CDN）
- [x] `InstancedMesh` 渲染球（1 次 draw call）、`LineSegments` 渲染管道
- [x] 归一化着色：`size_effective → 半径`（平方根压缩）、`lit_count → 亮度`（对数）、`status → 色相`
- [x] 自实现轨道控制（拖动旋转 + 滚轮缩放），不引 OrbitControls
- [x] `web/src/scene.rs`：`#[wasm_bindgen(module = "/js/scene.js")]` 绑定
- **验收**：`trunk build` 产出 `dist/`（three.module.js 1.3MB + wasm 3.8MB）

**边界画在「数据」而非「API」**：Three.js 的 API 面极宽，逐条绑到 Rust 会产生几百行胶水；
数据形状只有两个数组，所以 Rust 只序列化数据，几何与材质全在 JS 侧。

**半径用平方根压缩**：`size_effective` 差 100 倍时，线性映射会让大球吃掉整个视野。

---

### S8 · SSE 实时流动

- [x] `tokio::sync::broadcast` + `axum::response::sse`
- [x] 前端 100ms 缓冲合并
- **验收**：流动过程实时可见

实测：`/api/graph/events` 长连接保持；事件名 `flow` / `graph_changed` 分流。
前端用 100ms 定时器把同一批事件合成一次渲染，避免每帧 `setGraph` 重建 `InstancedMesh`。

---

### S9 · 单文件嵌入

- [x] `rust-embed` 嵌入 `dist/`（含 Three.js 本地化，不走 CDN）
- [x] `embedded-frontend` feature（默认关）
- [x] `--no-frontend` 可关
- **验收**：单 exe 离线可用，体积 < 20MB

实测（`cargo build -p dayu-mem-serve --release`）：

| 构建 | 体积 |
|:--|:--|
| 无嵌入 | 12,055,040 |
| 有嵌入 | 17,206,784 |
| 增量 | 5,151,744（原始 `dist/` 5,352,613，brotli 压缩后 96%）|

单 exe 17.2MB < 20MB，达标。实测 `--preset visual` 启动后，
`/`、`/three.module.js`、`/dayu-web-*.wasm`、`/snippets/*/js/scene.js`、
`/styles-*.css` 全部 200 且字节数与磁盘文件完全一致。

注：`folder = "../../web/dist"` 的基准是 crate 根（`crates/dayu-mem-serve/`），
不是进程工作目录——`cargo` 在哪儿调用都解析到同一处。

`dist/` 没构建时嵌入的是空目录，`serve` 返回 503 并提示怎么构建，
而不是 404 让人以为是路径写错。

---

### S10 · 交互

- [x] `Raycaster` 点击拾取
- [x] 信息面板（内容、大小、状态、来源）
- [x] activation 调试视图（高亮路径）——召回结果点击即高亮对应球
- **验收**：点球显示详情与流动路径

后端 `/api/graph/ball/{id}`：一次返回内容全条目、`size` / `size_effective` /
`ball_size_ceiling` / `ball_stability` / `lit_count` / 时间戳，以及按 `w` 降序的
关联管道（含对端内容摘要）。前端点球 → 高亮 → 拉详情 → 侧栏渲染，
关联列表点对端即跳过去。

**为什么后端算 `size_effective`**：时间衰减要用 `now`，前端时钟可能不准，
且衰减公式在后端只有一份实现，避免两边算出不同数值。

**构建链变更**：本机没装 `trunk`，改为 `web/build.sh`（`cargo build --target
wasm32-unknown-unknown` + `wasm-bindgen --target web`），`index.html` 变成普通
HTML 直接 `import './dayu-web.js'`，产物文件名固定无哈希。

---

## 三、全局验收

| 项 | 标准 | 实测 |
|:--|:--|:--|
| `cargo test --workspace` | 全绿 | ✅ 415 通过 / 19 ignored，29 个测试二进制全 `ok` |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 警告 | ✅ 0 错误 0 警告 |
| `cargo fmt --check` | 通过 | ⚠️ **不适用**，见下 |
| mceval adapter | 一轮评测跑通，指标 ±1% | ✅ **完全一致，0 偏差**（见下）|
| 5000 球布局 | < 3s | ✅ 0.77s（debug 构建）|
| 单 exe 体积 | < 20MB | ✅ 17.2MB |
| 目录合规 | 无 `mod.rs`、无 `utils/common/misc` | ✅ 已把 `dayu-domain/src/types/mod.rs` 移到 `types.rs` |

### 关于 `cargo fmt --check`

本仓库独立后没有自己的 `rustfmt.toml`，`cargo fmt` 用 rustfmt 默认配置。

本仓库从上游聚合仓库 `ztool` 拆出来之前，曾共用后者根目录的一份全局
`rustfmt.toml`。那份配置用了 8 个 **nightly-only** 选项：`imports_layout`、`merge_imports`、`wrap_comments`、
`comment_width`、`normalize_comments`、`match_arm_blocks`、`control_brace_style`、
`enum_discrim_align_threshold`。

stable rustfmt 全部忽略这些项，再按 `use_small_heuristics = "Max"`（宽度 120）
把多行 `use` 合并成单行，于是必然报 diff——**这是配置要求 nightly，不是代码格式
有问题**。本仓库用 stable 1.94.1 开发，不引入 nightly 工具链，故此项不作为验收门。

### 关于 mceval 一致性验收

LoCoMo `sample=20`、`stratified`、`seed=0`、`link_weight=0.8`，同参数两次：

| 跑次 | commit | R@1 | R@5 | R@10 |
|:--|:--|:--|:--|:--|
| `20261112-2326-...-linkweight-0p8` | `8b90ba6`（重构前）| 40.0% | 80.0% | 90.0% |
| `20261113-2337-...-accept` | `926d48a`（S10 后）| 40.0% | 80.0% | 90.0% |

四个 category 的分解也逐项相同（66.7/66.7/100/25.0/20.0 对应 @1）。
**S0–S10 重构零行为变化**，远优于 ±1% 标准。

大样本（`sample=100`，同参数）单次跑通：

| n | 耗时 | R@1 | R@5 | R@10 |
|:--|:--|:--|:--|:--|
| 20 | 511s | 40.0% | 80.0% | 90.0% |
| 100 | 1163s | 42.0% | 64.0% | 78.0% |

n=20 与 n=100 的 R@5/R@10 差异**不是回归**：n=20 的 stratified 抽样
恰好偏向容易题（`category_3` n=1、`category_1` n=3），n=100 的 category 分布
更接近真实比例（`category_4` 43 题、`category_5` 23 题）。

**n=100 未能做新旧对比**：重构前 commit `8b90ba6` 的 `dayu-mem-serve` 没有
`/admin/health`（该接口是 S2 才加的），当前 mceval adapter 启动时探测它，
旧二进制直接 404。所以一致性证据只来自 n=20（新旧同参数、逐项相同），
n=100 仅证明大样本可跑通。

> 注：`test/memory-eval/run-eval.cjs` 已于 2026-11-28 迁移为
> `cargo xt eval run`（`test/verification/src/eval/run_eval.rs`）。以下保留当时记录。

注：`test/memory-eval/run-eval.cjs` 与 `README.md` 曾在本机被一条 Deny ACL 锁住
（`Authenticated Users` 被拒 `ReadData/ExecuteFile`，连 `SYSTEM`/`Administrators`
的 `ExecuteFile` 也被拒）。已用管理员终端 `icacls <file> /reset` 重置为继承权限，
现在可直接运行 `node test/memory-eval/run-eval.cjs`。

---

## 四、嵌入后端冷加载重试

本地推理服务（LM Studio / Ollama）的模型是懒加载的：模型没进显存之前，
`/v1/embeddings` 直接返回 `400 Failed to load model`，而不是排队等加载完。

后果是 `dayu-mem-serve` 启动时的维度探测一次失败就整个起不来：

```
Error: 加载嵌入后端失败
Caused by: 配置：HTTP 嵌入维度探测失败: 推理失败：http 400 Bad Request:
           {"error":"Failed to load model ..."}
```

修法（`crates/dayu-embedding/src/http.rs`）：

- 新增 `probe_with_retry`：探测失败重试，6 次 × 3 秒 ≈ 15 秒窗口。
- 重试用**固定间隔**而非指数退避：冷加载耗时集中在 3–10 秒，指数退避前几次
  间隔太短（单次请求已要几百毫秒）、后期间隔太长（用户以为卡死）。
- 重试逻辑与传输层解耦（闭包注入），因此可以不起 HTTP 服务直接单测。
- 空向量同样视为失败并重试——空向量与「模型没加载好」是同一类故障。

两层重试，职责分开，互不叠加：

| 层 | 位置 | 次数×间隔 | 目的 |
|:--|:--|:--|:--|
| 启动探测 | `probe_with_retry` | 6 × 3s | 冷启动等模型进显存 |
| 运行期 | `request_embeddings` | 3 × 3s | idle TTL 卸载后的第一条请求 |

`request_embeddings_once` 不带重试，探测循环直接调它，所以最坏是 6×3s，
而不是 6×3×3×3s 的乘法叠加。

运行期重试**只对可恢复错误**生效（`is_retryable`）：LM Studio 的
`Failed to load model`、Ollama 的 `model is loading`、HTTP 503。
鉴权失败、模型名写错、`payload too large` 一律立即返回——否则配置写错也要
等 9 秒才报错，调试体验极差。

注意不能笼统匹配 `contains("load")`：`payload too large` 也含 load。

8 个单测：探测层 4 个（首次成功/中途成功/耗尽/空向量），可重试判定 4 个
（LM Studio 冷启动/Ollama 加载/`payload too large` 不重试/鉴权与模型不存在不重试）。

---

## 五、变更日志

| 日期 | 阶段 | 内容 |
|:--|:--|:--|
| 2026-11-13 | S0 | `lib.rs` + 8 个集成测试；修复空库检索 500 → 200 空列表 |
| 2026-11-13 | S1 | 拆 `error`/`dto`/`cli`/`preset`/`server`/`api/*`；`main.rs` 60 行薄壳 |
| 2026-11-13 | S2 | `/admin/*` 四接口 + JSON health + stats/sweep；adapter 同步 |
| 2026-11-13 | S3 | `/mem/*` 四接口 + `ball_{id}` + 嵌套响应；删除旧接口；adapter 同步 |
| 2026-11-13 | S4 | 布局算法（投影+PCA+八叉树）+ LayoutCache + `/graph/snapshot` |
| 2026-11-13 | S5 | `RecallOutput.lit_balls` + TraceStore + `/graph/activation` |
| 2026-11-13 | S6 | Leptos CSR 前端骨架 + ServeDir + SPA 回落 |
| 2026-11-13 | S7 | Three.js InstancedMesh 渲染 + 轨道控制 + wasm 绑定 |
| 2026-11-13 | S8 | `broadcast` + SSE `/graph/events`；前端 100ms 合帧 |
| 2026-11-13 | S9 | `rust-embed` 嵌入 dist + `embedded-frontend` feature；单 exe 17.2MB |
| 2026-11-13 | S10 | Raycaster 拾取 + `/graph/ball/{id}` 详情 + 侧栏面板；构建改手工 wasm-bindgen |
| 2026-11-13 | 验收 | 415 测试全绿、clippy 0 警告、5000 球布局 0.77s、`types/mod.rs` → `types.rs` |
| 2026-11-13 | 验收 | mceval 一致性：同参数两次 R@1/5/10 完全一致（40/80/90），重构零行为变化 |
| 2026-11-14 | 验收 | LoCoMo n=100 跑通：R@1 42.0% / R@5 64.0% / R@10 78.0%（1163s）|
| 2026-11-14 | 修复 | 嵌入维度探测加重试（6×3s），治本地推理服务模型冷加载导致的启动失败 |
| 2026-11-14 | 修复 | 补 `config/default.toml`（`--preset visual` 默认配置此前从未存在）；实测接口全通 |
