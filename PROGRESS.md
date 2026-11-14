# 大禹水利记忆网络 — 实施进度追踪



> 创建时间：2026-11-05 20:37

> 最后更新：2026-11-11 22:50（条目表全量补齐 + 离线巩固调度）

> 当前阶段：条目表 P0–P7 全部完成；`docs/03` §22 未来路径 5 项已接入，剩 2 项待外部依赖

> 难度：EXTREME

>

> **事实源约定**：本文件状态一律以 `crates/` 代码实测为准；`docs/` 为立项期原始设计说明，**不随实现漂移而修改**；阶段编号以本文件为准。



---



## 📊 总体进度



| 阶段 | 状态 | 完成日期 | 测试数 | 备注 |

|:--|:--|:--|:--|:--|

| 0 项目骨架 | ✅ | 2026-11-05 | — | workspace + 11 crate |

| 1 领域类型与抽象 trait | ✅ | 2026-11-05 | 11 | 4 trait + newtype + testkit |

| 2 内存存储 + 流动引擎 | ✅ | 2026-11-05 | 22 | MemoryStorage + FlowEngine + LossModel（**MemoryStorage 已于 2026-11-08 删除**） |

| 3 结算与注入 | ✅ | 2026-11-05 | (含flow) | SettleEngine + 路径折扣 + 注入渲染 |

| 🔧 管道双重角色修正 | ✅ | 2026-11-06 | — | 七层联动：LossModel trait + 先扣损再判断 |

| 4 配置系统 | ✅ | 2026-11-06 | 12 | TOML + arc-swap + 校验 |

| 5 可观测性骨架 | ✅ | 2026-11-06 | 10 | MetricsRecorder + Mock + 诊断规则 |

| 6 Mock 判别器 | ✅ | 2026-11-06 | 13 | JudgeEngine + MockJudgeBackend |

| 7 Mock 嵌入 | ✅ | 2026-11-06 | 7 | MockEmbeddingBackend + FixedEmbeddingBackend |

| 8 ONNX 嵌入后端 | ✅ | 2026-11-06 | 5 | ort 2.0 API 适配完成，UnsafeCell 内部可变性 |

| 9 ONNX 判别器后端 | ❌ | 2026-11-06 | — | **未通过编译**：`cargo check -p dayu-judge --features onnx` 报 9 error（ort 1.x API 残留 `Session`/`Value`、缺 ndarray/serde_json 依赖、`BackendKind::Onnx` 变体不存在） |

| 10 TriviumDB 存储 | ✅ | 2026-11-06 | 9 | JSON文件过渡方案：CRUD + 事务 + 持久化 |

| 11 napi + dsh | ✅ | 2026-11-06 | 2 | napi 绑定 + dsh 插件(session/event + agent/pre-step) |

| 12 pi-agent | ✅ | 2026-11-06 | — | before_agent_start + turn_end + session_before_compact |

| 13 整合与文档 | ✅ | 2026-11-06 | 13 | DayuCore 统一入口 + 维度校验 |

| 🔧 文件职责拆分 | ✅ | 2026-11-06 | — | 5 文件拆为子模块 |

| 🔧 CI 配置 | ✅ | 2026-11-06 | — | GitHub Actions: fmt + clippy + test + dep-check |

| 🔧 性能基线 | ✅ | 2026-11-06 | — | Criterion benchmarks: flow + settle |

| 🔧 验证标准补全 | ✅ | 2026-11-06 | — | 维度校验 + 热更新 + 指标覆盖 |

| 14 可观测性完整 | ✅ | 2026-11-09 | 12 | tracing span + 12 个决策点埋点 + metrics.jsonl + 诊断规则 |

| 15 规模压测 | ✅ | 2026-11-10 | — | 100/1000/5000 球冒烟（`docs/10`） |

| 16 最终验收 | ✅ | 2026-11-11 | — | 条目表 P0–P7 全绿；见下方「条目表核对」 |

| 🔧 球合并（docs/13） | ✅ | 2026-11-10 | 23 | 写入端兜底 + 离线并查集 + 五层测试 |

| 🔧 球分裂判据配置化 | ✅ | 2026-11-11 | 12 | 条目 63 三条判据全进 `[split]` 段 |

| 🔧 离线巩固定时调度 | ✅ | 2026-11-11 | 7 | `dayu-serve` 内置，默认关闭 |
| 23 可视化前端（GUI） | ✅ | 2026-11-14 | — | Leptos + Three.js + 自写 Bloom；单文件嵌入 exe |
| 24 前端构建自动化 | ✅ | 2026-11-14 | — | `build.rs` mtime 增量判断，`cargo build` 一条命令 |



**当前测试覆盖**（2026-11-11 实跑）：



```

cargo test --workspace --all-features

  可枚举用例 342（--list 计数）

  实际通过   323（19 个 #[ignore]：ONNX 模型 / 崩溃恢复 / 大库规模）

  clippy      0 警告（--workspace --all-targets --all-features）

```



按层分（`test/README.md` 五层）：



| 层 | 数量 | 说明 |

|:--|:--|:--|

| 1 单元 | 214 | 每 crate 的 `#[cfg(test)] mod tests` |

| 2 契约 | 25 | `crates/*/tests/contract.rs`，只用 `pub` API |

| 3 聚合 | 12 | `crates/dayu-core/tests/e2e*`，真 ONNX 模型 |

| 4 冒烟 | 3 脚本 | `test/bin/*.cjs`，26 条断言，失败退出码非 0 |

| 5 基准 | — | 需 LoCoMo / LongMemEval 数据集，未覆盖 |



---



## 📝 执行日志



| 时间 | 操作 | 结果 |

|:--|:--|:--|

| 2026-11-05 20:37 | 读取 docs/ 5 份设计文档 | ✅ |

| 2026-11-05 20:41 | 创建 workspace + 11 crate 骨架 | ✅ |

| 2026-11-05 20:43 | dayu-domain 核心类型 + trait + 错误 | ✅ |

| 2026-11-05 21:00 | 阶段 1-3 实现（存储+流动+结算） | ✅ |

| 2026-11-06 10:00 | 阶段 4 配置系统 | ✅ |

| 2026-11-06 11:00 | 管道双重角色修正（七层联动） | ✅ |

| 2026-11-06 12:00 | 阶段 5-7（可观测+判别+嵌入Mock） | ✅ |

| 2026-11-06 13:00 | 阶段 8-9 ONNX 后端 | ✅（代码） |

| 2026-11-06 14:00 | 阶段 10-13（存储+napi+CLI+整合） | ✅ |

| 2026-11-06 14:30 | 文件职责审计与拆分 | ✅ |

| 2026-11-06 15:26 | 进度审计，发现 11 类差距 | ✅ |

| 2026-11-06 15:30 | 开始补全差距 | ✅ |

| 2026-11-06 15:44 | 全部差距补全完成，113 测试全绿 | ✅ |

| 2026-11-07 09:56 | 通读 docs/ 5 份文档 + PROGRESS + README | ✅ |

| 2026-11-07 10:00 | 代码审计：`cargo check -p dayu-judge --features onnx` 9 error；`-p dayu-embedding --features onnx` 通过；trivium.rs 为完整 JSON 实现；`#[test]` 计数 118 | ⚠️ 发现 3 处文档/代码落差 |

