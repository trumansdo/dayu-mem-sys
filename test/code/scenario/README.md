# 场景测试

用真实对话历史测「记忆在时间流逝后还准不准」。

## 为什么需要

现有测试都是**单轮**的：建球 → 立刻召回 → 断言命中。这测不出系统的核心承诺——
「一年前的决定还能想起来吗」。要测这个，必须让内核相信时间过了一年。

`MockClock` 能让内核的时间任意跳，但它只能通过 `DayuCore::with_clock()` 注入，
而 `.node` 的 `init(toml)` 没有时钟入口。所以执行层落在 Rust CLI（`dayu scenario`）。

## 三层结构

```
scenario-gen.cjs      源 jsonl → 场景 JSON（重新分配时间）
scenario-queries.cjs  场景 JSON → 补查询点（从历史挑「后来再没提过」的标识符）
dayu-cli scenario     场景 JSON + config → result.json
scenario-matrix.cjs   多场景 / 多配置 → 对比表
```

生成和执行分开，是为了换问题集不用重跑数据准备。

## 场景 JSON schema

```jsonc
{
  "meta": {
    "name": "pi-1y",
    "source": "pi-session",
    "source_file": "...",
    "span_days": 365,          // 总时间跨度
    "turn_count": 883,
    "tool_call_count": 12944,
    "tool_result_bytes": 10643152,
    "truncated_count": 158,     // 被 8 KB 阈值截断的条数
    "gap_model": "lognormal",
    "seed": 20241106,
    "generated_at": "...",
    "schema_version": 1
  },
  "turns": [
    {
      "idx": 0,
      "at_ms": 1704067200000,   // 绝对时刻（UTC ms），起点固定 2024-01-01
      "elapsed_ms": 0,          // 距上一 turn 的间隔
      "user": "...",            // 已去掉 `[消息时间 ...]` 前缀
      "assistant_text": "...",
      "tool_calls": [
        {
          "name": "bash",
          "input": { "command": "..." },
          "result": "...",      // 超 8 KB 已截断，中间留 `…[截断 N 字]…`
          "truncated": false,
          "is_error": false
        }
      ],
      "thinking_len": 0         // thinking 不归档，只留长度（决策 D1）
    }
  ],
  "queries": [
    {
      "turn_idx": 40,           // 在这个 turn 归档完成后执行 recall
      "text": "...",            // 查询文本
      "expect": "pipe_block_high",  // 期望出现在注入块里的子串
      "prior_count": 1,         // 该标识符在查询点之前出现几次
      "is_forgotten": true      // 查询点之后是否彻底消失
    }
  ]
}
```

## 时间重排（为什么不用原始时间戳）

原始 pi-session 的跨度只有几小时。要测一年，必须重新分配时间。两种做法：

| 做法 | 问题 |
|:--|:--|
| 原始间隔 × 固定倍数 | 密集段（一天 500 条）被放大成「每条间隔 10 小时」，形态失真 |
| **lognormal 重采样** | 保留「多数短 + 少数长尾」的统计形态，只把总长度拉到目标跨度 |

实现：`μ = ln(30min)`、`σ = 1.8`，采样后整体缩放到 `span_days`。
起点固定 `2024-01-01T00:00:00Z`，五档可横向对比。

## 五档跨度

| 档 | 天数 | 想看什么 |
|:--|--:|:--|
| pi-1w | 7 | 基础召回——刚说过的话记不住就没必要测了 |
| pi-1m | 30 | 衰减刚开始，归档阈值（默认 30 天）边界 |
| pi-1y | 365 | 大多数球已归档，测「归档球能否被召回」 |
| pi-2y | 730 | 归档 + 多次衰减，测「唤醒后是否还准」 |
| pi-3y | 1095 | 极限——如果这档还有效，系统的长期记忆承诺成立 |

## 查询点怎么构造

不用 LLM 生成（避免主观性）。做法是「从历史里挑稀有标识符」：

1. 扫所有 turn 的 user / assistant / tool_call，抽路径、函数名、错误码、版本号
2. 对查询点 i，**只在 i 之前**统计
3. 挑「i 之后不再出现」的候选——它一定被遗忘了
4. 出现次数 1–4 次的优先（太少可能是噪声，太多是通用词）

这样构造的问题有明确时间边界：expect 一定在查询点之前出现过，后面没再提。
模型一年后还能召回它，说明是记忆不是运气。

## 用法

```bash
# 1. 生成五档
node test/code/scenario/scenario-gen.cjs --source pi-session \
  --input "C:/Users/Truma/.pi/agent/sessions/--D--code_space-rust-ztool--/xxx.jsonl" \
  --span 365 --out test/data/scenarios/pi-1y.json

# 2. 补查询点
node test/code/scenario/scenario-queries.cjs --input test/data/scenarios/pi-1y.json --every 40 --per 2

# 3. 跑
RUST_LOG=warn ./target/debug/dayu-cli.exe \
  --config test/data/scenarios/scenario.toml \
  --store test/runs/scn-1y.tdb \
  scenario --input test/data/scenarios/pi-1y.json --out test/runs/pi-1y.json

# 4. 矩阵
node test/code/scenario/scenario-matrix.cjs --scenarios pi-1w,pi-1m,pi-1y --run
```

## 结果格式

```jsonc
{
  "meta": {
    "scenario": "pi-1y",
    "span_days": 365,
    "turn_count": 883,
    "archived_turns": 12944,
    "archived_bytes": 10643152,
    "archive_errors": 0,
    "sweeps": [{ "turn_idx": 100, "archived": 0, "revived": 0 }],
    "query_count": 44,
    "hit_count": 12,
    "hit_rate": 0.2727,
    "avg_recall_ms": 45.2
  },
  "queries": [
    {
      "turn_idx": 40,
      "query": "...",
      "expect": "pipe_block_high",
      "hit": false,
      "top_texts": ["...", "...", "..."],
      "hops": [0, 1, 2],
      "block_count": 3,
      "token_count": 512,
      "elapsed_ms": 38
    }
  ]
}
```

`hops` 是诊断关键：`0` 表示起始球直接命中，`>0` 表示顺水联想过来的。
只看 `hit` 分不清「真的记得」和「碰巧联想到了」，`hops` 能分。

## 已知限制

- **归档扫描不触发**：7 天档的 sweep 全是 `归档 0`，因为默认 `inactive_days = 30`。
  要测归档，跨度必须 > 30 天。
- **单档 45–75 分钟**：`archive_turn` 每次要与已有球算相似度建管道，球越多越慢。
  883 turn 完整规模约 75 分钟；250 turn 精简版约 20 分钟。
- **`expect` 是子串匹配**，不是语义匹配。命中不代表「理解」，只代表「召回了原文」。
  更严格的评测需要 LLM 判断，那是下一层。
- **查询点复用同一 turn 的 user 文本**，不是独立生成的问题。好处是可复现，
  坏处是问题可能不像真人提问。
