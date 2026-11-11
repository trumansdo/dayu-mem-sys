# 大禹水利记忆网络 — 实施进度追踪

> 创建时间：2026-11-05 20:37
> 最后更新：2026-11-07 10:05（代码审计纠偏）
> 当前阶段：阶段 13 已完成；ort 2.0 适配仅 embedding 侧通过编译，judge 侧未通过
> 难度：EXTREME
>
> **事实源约定**：本文件状态一律以 `crates/` 代码实测为准；`docs/` 为立项期原始设计说明，**不随实现漂移而修改**；阶段编号以本文件为准。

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

- [ ] 77 渲染措辞：`InjectionBlock.rendered`，四档措辞系统侧生成
- [ ] 63 结算同步测试（recall 返回后立刻可读强化）
- [ ] 81 并发测试（多 task 并发读 + 单写）
- [ ] 83 崩溃恢复测试（不 drop 直接重开，验 WAL 重放）
- [ ] 101 前缀缓存测试（相同输入 → 注入块顺序与文本完全一致）
- [ ] 98 未来路径：只写 `docs/03`，不改代码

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
| 14 可观测性完整 | ⬜ | — | — | Prometheus + 动态调参 |
| 15 规模压测 | ⬜ | — | — | 30万球/60万边 |
| 16 最终验收 | ⬜ | — | — | 全验收清单 |

**当前测试覆盖**（表中“测试数”列为阶段完成时快照，后续补全测试未回填，故与当前值不等）：`#[test]` 静态计数 **118** 个（2026-11-06 实跑通过 113；118 为 2026-11-07 静态审计计数，待 `cargo test --workspace` 复核）。分 crate：flow 22 / storage 18 / core 13 / judge 13 / config 12 / embedding 12 / domain 11 / observability 10 / testkit 5 / napi 2。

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

---

## ⚠️ 已知限制

1. **ONNX 判别器（阶段 9）**：`crates/dayu-judge/src/ort.rs` 仍按 ort 1.x 编写，与依赖 `ort = "2.0.0-rc.15"` 不匹配；`crates/dayu-judge/Cargo.toml` 未声明 `ndarray`/`serde_json`；`crates/dayu-domain/src/types/enums.rs:132` 的 `BackendKind` 只有 `Ort/Candle/Mock`，无 `Onnx`。修复模板可参照 `crates/dayu-embedding/src/ort.rs:57-69`。
2. **ONNX 嵌入（阶段 8）**：`cargo check -p dayu-embedding --features onnx` 通过；集成测试因缺 ONNX 模型文件与 Runtime DLL 保持 `#[ignore]`。
3. **TriviumDB**：外部依赖未就绪，`crates/dayu-storage/src/trivium.rs` 为**完整的 JSON 文件实现**（实现 StorageBackend + StorageTx，commit 时全量落盘），非桩代码；待 triviumdb 可用后按同 trait 替换。
4. **dsh SDK**：dsh 插件需要 dsh 运行时环境验证。