| 2026-11-07 10:05 | 按实测纠正本文件（阶段 9 状态、已知限制、测试数、事实源约定） | ✅ 未改动任何代码与 docs/ |

| 2026-11-08 ~ 11-10 | 维度治理（`Option<usize>`）→ reembed CLI → 真实 TriviumDB → 用例级测试 → 可观测性 → qid 串联 → 参数扫描 → 100/1000/5000 球规模冒烟 → docs/13 球合并机制（七步） | ✅ |

| 2026-11-11 上午 | 测试分层补齐（P8）：proptest 4 条 + 契约 5 条 + 聚合 1 条 + 冒烟脚本 | ✅ 233 通过 |

| 2026-11-11 下午 | 条目表 P0–P7 全量执行：除零/管道唯一/版本重算/创建/衰减/纠正/分裂/归档/压缩/渲染 | ✅ 293 通过 |

| 2026-11-11 22:00 | 渲染措辞 X 改为 query 原文（`settle` 加 `query_text` 参数，34 处调用点） | ✅ 294 通过 |

| 2026-11-11 22:20 | 球分裂按条目 63 配置化 + `split_sweep` + CLI/napi 入口 | ✅ |

| 2026-11-11 22:40 | §22 剩余 4 项：rmw-utf8 / 冷层独立表 / 隐式纠正触发点 / 基准开关 | ✅ |

| 2026-11-11 22:50 | `dayu-serve` 内置离线巩固定时调度（`[consolidation]` 段） | ✅ 323 通过 / clippy 0 |



---



## 🎯 今日任务（2026-11-11）：补齐 docs/01 概念确认条目表的未实现项



> 背景：按 `docs/01-概念确认条目表.md` 逐条核对 108 条有效条目，得出

> ✅79 / ⚠️7 / ❌2 / 🚫20。本列表执行全部 ⚠️/❌/🚫。

>

> 已拍板的三个设计决策：

> 1. 除零口径 → **跳过**（不平均分），`start_ball_threshold` 校验下限提到 `> 0`

> 2. 渲染措辞 → **系统侧生成**（`InjectionBlock.rendered`），不下放给插件

> 3. 存量重复边 → **自动 merge 取 max w**（注：triviumdb `upsert_edge` 按

>    `(src,dst,label)` 唯一，数据层本就无重复边，实际要做的是让 `link_balls`

>    复用已有 `PipeId`、不漂移）

>

> 排序依据：27（唯一性）是数据地基；78（graph_version）是横切关注点，

> 越晚插入越要改遍所有写路径；16/17/20 同在 `create_ball` 一个事务里。



### P0 数据地基



- [x] 8 除零口径改为跳过 + `start_ball_threshold` 校验 `> 0`

- [x] 27 管道唯一性：`link_balls` 复用已有 PipeId，w 取 max，保留 blocked 计数

- [x] 78 `graph_version`：`StorageTx::commit` 统一递增，`SubGraph` 携带版本



### P1 写入端（`create_ball` 同一事务）



- [x] 16 新球初始大小：`size_init_min` + 显著性 × `size_init_factor`

- [x] 17 新球接图：`new_pipe_threshold` / `new_pipe_top_k` / `new_pipe_initial_factor`

- [x] 20 嵌入 EMA：`embedding_blend_beta`，追加内容时平滑更新并归一化

- [x] 35 创建来源补齐：`CoActivation`（结算共激活）/ `OfflineSimilarity`（离线补边）



### P2 球演化



- [x] 12 稳定性 S 衰减：`stability_decay_days`，读取时 `S_effective`，结算先衰减再增长

- [x] 15 饱和后行为：`last_watered` 刷新 / S 继续增长 / 管道变粗 / 内容可追加

- [x] 25 `lit_count`：流动点亮时 +1（封顶），不刷新 `last_watered`；删掉 merge.rs 的错误注释



### P3 判别器扩展



- [x] 97 `capabilities()`：声明后端支持哪些可选字段

- [x] 99 枚举分派：`BackendKind` 加 `Rule`，按配置分派后端



### P4 纠正子系统（新增 `dayu-core/src/correct.rs`）



- [x] 87 审计先行：先写 `correction_log` 再改状态（同一事务）

- [x] 88 软删默认：状态置 archived，不物理删

- [x] 89 强度守恒：内容移除时按贡献比例扣减 size

- [x] 90 对称操作：正/负反馈统一走 `correct_memory`

- [x] 91 隐式纠正：注入后语义矛盾 → contested

- [x] 92 可逆性：`undo_correction(id)` 按日志回滚

- [x] 22 `contested` 状态转换补齐



### P5 运维



- [x] 42 分裂：合并的逆操作，簇内子聚类

- [x] 43 管道归档：与球归档同构（`last_flowed` + `w_eff`）



### P6 内容层（必须一起设计）



- [x] 84 原文压缩：`RmwUtf8` 不膨胀才用，否则回退 Raw

- [x] 85 冷热分层：超上限淘汰进 `cold_content` 表，带 ball_id 索引



### P7 渲染与补测



- [x] 77 渲染措辞：`InjectionBlock.rendered`，四档措辞系统侧生成

- [x] 63 结算同步测试（recall 返回后立刻可读强化）

- [x] 81 并发测试（多 task 并发读 + 单写）

- [x] 83 崩溃恢复测试（不 drop 直接重开，验 WAL 重放）

- [x] 101 前缀缓存测试（相同输入 → 注入块顺序与文本完全一致）

- [x] 98 未来路径：只写 `docs/03`，不改代码



### P8 测试分层补齐（2026-11-11）



按 `test/README.md` 五层归位。合并机制此前只有第 1 层的手写用例，2/3/4/5 层全空。



- [x] 第 1 层 proptest：`prop_merged_size_is_bounded_and_monotonic` /

      `prop_merged_size_is_order_independent` / `prop_pipe_weight_is_max_and_bounded` /

      `prop_blend_embedding_is_unit_length` + `sweep_is_idempotent`

- [x] 第 2 层契约：`delete_ball` 不留悬挂边 / 幂等；`merge_sweep` 报告与库自洽 /

      `dry_run` 不落库 / `create_ball` 返回已有球 ID

- [x] 第 3 层聚合：`duplicate_writes_are_absorbed_and_recall_is_not_repetitive`（真 ONNX）

- [x] 第 4 层冒烟：`test/bin/merge-smoke.cjs`（15 条断言，失败退出码非 0）

- [x] 第 5 层基准：未覆盖（需 LoCoMo / LongMemEval 数据集）



### P9 docs/03 §22 未来路径收口（2026-11-11）



- [x] 84 原文压缩换成 `rmw-utf8 0.0.6`：两道有损条件（`
`、4 字节 UTF-8）退回原文，

      另有验证式兜底（encode 完 decode 比对）

- [x] 85 冷层独立表：超硬上限内容转独立节点（`COLD_BASE - ball_id`），

      注入前按需回源，回源不写回热层

- [x] 91 隐式纠正触发点：`recall` 自动写注入快照（环形 8 轮），

      `archive_turn` 自动检测矛盾；新增 `implicit_correction_window_secs`

- [x] 63 球分裂判据配置化：`cohesion_threshold` / `min_contents` / `cluster_threshold`

      进 `[split]` 段；新增 `split_sweep` + CLI `split` + napi `splitSweep`

