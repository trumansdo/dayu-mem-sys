# 场景测试：进度记录

> 本文件随实施同步更新。每完成一步，改一次状态。

## 背景

dayu 现有测试都是「一次性灌数据 → 立刻查」，测不出**时间跨度**下的衰减与归档。

真实使用是「今天聊 → 一周后问」，而且 agent 场景里信息主体是**工具调用结果**（pi-session 实测：`toolResult` 12911 条 ≈ `user` 882 条的 14.6 倍）。

## 目标

用同一份数据，在 5 个时间跨度（7 天 / 30 天 / 365 天 / 2 年 / 3 年）上展开，配合 mock 时钟推进，测「同一配置在不同跨度下的记忆准确 + 联想」。

再叠加「多配置 × 同一场景」，一次运行横向对比。

## 三层概念

```
源 source          locomo / longmem / pi-session
  ↓ 预处理（scenario-gen.cjs）
场景 scenario      源 + 时间跨度 + 间隔分布  →  一个 JSON
  ↓ 执行（scenario-run.cjs）
运行 run           场景 + 配置(profile)  →  一个 TriviumDB 库
```

**场景定义时间，profile 定义配置，两者正交。**

## 决策记录

| 编号 | 决策 | 理由 | 时间 |
|:--|:--|:--|:--|
| D1 | `thinking` **不归档** | 是推理过程不是事实；13212 条会显著膨胀库 | 11-28 |
| D2 | `tool_result` 超过 **8 KB 截断**，记 `truncated: true` | 平均 5 KB，最大可能几百 KB；8 KB 是 bge-m3 单块上限（512 token ≈ 1024 汉字）的 8 倍，切分仍会切开，但至少不会让单条吃掉整个预算 | 11-28 |
| D3 | 先做 **pi-session** | 最复杂（有工具调用），另两个源的 schema 是它的子集 | 11-28 |
| D4 | 归档模式三选：`pair` / `full` / `result-only` | `pair` 是基线（等价现有测法），`full` 是真实 agent 场景，`result-only` 是极端对照 | 11-28 |
| D5 | 间隔用 **lognormal 缩放**，不是均匀 | 均匀铺开会让「连续对话」特征消失；lognormal 保留「多数短间隔 + 少数长静默」 | 11-28 |
| D6 | 时间跨度 **五档**：7 / 30 / 365 / 730 / 1095 天 | 前两档看基础召回，中间看衰减开始，后两档逼出归档 + 唤醒 | 11-28 |
| D7 | 执行层用 **Rust 子命令**，不用 JS | `MockClock` 只能通过 `DayuCore::with_clock()` 注入，`.node` 的 `init(toml)` 没有时钟入口 | 11-28 |
| D8 | 生成层用 **JS** | 预处理不碰内核，只读写 JSON；67 MB / 29372 行的流式解析用 JS 省事 | 11-28 |

## 实施步骤

| # | 步骤 | 文件 | 状态 |
|:--|:--|:--|:--|
| 1 | 场景 JSON 生成器 | `test/code/scenario/scenario-gen.cjs` | ✅ |
| 2 | 场景执行子命令 | `crates/dayu-cli/src/scenario.rs` + `main.rs` | ✅ |
| 3 | 查询点生成 | `test/code/scenario/scenario-queries.cjs` | ✅ |
| 4 | 多配置矩阵 | `test/code/scenario/scenario-matrix.cjs` | ✅ |
| 5 | 场景配置文件 | `test/data/scenarios/*.json` | ✅ 五档全量 + 四档精简 |
| 6 | 端到端跑通 | — | ✅ |
| 7 | 结果记录 | `test/runs/RESULTS.md` | ✅ |

### 步骤 1 结果（11-28 01:10）

```
pi-1w.json   7 天    883 turn  12944 tool_call  10.15 MB 结果  29 MB
pi-1m.json   30 天   同上
pi-1y.json   365 天  同上
pi-2y.json   730 天  同上
pi-3y.json   1095 天 同上
```

