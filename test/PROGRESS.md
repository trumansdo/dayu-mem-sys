# 测试系统现状与剩余工作

> 更新时间：2026-11-28
> 结构说明见 `test/README.md`，场景清单用 `./build.sh test-run list`

---

## 一、现状

### 22 个场景

| 层 | 数量 | 场景 | 断言 |
|:--|--:|:--|:--|
| `smoke` | 3 | probe / merge / longterm | ✅ 有，失败退出码非 0 |
| `bench` | 13 | relevance / matrix / scale / scale-density / sweep / tune / dedupe / merge-write / merge-offline / reinforce-check / synth-check / compare / relevance-rate / relevance-matrix | ❌ 无，只产数字 |
| `eval` | 4 | run / tune / locomo / longmemeval | 部分 |
| `scenario` | 1 | matrix | ✅ 有 |

（`bench` 里 compare 与 relevance-rate 是离线分析，复用 `offline.rs`；matrix 同时服务 `bench-matrix` 与 `bench-relevance-matrix`。）

### 关键能力已就位

| 能力 | 位置 |
|:--|:--|
| 三通道召回（稠密 / 多向量 / 词面） | `dayu-core` + `dayu-embedding` + `dayu-lexical` |
| 写入侧合并 | `Core::merge_sweep` |
| 离线合并评估 | `bench merge-offline` |
| 决策模型（GGUF 多选判定） | `dayu-judge/src/decision_model.rs` |
| 碎片判据四层 | `dayu-chunk/src/fragment.rs` |
| 向量缓存（按后端+模型+维度+数据集哈希） | `verification/src/cache.rs` |

---

## 二、剩余工作

### P0：检索延迟

| # | 任务 | 现状 | 依据 |
|:--:|:--|:--|:--|
| 1 | ANN 索引（HNSW / IVF） | TriviumDB `search` 是全量扫描，100k 球 6.5 s | 目标 100k < 200 ms |
| 2 | 降维（2560 → 1024） | 未做 | 存储从 1.3 GB 降到 0.5 GB |

### P1：规模下的行为验证

| # | 任务 | 为什么需要 |
|:--:|:--|:--|
| 3 | 5 万 / 10 万球下 `significance` 的影响 | 现有扫描只到 5000 球 |
| 4 | 多源查询（`recallMulti`）在大规模下的表现 | 单源已验证，多源未测 |
| 5 | 归档扫描在 10 万球下的耗时 | 归档是全量扫，规模下可能成为瓶颈 |
| 6 | 管道被挡衰减（`blocked` 随时间软化）在规模下的效果 | 只在 5000 球验过 |

### P2：合并的端到端验证

| # | 任务 | 为什么还没做 |
|:--:|:--|:--|
| 7 | 公开基准上的合并 A/B | `eval run` 尚未支持 `--merge`。合并只在评测**跑完后**执行，不影响当次分数 |
| 8 | 合并对回答质量的影响 | 需要 LLM 判分，当前只测召回指标 |

**#7 的难点**：合并会改变库，而评测要求每次从同一初始状态开始。要做 A/B 得跑两遍全量评测（一遍合并、一遍不合并），LoCoMo 全量约 95 分钟 × 2。

### P3：工程

| # | 任务 |
|:--:|:--|
| 9 | 批量接口性能剖析（100k 建球 70 s、连边 150 s） |
| 10 | `embed_batch` 加重试，解决长跑时的偶发超时 |

---

## 三、已解决的历史问题

留档防止重复讨论：

| 问题 | 结论 |
|:--|:--|
| `merge` 只有骨架 | 已实现 `Core::merge_sweep`，`bench merge-write` 覆盖 |
| `start_top_n` 取 3 还是 5 | 取 5（命中率 0.987 vs 0.976） |
| 嵌入缓存放在测试脚本里 | 已进 `verification/src/cache.rs`，按后端+模型+维度+数据集哈希 |
| 需要 napi 才能测 | 不需要。验证套件本身就是 Rust crate |

---

## 四、复现

```bash
# 冒烟（秒级）
./build.sh test-run smoke probe
./build.sh test-run smoke merge
./build.sh test-run smoke longterm

# 规模阶梯
./build.sh test-run bench scale --profile onnx --ladder

# 参数扫描
./build.sh test-run bench sweep --profile onnx --param total_water_budget

# 数据集评测
./build.sh test-run eval run --profile onnx --dataset main

# 历史趋势
./build.sh test-run bench compare --scene bench-scale --field recallMs
```

`test/` 下入库：`verification/`（源码）、`corpus-gen/`（语料生成器）、`config/`、`data/corpus/l1/`、`README.md`、本文件。
不入库：`artifacts/`（一次性产物）、`data/`（长期库与向量缓存）、`logs/`（跨运行日志）、`config/http.toml`（含密钥）。