- [x] 77 渲染措辞的 X：query 原文透传到 `SettleEngine::settle`，`None` 时退化为不带 X 的短句

- [x] 165 离线巩固定时调度：`dayu-serve` 内置 `consolidate`（`[consolidation]` 段），

      顺序 merge → split → similarity → archive，只在空闲时跑，默认关闭

- [ ] 12 公开基准对照：`run-eval.cjs` 已加 `--merge` / `--consolidate-split`，

      但只能跑完后记录终态；真正的 A/B 对照需 mceval 支持 ingest/query 分离（等上游）



### 每阶段验证流程（每个 P 批次都必须走一遍）



```

1. cargo check --workspace --all-features          # 快速编译检查

2. cargo clippy --workspace --all-targets --all-features   # 0 警告

3. cargo build -p dayu-napi --release              # 确认 napi 产物可构建

4. cargo test --workspace --all-features           # 全绿

5. 按 test/README.md 五层补测试（视需要）

   第1层 单元 / 第2层 契约 / 第3层 聚合 / 第4层 冒烟 / 第5层 基准

6. 真模型验证：node test/bin/<脚本> --profile lms（本地 LM Studio，qwen3-0.6b 嵌入）

7. 更新本文件勾选 + 执行日志

```



### 完成标准



1. `cargo check` / `clippy` / `build` 全过

2. `cargo test --workspace --all-features` 全绿

3. 每条功能都有对应条目测试（`docs/01` 条目号写进测试注释）

4. 涉及对外语义的功能，至少有一条契约或聚合用例

5. 涉及数值/阈值的功能，至少有一条 lms 真模型冒烟验证

6. `docs/03` 同步参数与语义

7. 本文件勾选 + 执行日志追加



---



## ✅ 补全任务（全部完成）



| # | 任务 | 状态 | 优先级 |

|:--|:--|:--|:--|

| 1 | PROGRESS.md 更新 | ✅ | P0 |

| 2 | CI 配置（fmt + clippy + test） | ✅ | P0 |

| 3 | 缺失验证测试补全 | ✅ | P1 |

| 4 | Criterion 性能基线 | ✅ | P1 |

| 5 | TriviumStorage 完整实现 | ✅ | P0 |

| 6 | dsh 插件创建 | ✅ | P1 |

| 7 | pi-agent 端到端验证 | ✅ | P2 |

| 8 | 全量回归测试 | ✅ | P0 |



---



## 阶段 17：全库代码审查（Rust 最佳实践 + 概念条目对齐）



> 基线：`D:\code_space\rust\ztool\docs\Rust最佳实践文档.md`（Rust 1.99 / Edition 2024）

> 约束：本机 rustc 尚未升到 1.99，涉及新版本语法的建议**只记录不改**。

> 铁律：**现有测试逻辑一个字都不改**。测试是契约，审查发现测试错了只记录，不动手。



### 17.0 任务拆解



| # | 任务 | 产出 | 状态 |

|:--|:--|:--|:--|

| T1 | `docs/01`、`docs/02` 增加序号列/编号，**其余内容一字不改** | 两文档 diff 只有序号 | ✅ `c56dca0` |

| T2 | 测试代码审查：五层是否归位、断言是否指向行为、有无「实现改了就跟着改」的伪测试 | 审查报告（只读） | ✅ 见 17.3 |

| T3.1 | `dayu-domain` 审查（零依赖，一切的地基） | 修复 + 报告 | ✅ `c56dca0` |

| T3.2 | `dayu-config` / `dayu-storage` / `dayu-observability`（只依赖 domain） | 修复 + 报告 | ✅ `ecbaa71` / `7e5db06` |

| T3.3 | `dayu-flow` / `dayu-judge` / `dayu-embedding` | 修复 + 报告 | ✅ `ecbaa71` / `7e5db06` |

| T3.4 | `dayu-core`（聚合层，条目最多） | 修复 + 报告 | ✅ settle 主干与条目对齐；N7 已回退并说明理由 |

| T3.5 | `dayu-napi` / `dayu-cli` / `dayu-serve`（边界层） | 修复 + 报告 | ✅ `8ec61f7` |

| T4 | 全量测试 + clippy + 真模型 e2e | 全绿 | ✅ 329 通过 / clippy 0 / e2e 7 通过 |



### 17.1 审查维度



每个 crate 按同一张表过一遍，避免「看到哪算哪」：



| 维度 | 依据 | 判据 |

|:--|:--|:--|

| A 概念对齐 | `docs/01` 137 条 + `docs/02` 106 条 | 公式、阈值语义、写入时机、谁消费谁，逐条比对 |

| B 类型正确性 | Rust 最佳实践 §类型 | newtype 不裸露、`f64` vs `f32` 边界、`Option` 不滥用 |

| C 错误处理 | §错误处理 | 无空 catch、`unwrap` 只在测试、错误链保留 source |

| D 并发 | §并发 | 锁粒度、`Send + Sync` 边界、原子序 |

| E API 设计 | §API | `pub` 面最小、不泄漏内部类型、参数 > 3 个用结构体 |

| F 性能 | §性能 | 不必要 clone、`Vec` 预分配、`&str` vs `String` |

| G 文档 | §文档 | `pub` 项有 doc、`//!` 说明模块职责 |

| H 条目实现完整性 | `docs/01` 标注「已实现/未实现」 | 文档说实现了但代码没有 = bug |



### 17.2 已知待办（本轮之前挂着的）



- 离线巩固增量游标：按 `graph_version` 跳过未变更 profile（m09707 已批准，未做）



### 17.3 审查记录（进行中）



**已修**



| # | 位置 | 问题 |

|:--|:--|:--|

| D1 | `dayu-domain/src/math.rs:20` | 余弦未夹值：`f32` 舍入让共线向量略超 1（实测 1.0000001）。proptest 用 `1e-6` 容差绕过 = 测试迁就实现。已 `clamp(-1,1)` |

| D2 | `types/enums.rs` | `BallStatus::Deleted` 注释写「软删除」，与条目 100 冲突（deleted 是唯一不可逆状态） |

| D3 | `types/enums.rs` | `InjectionConfidence` 注释写死 0.7/0.6/0.5/0.3，与条目 5.15「四档全部可配」冲突 |

| D4 | `types/constrained.rs` | `BallSize` 注释说范围 `[0, size_max]`，实际只校验 `>= 0` |

| D5 | `types/entities.rs` | `Content.text` 注释「可能已压缩」，实际永远明文（压缩在存储层 payload） |

| D6 | `types/entities.rs` | `Pipe` 结构体定义格式 `{    pub id:` |

| D7 | `dayu-config/src/lib.rs:506` | 默认 toml 缺 `render_deep_impression_threshold` / `render_impression_threshold` |

| D8 | `dayu-storage/src/trivium.rs:236` | **`with_dim` 扫描边吞错** → `max_pipe` 偏小 → `next_pipe_id` 从 1 重来 → 新管道与已有撞号。数据损坏级 |

| D9 | `dayu-storage/src/trivium.rs:328` | `load_subgraph` 把「节点不存在 / I/O 失败 / payload 损坏」混成一种 |

| D10 | `dayu-storage/src/trivium.rs:437` | `list_balls` 同上 |

