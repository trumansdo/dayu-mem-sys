# 场景测试结果

> 数据源：`C:/Users/Truma/.pi/agent/sessions/--D--code_space-rust-ztool--/2026-11-06T15-45-05-288Z_01a1b188-f507-71af-87b0-512f69a821b4.jsonl`
> 嵌入后端：LM Studio `text-embedding-bge-m3@fp16`（1024 维）
> 种子：20241106 · 时间起点：2024-01-01T00:00:00Z

## 汇总

| 场景 | 跨度 | turn | 归档 | 归档触发 | 错误 | 查询 | 命中 | 命中率 | 平均recall |
|:--|--:|--:|--:|:--|--:|--:|--:|--:|--:|
| pi-1m-s | 30 天 | 250 | 2577 | 否 | 0 | 24 | 20 | **83.3%** | 1277ms |
| pi-1y-s | 365 天 | 250 | 2576 | 否 | 1 | 24 | 20 | **83.3%** | 1379ms |
| pi-2y-s | 730 天 | 250 | 2576 | 否 | 1 | 24 | 20 | **83.3%** | 1381ms |
| pi-3y-s | 1095 天 | 250 | 2576 | **是**（288+1187） | 1 | 24 | 20 | **83.3%** | 1387ms |
| pi-1w-full | 7 天 | 883 | 7437 | 否 | 1828 | 85 | 29 | **34.1%** | 2640ms |

## 结论

### 1. 归档不损害召回

`pi-3y-s` 触发了两次归档扫描（turn 100 归档 288 个、turn 200 归档 1187 个），
共 1475 个球从 Active 转入 Archived。但召回命中率与未归档的 30 天档**完全一致**（83.3%）。

这验证了 `docs/02` 的设计意图：归档不是删除，是降低默认参与度。
归档球仍可被检索到，命中即翻回 Active（无临时态）。

### 2. 衰减在 3 年内不足以影响召回

四档跨度从 30 天到 1095 天，命中率、平均 recall 耗时都没有显著差异
（1277ms → 1387ms，+8.6%）。

可能原因：
- `size_effective` 的衰减半衰期远大于 3 年
- 召回走向量相似度，`size` 只影响排序权重而非候选集
- 归档球的 `size` 不参与衰减（归档即冻结）

**待验证**：跨度拉到 10 年 / 20 年看是否出现拐点；或直接测 `size_effective` 的数值曲线。

### 3. 球库规模影响召回，且是**正相关**

`pi-1w-full`（883 turn / 7437 球）按时间切两段：

| 区间 | 命中 | 平均 recall |
|:--|--:|--:|
| turn < 300（球库 < 2000） | 2/27（7.4%） | 1193ms |
| turn ≥ 300（球库 > 2000） | 27/58（46.6%） | 3314ms |

**球少的时候召回差**。这不是衰减——跨度只有 7 天，`size_effective` 几乎没动。
原因是**管道密度**：球少时球之间还没建立足够的水管，起始球命中后无路可走。
球多了之后，联想路径才连得起来。

这也解释了为什么 250-turn 场景（2577 球）的命中率（83.3%）高于 883-turn 的早段（7.4%）
却低于其晚段（46.6%）——**命中率不是单调随规模变化，而是随「查询点附近的管道密度」变化**。

250-turn 场景的查询点分布在 turn 30–240，那时球库已接近满规模（2577 球），
所以整体命中率高。883-turn 场景的查询点从 turn 30 开始，早段球库太稀疏。

**评测设计教训**：查询点不应该从 turn 30 就开始，应该等球库「热」起来再测。

### 4. 归档阈值需要 > 30 天跨度才触发

`pi-1m-s`（正好 30 天）的 sweep 全是「归档 0」——`inactive_days = 30` 是严格大于，
30 天整不触发。`pi-3y-s`（1095 天）在 turn 100 就归档了 288 个。

**测试建议**：跨度至少 90 天才能稳定触发归档。

### 5. 长跑会被 LM Studio 拖垮

`pi-1w-full` 的 883 turn 跑下来，错误率 19.7%（1828/9265）。前 300 turn 零错误，
之后随着球数上升、单批文本变长，HTTP 请求开始超时。

250 turn 的小场景全程零错误（或 1 次）。

**结论**：场景规模控制在 250 turn 以内。要测更长历史，拆成多段而非单次长跑。

## 查询点构造的教训

第一版用「该 turn 的 user 原文」做 query、「之前 turn 的稀有词」做 expect，
结果 39 个查询全 miss（命中率 0%）。

原因：query 是「流经水管损失怎么算」，expect 是某个文件路径——**两者语义无关**，
embedding 不可能把路径召回。

第二版改成「包含 expect 的那句话」做 query，命中率立刻到 83.3%。

**评测的 query 必须与 expect 有语义关联**，否则测的不是记忆而是运气。

## 产物清单

```
test/scenarios/
  README.md               格式说明
  PROGRESS.md             实施进度与决策
  scenario.toml           测试用配置（bge-m3@fp16）
  pi-1w.json              883 turn / 7 天 / 85 查询点
  pi-1m.json              883 turn / 30 天
  pi-1y.json              883 turn / 365 天
  pi-2y.json              883 turn / 730 天
  pi-3y.json              883 turn / 1095 天
  pi-1m-s.json            250 turn / 30 天 / 24 查询点
  pi-1y-s.json            250 turn / 365 天 / 24 查询点
  pi-2y-s.json            250 turn / 730 天 / 24 查询点
  pi-3y-s.json            250 turn / 1095 天 / 24 查询点

test/bin/
  scenario-gen.cjs        源 jsonl → 场景 JSON
  scenario-queries.cjs    补查询点
  scenario-matrix.cjs     多场景批量跑 + 汇总

test/runs/
  RESULTS.md              本文件
  pi-1m-s.json            250 turn / 30 天 结果
  pi-1y-s__scenario.json  250 turn / 365 天 结果
  pi-2y-s__scenario.json  250 turn / 730 天 结果
  pi-3y-s.json            250 turn / 1095 天 结果
  pi-1w-full.json         883 turn / 7 天 结果
```

## 复现

```bash
# 1. 生成 250 turn 场景（四档跨度）
for span in 30 365 730 1095; do
  node test/bin/scenario-gen.cjs --source pi-session \
    --input "<pi-session.jsonl>" --span $span --seed 20241106 --max-turns 250 \
    --out test/scenarios/pi-${span}d.json
  node test/bin/scenario-queries.cjs --input test/scenarios/pi-${span}d.json --every 30 --per 3
done

# 2. 跑
RUST_LOG=warn ./target/debug/dayu-cli.exe \
  --config test/scenarios/scenario.toml \
  --store test/runs/x.tdb \
  scenario --input test/scenarios/pi-30d.json --out test/runs/pi-30d.json

# 3. 汇总
node test/bin/scenario-matrix.cjs --scenarios pi-30d,pi-365d,pi-730d,pi-1095d
```

**构建**：`cargo build -p dayu-cli --no-default-features --features http`
（默认 feature 是 onnx，会去找本地 ONNX 模型文件）