抽样验证（200 turn / 7 天）：
- 间隔分布：min 11s / p50 9.2min / p90 76min / max 48.8h
- 截断 41/2797（8 KB 阈值生效）
- 时间起点固定 `2024-01-01T00:00:00Z`，五档可横向对比

## 架构要点

### 为什么执行层必须是 Rust

```rust
// crates/dayu-core/src/lib.rs:490
pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self
```

`MockClock` 实现了 `Clock` trait，`set(t)` 直接改内部时间。`Core::now()` 所有下游（`size_effective` / `archive_sweep` / `last_watered`）都读它。

`.node` 暴露的 `init(toml)` 没有时钟参数，`recall(q, water)` 也没有 `now`。**所以 JS 侧做不到时间推进**。

### 为什么生成层可以是 JS

生成器只做「读 jsonl → 算间隔 → 写 json」，不碰内核。而且 pi-session 是 67 MB / 29372 行，JS 的 `readline` 流式处理比 Rust 写一遍解析器省事。

### 三层职责

```
scenario-gen.cjs    源 → 场景 JSON（含 elapsed_ms）
dayu-cli scenario   场景 JSON + toml → result.json
scenario-matrix.cjs 多 toml → 横向对比
```

## 进度日志

- **11-28 01:00** 建立本文件，确定 6 条决策，开始步骤 1。
- **11-28 01:20** 盘点发现 `MockClock` 无法从 JS 注入（`.node` 的 `init` 无时钟参数），新增 D7/D8，执行层改为 Rust 子命令。开始步骤 1。
- **11-28 01:35** 步骤 1 完成，五档场景生成（每档 29 MB / 883 turn / 12944 tool_call）。抽样验证间隔分布与截断均符合预期。
- **11-28 01:50** 步骤 2 代码写完（`scenario.rs` 290 行 + `main.rs` 子命令），`cargo check` 编译中。
- **11-28 02:05** 编译通过（4 个错误：trait 未导入 / `new_multi_thread` 缺 feature / `ArchiveReport` 字段名 / `Content` 不是 String）。
- **11-28 02:15** 首次跑：配置加载失败（cygwin `/tmp` 路径 Rust 不认）+ 默认 feature 是 onnx。改用仓库内 `test/data/scenarios/scenario.toml` + `--no-default-features --features http`。
- **11-28 02:20** 跑通，但 3 分钟只走 100 turn——12944 条 tool_call 逐条 embed 太慢。停下优化：批量 embed（32/批）+ 跳过 < 200 字节的结果。
- **11-28 02:35** 优化完成，`RUST_LOG=warn` 跑 pi-1w，44 查询点。

## 实测记录

完整数据与结论见 `test/runs/RESULTS.md`。摘要：

| 场景 | 跨度 | turn | 归档 | 错误 | 查询 | 命中率 |
|:--|--:|--:|--:|--:|--:|--:|
| pi-1m-s | 30 天 | 250 | 2577 | 0 | 24 | **83.3%** |
| pi-1y-s | 365 天 | 250 | 2576 | 1 | 24 | **83.3%** |
| pi-2y-s | 730 天 | 250 | 2576 | 1 | 24 | **83.3%** |
| pi-3y-s | 1095 天 | 250 | 2576 | 1 | 24 | **83.3%** |
| pi-1w-full | 7 天 | 883 | 7437 | 1828 | 85 | **34.1%** |

### 关键发现

1. **归档不损害召回**：pi-3y-s 归档了 1475 个球，命中率与未归档的 30 天档一致。
2. **衰减在 3 年内不够**：四档跨度命中率、耗时无显著差异。
3. **球库规模影响召回（正相关）**：883-turn 早段（球库 < 2000）命中 2/27，晚段（> 2000）命中 27/58。
   原因是管道密度——球少时无路可联想。
4. **归档阈值需 > 30 天**：`inactive_days = 30` 是严格大于，30 天整不触发。
5. **长跑被 LM Studio 拖垮**：883-turn 错误率 19.7%，250-turn 零错误。规模控制在 250 turn 内。
6. **查询点必须与 expect 语义相关**：第一版用 user 原文做 query、路径做 expect，39 个全 miss。