| D11 | `dayu-storage/src/trivium.rs` | 内部节点（日志/快照/冷层）污染全库遍历，每次刷 warn |

| D12 | `dayu-flow/src/loss.rs:41,51` | 库代码 `.expect()` panic，`Config` 可绕过校验直接构造 |

| D13 | `dayu-serve/src/consolidate.rs` | `_assert_orderings()` 占位垃圾 |

| D14 | `dayu-embedding/src/ort.rs:75` | **动态轴 `-1 as usize` = `usize::MAX`**；拿不到形状时猜 768。维度是启动期硬校验的依据，猜错会让「模型形状读不出」误报成「维度不匹配」 |

| D15 | `dayu-observability/src/logging.rs:60` | `log_level` 写错时静默降级为 info，用户以为生效了 |

| D16 | `dayu-observability/src/diagnostics.rs:54` | 建议文本引用已改名的 `strengthen_threshold` |



**已记录未改**



| # | 位置 | 问题 | 为何不改 |

|:--|:--|:--|:--|

| N1 | `types/constrained.rs` | 5 个 newtype 里 4 个（`WaterAmount`/`Relevance`/`BallSize`/`PipeWeight`）业务代码零使用，15 个测试在测死代码 | 要用起来需把 `engine`/`settle` 的裸 `f64` 换成 newtype，改动面大且会触碰测试断言 |

| N2 | `error.rs` | 错误信息英文，项目其余全中文 | 纯风格，改动会触碰 `format!("{e}")` 的断言 |

| N3 | `dayu-cli/src/main.rs:335` | `diagnostics` 输出硬编码 `"status": "skeleton_ready"`，不是真实指标 | 属于功能未实现，不是审查范围 |

| N4 | `dayu-storage/src/trivium.rs:928` | `delete_ball_is_idempotent` 只靠 `.unwrap()` 隐式断言，没验证「删完真的没了」 | 用户明确禁止改测试逻辑 |

| N5 | `dayu-config/src/lib.rs` 多个 `is_err()` 测试 | 只断言「拒绝了」，没断言「因为哪个字段拒绝」 | 同上 |

| N6 | `dayu-judge/src/rule.rs:17` | `BELONG_COSINE = 0.90` 硬编码，未进配置。`JudgeInput` 没有阈值字段，`judge()` 也拿不到 `Config` | 要配置化得改 `JudgeBackend` trait 签名，牵动所有后端与测试 |

| N7 | `dayu-core/src/lib.rs:977` | `create_ball` 在维度不匹配时按「无邻居」继续建球，建出的球此后永远检索不到 | 这是「允许切模型」决策的遗留张力，需先定 re-embed 策略 |

| N8 | `dayu-core/src/lib.rs` 全部公开方法 | 返回 `Box<dyn Error + Send + Sync>` 而非 `CoreError` | 改动会触碰所有调用点与测试的 `?` 推导 |



### 17.4 测试代码审查结论（T2）



| 检查项 | 结果 |

|:--|:--|

| 空/恒真断言 | 0 处 |

| 无任何断言的测试函数 | 1 处（N4） |

| `#[ignore]` 无原因 | 0 处（http_e2e 与 ort 都写了模块级说明） |

| 五层归位 | 单元 214 / 契约 23 / 聚合 12 / 冒烟 3 脚本 / 基准未覆盖 |

| 测试逻辑改动 | **0 处**（用户铁律） |



### 17.5 收尾（N1–N8 处置）



| # | 项 | 处置 |

|:--|:--|:--|

| N1 | 4 个 newtype 死代码 | **跳过**：`PipeWeight` 范围写死 `(0,1]`，与 `pipe_thickness_ceiling` 可配冲突；强行使用会引入假约束 |

| N2 | 错误信息英文 | ✅ 39 条全改中文 `84c78e0` |

| N3 | CLI `diagnose` 硬编码 | ✅ 改为真实读 metrics 聚合 `8ec61f7` |

| N4/N5 | 测试断言弱 | **跳过**：用户铁律不改测试 |

| N6 | `BELONG_COSINE` 硬编码 | ✅ 进配置 `judge_belong_threshold` `73f2014` |

| N7 | 维度不匹配仍建球 | **回退**：加校验后 4 个契约测试失败（它们用 2 维假向量配 8 维后端，是单元测试的合法用法）。防线在 `search_by_embedding` |

| N8 | `Box<dyn Error>` | ✅ 32 处收敛为 `CoreError` `84c78e0` |



### 17.6 最终验证



```

cargo test --workspace                    329 通过 / 0 失败 / 19 忽略

cargo test --workspace --all-features     329 通过

cargo test -p dayu-core --features onnx --test e2e   7 通过（真模型）

cargo clippy --workspace --all-targets --all-features   0 警告

```



测试逻辑改动：**0 处**。文档 `docs/01`/`docs/02` 除序号外：**0 处**。



---



## 阶段 18：换嵌入模型的显式迁移（条目 6.8 落地）



> 起因：阶段 17 的 N7 留下一条张力——「允许切模型」与「球永远检索不到」。

> 定论：**不做按需回填，做全量重算**（用户 m10104）。理由见下。



### 18.1 为什么必须全量重算



条目 6.8 给了两条路：全库重算 / 新建球表旧球按需回填。选第一条的原因是

**按需回填会让新库存在两种向量**——回填前用新模型、回填后用旧模型（或反之），

`search_by_embedding` 的排序在这两种球之间不可比，而系统无法判断哪条结果可信。



全量重算的代价是离线时间，收益是**迁移后库内向量空间单一**，这是

「维度一致性是启动时硬校验」这条理念的直接延伸。



### 18.2 为什么必须写新库



TriviumDB 的维度在 `Database::open(path, dim)` 时确定，之后不可变

（`memtable.dim() != dim` 直接返回 `DimensionMismatch`）。「原地改维度」

在存储层不存在，迁移只能是两个库之间搬。



保留什么：`BallId`、`ball_stored_size`、`last_watered`、`ball_stability`、

`content_list`、`status`、管道（粗细/来源/阻挡计数）、审计日志、注入快照、

冷层内容。**只换 `embedding` 一个字段**——迁移的是「用哪个模型理解这些文字」，

不是「这些记忆本身」。



### 18.3 元数据与指纹（条目 6.8 新增）



维度校验拦不住 `pizza-512` vs `bge-small-512`。补 `{db}.meta.json`：



| 决策 | 理由 |

|:--|:--|

| 指纹不进文件名 | 切模型要改名会让配置/CLI/测试全跟着变；模型被悄悄替换时文件名写着旧指纹更误导 |

| 指纹不自动推断 | 算文件哈希会因量化版本（fp32/fp16/int8）和重新下载误报 |

| 与库同目录 | 库与 meta 是一个存储单元，复制/移动/打包必须一起走 |

| **B 方案：有数据无 meta 拒绝** | 静默补写会让「用别的模型建的库」被当前模型接管，之后所有检索错且查不出原因 |

| 空库无 meta 直接写 | 无向量可污染 |

| 迁移后删旧库 | 删除不可逆，放在逐球校验通过之后作为最后一步 |



`fingerprint = sha256(model_id|dim|normalized)`。`normalized` 也进指纹：

同一模型 L2 归一化前后是两个不同的空间。



### 18.4 产物



| 文件 | 内容 |

|:--|:--|

| `crates/dayu-storage/src/meta.rs` | `StoreMeta` / `MetaError` / `MetaCheck` / `read_meta` / `write_meta` / `remove_store` / 内置 SHA-256 |

| `crates/dayu-storage/src/trivium.rs` | `open_checked`（三档校验）、`probe_dimension` |

| `crates/dayu-core/src/store.rs` | `expected_meta` / `open_store`——**唯一应该开库的入口** |

| `crates/dayu-core/src/reembed.rs` | `reembed_all` / `verify`，批量 64 球一提交 |

| `crates/dayu-cli/src/main.rs` | `reembed --to`、`meta adopt`、`meta show` |

| `crates/dayu-domain/src/types/config.rs` | `embedding_model_id`（空 = 不校验）、`embedding_normalized` |



接入点：CLI 三个 sweep 命令、serve 的 profile 打开、napi 的 init 全部改走

`open_store`。绕过它就绕过指纹校验。



### 18.5 验证



```

cargo test --workspace                    349 通过 / 0 失败 / 19 忽略

cargo clippy --workspace --all-targets    0 警告

```



新增测试 12 个：meta 8（含 SHA-256 标准向量、路径边界、同维度换模型、

有数据拒绝认领、`remove_store` 不误伤 `.bak` 与同名兄弟库）+ store 5 +

reembed 8（ID 保留、dry_run、已正确维度跳过、管道两端存活才复制、

deleted 不迁、archived 要迁、无 active 内容计 failed）。



### 18.6 待处理清单



> 本清单合并了阶段 18 收尾项、全仓扫描发现的未实现项、以及技术债。

> 「对应条目」列写 `docs/01` 的编号；写「—」表示**概念条目里没有这一条**，

> 只存在于 `docs/03`（API 表）/ `docs/06`（实施规划）/ `docs/12`（评测协议）。

> 这个区分很重要：条目里没有的东西，不能拿「违反条目」当验收标准。



#### A. 已实现功能的收尾



| # | 项 | 对应条目 | 说明 | 状态 |

|:--|:--|:--|:--|:--|

| P-1 | `reembed` 进度条 | 6.8 | 几万球时只有最后一行汇总，看不到中间进度。方案：`indicatif`（新增依赖）或每 1000 球打一行日志（无依赖）。后者够用，优先 | ⬜ |

| P-2 | 冷层容量上限 `cold_content_max_gb` | 9.7 / 条目 85 | 配置项已列入 9.7 的参数表，代码未实现软上限 | ⬜ |

| U-6 | `recallMulti` 结算语义相似度口径 | **1.7 多输入源汇合** | **待确认**：代码实际用 `mean_query(queries)`（各源均值做语境基座），既不是「第一个源」也不是「逐球取 max」。条目 1.7 的「同一球取最大余弦」说的是**起始球阶段**，不是结算阶段——`docs/03` §21.3 把两者混为一谈了 | 🟡 |



#### B. 概念条目未落地



| # | 项 | 对应条目 | 说明 | 状态 |

|:--|:--|:--|:--|:--|

| ~~U-3~~ | ~~`param_change_log`（参数变更审计）未实现~~ | **9.7 配置化** | ✅ **已实现，但改了存储形态**：审计写日志文件（`target = "dayu::config_audit"`），不进 TriviumDB。理由：现有日志是单节点数组、追加是 O(n²)，而配置审计每次启动都可能写一条，会撑爆节点。同时按用户决策**取消热更新**——配置变更必须重启，重启先校验 `StoreMeta` 指纹、不符则要求 `reembed`。条目 9.7 已同步改写 | ✅ |

| ~~U-4~~ | ~~加密归档未实现~~ | **2.14 状态 + 7.2 软删默认** | ✅ **决定不做**：物理删除已满足「不可逆」。条目 2.14 / 7.2 里的「或加密归档」已删除，只保留物理删除 | ✅ |



#### C. 文档过期（会说假话）



| # | 项 | 对应条目 | 说明 | 状态 |

|:--|:--|:--|:--|:--|

| U-1 | CLI `summaries` / `abstractions` 空壳 | —（`docs/03` §21.2） | 原来打印「骨架就位，等待 TriviumDB 存储接入后实现」并退出码 0——存储早接入了，且命令没做事却报成功。已改为 `bail!` 明确报错 + 退出码 1 | ✅ |

| ~~U-2~~ | ~~`docs/03` §21.2「尚未提供」表过期~~ | —（`docs/03` §21.2） | ✅ **已改**：`mergeBalls`/`splitBall`/`reembed` 标记为已提供，`summaries`/`abstractions` 标记为不做（附理由） | ✅ |



#### D. 概念条目外、但规划里有的功能



| # | 项 | 对应条目 | 说明 | 状态 |

|:--|:--|:--|:--|:--|

| U-5 | `as_of_date` 时间过滤 | —（`docs/12` 评测协议字段） | ✅ **字段已加**：`Content.created_at: Option<DateTime<Utc>>`（带时区），旧数据为 `None` 时回落到球的 `created_at`。**过滤逻辑尚未接**：`/search` 仍忽略 `as_of_date`，注入选择里还没按时间裁剪 | 🟡 |

| ~~U-7~~ | ~~摘要 / 抽象层巩固算法未定~~ | —（`docs/03` §21.2 + `docs/06` 规划） | ✅ **决定不做**：摘要的替代品是冷层转存（条目 85，超 `content_list_max` 自动转冷、注入时按需回源）；抽象就是合并（`mergeSweep`）。`docs/03` §21.2 已改为「不做」并写明理由 | ✅ |



#### E. 技术债（已决定不做，留档防重复讨论）



| # | 项 | 对应条目 | 决定 |

|:--|:--|:--|:--|

| U-8 | 4 个 newtype 是死代码 | 9.4 | **不做**：`PipeWeight` 范围写死 `(0,1]`，与 `pipe_thickness_ceiling` 可配冲突；强行使用会引入假约束 |

| U-9 | 测试断言偏弱 2 处（N4/N5） | — | **不做**：用户铁律「不改测试逻辑」 |

| ~~U-10~~ | ~~阶段 18 新增代码未走专项审查~~ | — | ✅ **已完成**，见 18.7 |



## ⚠️ 已知限制



按「是否阻塞使用」排序。前三条是**当前真实存在**的，其余是设计上刻意的取舍。



### 1. 公开基准对照做不了 A/B（阻塞评测结论）



`run-eval.cjs` 的 `--merge` / `--consolidate-split` 只在评测**跑完后**执行，

记录库的终态。真正的对照（同一份数据，一组巩固、一组不巩固，比答案质量）

需要 mceval 支持 ingest / query 分离，在两者之间插一步巩固——上游不支持。



在那之前，「合并/分裂是否让回答更好」只有 `test/lab/relevance.cjs` 在自有

语料上的结论（唯一基础句 92 → 113），**没有公开基准上的数据**。



### 2. 离线巩固没有增量游标（性能，非正确性）



`dayu-serve` 的定时任务每轮对每个 profile **全量扫描**（`offline_max_balls`

截断）。5000 球的库每轮都从头扫：`merge` 的并查集 + `split` 的批量嵌入，

单轮开销不小，且扫过的球没变，这轮算的内聚度和上轮一样。



计划中的解法：按 `graph_version` 跳过整个 profile——版本号没变说明这轮

没有任何写入，三步都白跑。改动很小，等定时调度跑一段时间、看到真实单轮

耗时后再加。



### 3. `rmw-utf8` 对两类输入有损（已用回退处理）



- 含 `
`：`encode` 把 `


` 规范化为 `

`

- 含 4 字节 UTF-8：词表只覆盖 1–3 字节符号，实测 `"𛅕￼ప"` 解回 `"￼ప"`



两类都直接退回 `ContentEncoding::Raw`（存原文），另有验证式兜底（encode 完

立刻 decode 比对）。代价是含 emoji 的内容不压缩，不是数据丢失。



### 4. 内容级嵌入不落盘（分裂的固有成本）



`Content` 只有文本，没有向量（条目 128 只规定球级向量）。分裂的内聚度判据

需要内容级嵌入，所以 `split_sweep` 每次都要对候选球重新 `embed_batch`。



这是分裂比合并贵的根本原因，也是「内容级嵌入该不该落盘」这个未决问题的

来源：落盘省 CPU，但 5 条内容 × 512 维 × 2 字节 ≈ 5 KB/球，1 万球就是 50 MB。



### 5. 冷层没有容量上限（条目 85 的软上限未实现）



冷层节点按球追加，没有 `cold_content_max_gb` 的检查和「超出转离线备份」。

当前无容量压力，但设计上写着的这一层还没做。



### 6. 设计上刻意的取舍（不是缺陷）



| 项 | 取舍 | 理由 |

|:--|:--|:--|

| `sort_exponent_b = 0` | 注入排序只看相关性，不乘 `size_effective` | 大小已通过补充机制影响过流动结果，再乘一次是把同一信号算两遍 |

| 巩固默认关闭 | `consolidation.enabled = false` | 评测时 profile 数 = 样本数，遍历会把评测拖慢 |

| 只巩固「打开过」的 profile | `profile_names()` 不主动创建 | 否则评测时上百个库全部打开，内存和文件锁占满 |

| 分裂不自动触发 | 由离线巩固调用，不挂写入路径 | 内聚度是 O(n²)，写一次算一次不可接受 |



---


---

### 18.7 U-10 专项审查（新代码）

> 范围：`meta.rs`(404) / `store.rs`(144) / `reembed.rs`(470) / `audit.rs`(324)，
> 以及 CLI 的 `meta`/`reembed` 分支、serve 的 `consolidate.rs`、`Content.created_at`。
> 基线：`docs/Rust最佳实践文档.md`。

**已修（4 处）**

| # | 位置 | 问题 | 修法 |
|:--|:--|:--|:--|
| R1 | `meta.rs` | **手写 200 行 SHA-256** 算指纹。指纹的用途是「判断两个库是不是同一向量空间」，要的是**相等比较**、不是抗碰撞；手写加密原语是明确的反模式（最佳实践：不重复造轮子） | 删掉整个 `sha256_hex` + K 常量 + 标准向量测试。指纹改为 `format!("{model_id}|{dim}|{normalized}")` 明文拼接——零依赖、无碰撞风险、**人读得懂**（`cat dayu.tdb.meta.json` 一眼看出是哪个模型建的） |
| R2 | `reembed.rs:93` | 旧库维度用 `.filter(\|d\| *d > 0).unwrap_or(0)` 静默吞掉「有球但向量为空」的异常 | 去掉 filter，`old_dim == 0 && !balls.is_empty()` 时 `warn!`——这种库重算出来会「看起来迁移成功」但语义不可靠 |
| R3 | `audit.rs:119` | `changes.clone()` 把整个变更列表复制一遍只为同时喂给 `audit` 和日志 | 直接 move 进 `audit`，日志读 `audit.changes` |
| R4 | `meta.rs` `remove_store` | 「删哪些文件」的规则埋在 for 循环的嵌套布尔表达式里——这是**不可逆操作的作用范围**，却没法单独测 | 提取 `is_store_file(name, stem)` + 6 条正向 / 5 条反向断言（含 `.bak`、`dayu.tdb2`、`dayu.tdbsomething`、尾点） |

**已修（签名）**

| # | 位置 | 问题 |
|:--|:--|:--|
| R5 | `store::open_store` | 参数写成 `&Arc<dyn EmbeddingBackend>`。函数内不需要 clone Arc，按最佳实践应为 `&dyn EmbeddingBackend`——`&Arc<T>` 会把「调用方必须持有 Arc」这个无关约束泄漏给签名 |

**审查通过（不改）**

| 检查项 | 结果 |
|:--|:--|
| 库代码 `unwrap`/`expect`/`panic!` | 0 处（`audit.rs` 的 2 个在 `#[cfg(test)]` 内） |
| 错误类型 | `MetaError` 具名枚举 + `source()` 链，不是 `String` |
| `unsafe` | 仅 `audit.rs` 测试里的 `set_var`（Rust 2024 要求），带 `SAFETY` 注释 |
| 文档注释 | 每个公开项都有「为什么」而非「做什么」 |
| 测试分层 | 单元（`meta` 7 / `store` 5 / `audit` 8 / `reembed` 8）+ 契约（`dayu-core/tests/contract.rs` 3） |
| clippy | 0 警告（`-D warnings` 等价） |

**验证**

```
cargo test --workspace                    357 通过 / 0 失败
cargo clippy --workspace --all-targets    0 警告
```

---

## 阶段 19：注入准确率矩阵（3 模型 × 5 配置）

**日期**：2026-11-12
**报告**：`test/out/matrix-report.md`
**脚本**：`test/bin/matrix.cjs` + `test/lib/metrics.cjs`

### 19.1 准确率定义

```
召回率 = |注入球 ∩ 相关球| / |相关球|
相关球 = { 球 | cos(查询, 球) > 阈值 }，主阈值 0.3
```

低于 0.3 视为与查询无关，不要求被注入。精确率同时记录，但**不作主指标**——漏掉的记忆比多带的噪音更难被用户察觉。

### 19.2 为什么要跑完整链路

嵌入只是第一跳。从起始球到最终注入中间还有流动、补充、结算排序、预算截断。纯嵌入指标看不出这些环节的偏差。

### 19.3 结果摘要

| 模型 | 维度 | 召回@0.7 | 精确率 | 注入均值 |
|:--|--:|--:|--:|--:|
| pizza-embed-zh-small | 512 | 100.0% | 100.0% | 3.0 |
| qwen3-embedding-0.6b | 1024 | 100.0% | 100.0% | 2.4 |
| qwen3-embedding-4b | 2560 | 96.3% | 100.0% | 2.3 |

### 19.4 四条结论

1. **阈值 0.3 在本语料上无分辨力**——375 球里 234–310 个球 > 0.3（62%–83%），分母接近全库。0.3 作「无关下界」合理，作「相关上界」太松，必须按语料同质度标定。
2. **@0.7 才看出模型差异**——最大模型（2560 维）反而漏 3.7%，说明「维度高 = 召回好」不成立。
3. **配置档位对注入集几乎无影响**——C1/C2/C4/C5 结果逐位相同。注入数由 `supplement_threshold`（0.45）决定，不是 `total_water_budget` / `max_flow_depth` / `token_budget`。**想增加注入量，调水量是无效功**。
4. **精确率恒 100%**——注入的球全部相关。系统极度保守，召回低不是「注入错的东西」，是「该注入的没注入够」。

### 19.5 暴露的测试缺口

10 项未覆盖场景已写入 `test/out/matrix-report.md` §5，其中三项是这次矩阵直接暴露的：

| # | 场景 | 触发条件 |
|:--|:--|:--|
| 1 | 相关集为空（|R| = 0） | 查询与全库无关 |
| 2 | 注入集为空 | 预算耗尽或全部低于阈值 |
| 7 | 预算真的成为瓶颈 | 注入数接近 `max_balls_per_inject` |

三者都需要**构造极端语料**，普通语料永远走不到。

### 19.6 工程注意

`ort` 限制「一个进程只能有一个 environment」，`shutdown()` 后再 `init()` 会报 `only one environment is allowed per process`。矩阵因此每个组合起独立子进程——顺带保证库状态不互相污染。向量缓存落盘跨进程复用，不重复付费。

---

## 阶段 20：参数敏感度扫描（1000 / 10000 / 100000 球）

**日期**：2026-11-12
**报告**：`test/out/sweep-report.md`
**脚本**：`test/bin/sweep.cjs`
**模型**：qwen3-embedding-0.6b（1024 维）

### 20.1 方法

单因子扫描（OFAT）：21 个参数 × 低/高两档，每次只改一个，其余保持默认。每个配置用**独立库副本**——结算会写库，共用会继承前面配置的痕迹。

三规模用 `expandCorpus(n)` 铺开，前缀稳定保证向量缓存跨规模复用。

### 20.2 三规模基线

| 规模 | 起始球 | 点亮球 | 注入球 | 被挡管道 | recall 耗时 |
|--:|--:|--:|--:|--:|--:|
| 1,000 | 2.5 | 5.6 | 5.5 | 13.7 | 69 ms |
| 10,000 | 2.8 | 6.0 | 6.0 | 15.8 | 420 ms |
| 100,000 | **1.1** | 4.9 | 4.9 | 9.6 | 3,800 ms |

### 20.3 敏感度 Top 8（点亮球数变化幅度）

| 参数 | 1,000 | 10,000 | 100,000 |
|:--|--:|--:|--:|
| `total_water_budget` | 67.0% | 98.3% | **114.3%** |
| `strong_cue_threshold` | 49.1% | 51.7% | 63.3% |
| `strong_cue_multiplier` | 49.1% | 51.7% | 63.3% |
| `base_loss` | 44.6% | 48.3% | 53.1% |
| `start_top_n` | 28.6% | 25.0% | 2.0% |
| `start_ball_relative_threshold` | 20.5% | 3.3% | 0.0% |
| `start_dedupe_threshold` | 11.6% | 20.0% | 18.4% |
| `supplement_ratio` | 6.3% | 5.8% | 8.2% |

### 20.4 六条结论

1. **只有 4 个参数真正控制点亮球数**：`total_water_budget` / `strong_cue_threshold` / `strong_cue_multiplier` / `base_loss`。幅度随规模单调上升（67% → 114%）——水走得越远，初始水量和损耗差异被逐跳放大。
2. **`max_flow_depth` 从未成为瓶颈**（恒 0.0%）。水在 1–2 跳内就低于 `min_water_threshold`。想让它生效必须先降 `base_loss`。
3. **`strong_cue_threshold` 与 `strong_cue_multiplier` 完全对称**（逐位相同）。同一个二值开关的两端，调参只该动一个。
4. **起始球选择在 10 万规模下几乎失效**：`start_top_n` 影响从 28.6% 掉到 2.0%，`start_ball_relative_threshold` 掉到 0.0%。因为相对阈值 0.85 已把候选压到 1.1 个，`top_n` 无处发力。
5. **损耗参数里只有 `base_loss` 重要**。`loss_max` 调 0.95 都没影响——管道粗细很少达到封顶条件。
6. **阻力机制在当前数据上未触发**：`blocked_discount` / `blocked_cap` 影响 ≤0.9%。新库 `blocked_count` 从 0 开始，累积效应测不到——这是方法盲区。

### 20.5 调参指引

| 目标 | 该动 | 不该动 |
|:--|:--|:--|
| 增加点亮球数 | `total_water_budget` ↑ | `max_flow_depth`、`max_lit_ball_count` |
| 让水走更远 | 先降 `base_loss` | 单改 `max_flow_depth` |
| 更多起始球参与 | 降 `start_ball_relative_threshold`（大库必须） | 单改 `start_top_n` |
| 提高强线索响应 | `strong_cue_multiplier` **或** `threshold`（二选一） | 两个同时动 |
| 减少损耗 | `base_loss` | `loss_max` |

### 20.6 耗时

| 规模 | 总耗时 | 其中向量 | 其中建库 |
|--:|--:|--:|--:|
| 1,000 | 100 s | ~10 s | ~5 s |
| 10,000 | 737 s | 286 s | 289 s |
| 100,000 | 2550 s | 261 s | 309 s |

10 万规模向量只花 261s（缓存命中前两轮的结果），建库 309s，其余是 42 次 recall × 3.8s。

---

## 阶段 21：参数寻优（8 个有效参数的最佳配合）

**日期**：2026-11-12
**报告**：`test/out/tune-report.md` + `docs/10` §12
**脚本**：`test/bin/tune.cjs`
**模型**：qwen3-embedding-0.6b

### 21.1 方法

坐标下降，两轮收敛。只搜敏感度排名前 8 的参数；`strong_cue_threshold` 固定（与 multiplier 同一开关两端）。

指标：F1@0.6，**按基础句去重**——`expandCorpus(1000)` 把 375 句铺成 1000 条，按球计数会让相关集虚胖 2.7 倍，第一版没去重时 F1 全是 0.006，八参数全部假「无影响」。

### 21.2 结果

| 参数 | 默认 | 最优 |
|:--|--:|--:|
| `total_water_budget` | 2.5 | **0.5** |
| `start_ball_relative_threshold` | 0.85 | **0.7** |
| `start_top_n` | 5 | **3** |
| 其余 5 个 | 默认 | 无变化 |

375 球：F1 0.497 → **0.805**（+61.9%），召回@0.6 63.5% → 81.1%，精确@0.6 40.9% → 80.0%。
1000 球独立收敛到同一组（F1 0.482 → 0.798，+65.4%）。

### 21.3 四条结论

1. **默认水量 2.5 过大**：召回随水量上升（60.8%→86.5%），精确率崩得更快（80.4%→22.5%）。多出来的水点亮的是噪音球。与 `docs/09` §5.4「推荐 2.5」冲突——那份结论来自 6 球小图。
2. **真正有效的只有 3 个参数**：`total_water_budget`（条目 1.1）、`start_ball_relative_threshold` / `start_top_n`（条目 1.2）。其余 5 个在 budget=0.5 下水到不了第 2 跳，全部失效。
3. **所有参数最优方向都是「减少扩散」**：budget 降、top_n 降、固定 budget=1.0 时 base_loss 反而升到 0.5。当前语料上扩散对注入准确率是负贡献。
4. **与 §11「点亮球数」结论不矛盾**：`base_loss` 对点亮球数影响 44.6%–53.1%，对注入准确率影响 0%。**调参前必须先明确优化目标是哪个**——两个口径的调参方向完全相反。

### 21.4 警告

最优值是为合成语料调的（15 领域共享主题词）。真实库领域更稀疏，`budget=0.5` 可能让跨领域联想完全失效。**应在自己的语料上跑 `tune.cjs`，不要照搬。**

---

## 阶段 22：公开基准上的参数寻优（LoCoMo）

**日期**：2026-11-12
**报告**：`test/out/tune-eval-report.md` + `docs/10` §13
**脚本**：`test/memory-eval/tune-eval.cjs`（新增 `--set` 支持）
**数据**：`test/memory-eval/tune-2026-11-12T07-18-22-256Z.json`

### 22.1 方法

LoCoMo，20 题 stratified seed=0，qwen3-0.6b。单因子扫描 15 组，每组独立起 `dayu-serve`、独立库、完整重灌。约 95 分钟。

`run-eval.cjs` 新增 `--set k=v,...` 任意配置覆盖（走 `config.cjs` 的 `applyOverrides`）。

### 22.2 结果

| 参数 | 值 | R@10 | Δ |
|:--|--:|--:|--:|
| (基线) | — | 90 | — |
| `total_water_budget` | 0.5 / 1.0 / 2.5 / 4.0 | 90 | **0.0** |
| `start_top_n` | 3 | **70** | **−20pp** |
| `start_top_n` | 5 | **85** | **−5pp** |
| `start_top_n` | 10 | 90 | 0.0 |
| `start_ball_relative_threshold` | 0.7 / 0.85 | 90 | 0.0 |
| `base_loss` | 0.2 / 0.5 | 90 | 0.0 |
| `supplement_threshold` | 0.4 / 0.45 / 0.55 | 90 | 0.0 |

### 22.3 三条结论

1. **扩散机制对 Recall@k 零贡献**：水量、损耗、补充三组参数全部 ±0.0pp。原因是 `start_top_n = max_balls_per_inject = 10`——注入预算正好被起始球占满，扩散出来的球排不进 Top-K。
2. **`start_top_n` 是唯一有效参数，越大越好**：3 → 70%、5 → 85%、10 → 90%。它直接决定注入预算能装多少候选。
3. **与阶段 21（自有语料）结论相反**：自有语料 0.5 水量 + top_n 3 最优；LoCoMo 水量无关 + top_n 10 最优。原因是相关集密度不同——自有语料相关集几百个（要挑），LoCoMo 只有几个（要多装）。**参数最优值依赖语料的相关集密度。**

### 22.4 待验证（最重要的假设）

`start_top_n` 与 `max_balls_per_inject` 当前都是 10，无法区分「起始球多」和「预算大」的贡献。若「top_n=10 + 预算=20」优于「top_n=10 + 预算=10」，说明扩散确实有贡献，只是被预算卡死了。

### 22.5 局限

n=20 且 R@10=90% 接近天花板，±5pp 可能是噪声；单 seed；top_n 只测到 10。

---

## 阶段 23：可视化前端（GUI）

**日期**：2026-11-14
**产物**：`web/`（独立 workspace）+ `crates/dayu-serve`

### 23.1 技术栈

| 层 | 选型 | 理由 |
|:--|:--|:--|
| UI 框架 | Leptos 0.8（CSR） | 纯 Rust，与后端同语言；无虚拟 DOM 开销 |
| 渲染 | Three.js 0.169 | 星图需要大量点精灵 + 后处理，WebGL 直通 |
| 后处理 | 自写 Bloom（5 mip 高斯） | 官方 EffectComposer 需额外依赖，自写更可控 |
| 绑定 | wasm-bindgen | Leptos 与 Three.js 的桥 |

`web` 是**独立 workspace**（`[workspace]` 空表）：它只编到 `wasm32-unknown-unknown`，
若加入主 workspace，`cargo build --workspace` 会尝试用 host target 编译而失败。

### 23.2 单文件嵌入

`rust-embed` 在**编译期**把 `web/dist` 的每个文件读进二进制。运行时完全不读盘：

```
web/dist/  →  rust-embed（编译期）  →  dayu-serve.exe（14.3 MB）
```

验证方式：`strings target/release/dayu-serve.exe | grep -c WebGLRenderer` → 41 处。

### 23.3 运行模式

| 预设 | 端口 | 前端 | 单实例锁 |
|:--|:--|:--|:--|
| `eval`（默认） | 内核分配 | 不提供 | 无 |
| `visual` | 7788 固定 | **嵌入** | 有 |
| `serve` | 7788 固定 | 不提供 | 有 |

---

## 阶段 24：前端构建自动化

**日期**：2026-11-14
**文件**：`crates/dayu-serve/build.rs`

### 24.1 解决的问题

`rust-embed` 在编译期读 `web/dist`。前端源码改了却没重跑 `web/build.sh` 时，
嵌进二进制的仍是旧资源，**且编译不报错**——只能靠运行时肉眼发现。

### 24.2 实现

`build.rs` 仅在 `embedded-frontend` 特性开启时工作：

1. **mtime 增量判断**：前端源（`src`/`js`/`index.html`/`styles.css`/`Cargo.toml`）
   比 `web/dist/dayu-web_bg.wasm` 新才重建
2. **三步构建用 Rust 原生实现**，不依赖 shell
3. `cargo:rerun-if-changed` 只监听源，不监听 `dist`（否则自触发循环）

### 24.3 两个必须记住的坑

**坑 1：Windows 上裸 `bash` 是 WSL**

```
<3>WSL (15 - Relay) ERROR: CreateProcessCommon:875: execvpe(/bin/bash) failed
```

WSL 访问不了 `D:\` 路径，也可能缺 `/bin/bash`。所以三步构建（`cargo build` →
`wasm-bindgen` → 拷贝）全部用 `std::process::Command` + `fs::copy` 实现。

**坑 2：`CARGO_ENCODED_RUSTFLAGS` 覆盖 `web/.cargo/config.toml`**

外层 cargo 会向 build script 注入 `CARGO_ENCODED_RUSTFLAGS`，嵌套 cargo 继承后
**优先级高于 config.toml**，覆盖掉那份必需的：

```toml
[target.wasm32-unknown-unknown]
rustflags = ["-C", "link-arg=--no-gc-sections"]
```

少了它，gc-sections 会把 `__wbindgen_externref_table_*` 当成未引用符号删掉，
wasm-bindgen 随即报：

```
error: failed to find the `__wbindgen_externref_table_alloc` function
```

修法：调用前剔除 10 个可能污染的环境变量（`RUSTFLAGS`、`CARGO_ENCODED_RUSTFLAGS`、
`CARGO_TARGET_DIR`、`CARGO_MANIFEST_DIR` 等），保留 `CARGO_HOME`。

### 24.4 验证

| 场景 | 耗时 | 行为 |
|:--|--:|:--|
| `rm -rf web/dist` | 17.8s | 完整重建 |
| 源未变 | **0.35s** | 跳过 |
| 改 `web/js/scene.js` | 10.6s | 重建 |

### 24.5 与 git 的关系

`web/dist` 已在 `.gitignore` 排除（`web/.gitignore:2` + 根 `.gitignore`）。
新克隆的仓库里没有它 → `build.rs` 检测到产物缺失 → 自动构建。**这正是自动化的价值。**
