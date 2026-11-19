# 15 · dsh 插件嵌入方案

> 目标：把大禹记忆系统接入 DeepSeek Harness（以 dsh-TUI 为基座），
> 让 dsh 的每一轮对话都自动写入记忆、每次推理前自动召回。
>
> 本文只写「怎么接」，不重复大禹本身的原理（见 `docs/01`–`docs/04`）。
> 凡是与 `docs/01` 概念条目冲突的写法，一律以大禹为准。

---

## 一、不可违反的大禹理念（接入侧的硬约束）

接入层是**宿主**，不是内核。宿主不能替内核做决定。以下六条是设计红线：

| # | 理念 | 条目 | 对插件的约束 |
|:--|:--|:--|:--|
| 1 | **球 = 一件事**，不是一条消息 | 2.11 | 插件只提交原始文本，**切分由内核做**。插件不得自己按句号切 |
| 2 | **管道无向**，是关联不是层级 | 3.1 / 3.2 | 插件不表达「父/子」「上一轮/下一轮」的层级；`turn_idx` 只作为 `Content` 元数据 |
| 3 | **注入是块打包**，按 token 预算 | 5.x | 插件不得自行拼装注入文本；用内核返回的 `rendered` |
| 4 | **无 session 概念**，球全局共享 | — | `session_id` 只写进 `Content.source` 供溯源，**不参与检索过滤** |
| 5 | **时间统一走 `Clock`** | — | 插件不传「当前时间」，由内核时钟决定；需要回放时用 `as_of_date` |
| 6 | **写入侧不做质量判断**，噪音靠演化淘汰 | 2.14 / 3.x | 插件**不实现**白名单/长度过滤/重复检测。实测噪音球对真实 query 的 Top-3 污染为 0% |

第 6 条有实测支撑：`crates/dayu-core/tests/noise_probe.rs`，88 个噪音球 + 10 个真实球，
8 个真实 query 的 Top-3 共 15 个槽位，噪音占比 **0.0%**。

---

## 二、dsh 的可用注入点（实测，非推测）

dsh 是 Cordis 插件体系（`packages/` 下按 group 分 workspace）。
插件通过 `cordis.yml` 的 `insert` 挂载，`ctx.on(event, handler)` 监听。

### 2.1 钩子清单（`grep "ctx.on('" packages/*/*/src/*.ts` 实测）

| 钩子 | 触发时机 | 对大禹的用途 |
|:--|:--|:--|
| `agent/pre-step` | 每次请求模型前 | **召回 + 注入** |
| `session/event` | 任何会话事件写入 | **归档**（过滤出三种 surface 事件） |
| `tools/post-execute` | 工具执行完成 | 归档工具结果（可选，`session/event` 已覆盖） |
| `agent/session-start` | 会话创建 | 健康检查 + 预热 |
| `agent/turn-stopping` | 一轮结束 | 冲刷归档队列 |
| `system-prompt/assemble` | 系统提示组装 | 备选注入点（不推荐，会污染系统提示） |

### 2.2 三种 surface 事件（`packages/core/session/src/types.ts:349-420`）

```ts
export type SurfaceEventType = 'user/message' | 'assistant/message' | 'tool/result'
```

**这三种事件与 `/mem/archive` 的 `role` 字段一一对应**，不需要任何转换层。

### 2.3 `agent/pre-step` 的签名（`packages/context/time-context/src/index.ts:170`）

```ts
ctx.on('agent/pre-step', async (
  { agent, turn, step, signal },
  next,
): Promise<PreStepDecision> => {
  const decision = await next()
  if (decision.kind === 'reject' || signal.aborted) return decision
  return {
    ...decision,
    messages: [ /* 插入的 UserMessage */, ...decision.messages ],
  }
})
```

**这是官方推荐的注入方式**：往 `decision.messages` 里插一条 `source.kind === 'plugin'` 的用户消息，
而不是改系统提示、不是拼字符串到末尾。

`packages/context/time-context` 就是最小范例（时间上下文注入），本方案照它的形状写。

---

## 三、动作 → 钩子 → HTTP 接口映射

### 3.1 内核已有的 HTTP 接口（`crates/dayu-serve/src/api/`）

| 方法 | 路径 | 请求体 | 用途 |
|:--|:--|:--|:--|
| POST | `/mem/archive` | `{profile, turn: {content, role, session_id, turn_idx, session_idx, timestamp}}` | 归档一条 |
| POST | `/mem/archive_batch` | `{profile, turns: [...]}` | 批量归档 |
| POST | `/mem/recall` | `{profile, query, top_k, as_of_date}` | 召回，返回**球列表**（观测用） |
| POST | `/mem/inject` | 同上 | 召回，返回**拼好的注入文本**（`text/plain`） |
| POST | `/mem/correct` | `{profile, action}` | 纠正 |
| GET | `/admin/health` | — | 健康检查 |
| GET | `/admin/stats` | — | 统计 |
| POST | `/admin/sweep` | — | 离线巩固 |

`role` 取值：`user` / `assistant` / `tool`（`crates/dayu-serve/src/api/mem.rs:64-70`）。

### 3.2 为什么两个召回接口

| 接口 | 返回 | 给谁用 |
|:--|:--|:--|
| `/mem/recall` | `{request_id, memories: [{memory_id, content, recall:{tier,hop,is_start,semantic_sim}, ball:{size,...}}], elapsed_ms}` | GUI 高亮、评测统计——**要看到「哪些球、怎么命中的」** |
| `/mem/inject` | `text/plain` + `X-Request-Id` 头 | 插件注入——**只要一段能塞进 `messages` 的字符串** |

拼接逻辑在内核：`injection_blocks.iter().map(|b| b.rendered).join("\n\n")`。
四档措辞、24 字主题截断、块内多球合并全部在 `crates/dayu-flow/src/settle.rs` 完成，
插件不重写任何一条规则。

### 3.2 映射表

| dsh 钩子 | 条件 | 大禹调用 | 同步性 |
|:--|:--|:--|:--|
| `agent/pre-step` | `step === 1` | `POST /mem/recall {query: 本轮用户输入, top_k}` | **同步**（阻塞等结果） |
| `agent/pre-step` | 所有 step | 把上次 recall 的 `rendered` 插进 `decision.messages` | — |
| `session/event` | `type === 'user/message'` | `POST /mem/archive {role: 'user'}` | **异步**（队列） |
| `session/event` | `type === 'assistant/message'` | `POST /mem/archive {role: 'assistant'}` | 异步 |
| `session/event` | `type === 'tool/result'` | `POST /mem/archive {role: 'tool'}` | 异步 |
| `agent/session-start` | — | `GET /admin/health` | 同步，失败则禁用插件 |
| `agent/turn-stopping` | — | 冲刷归档队列（最多等 2s） | 同步 |

### 3.3 为什么 recall 必须在 archive 之前

如果先归档当前用户消息、再召回，该球的嵌入与 query 的余弦 = **1.0**，
必然成为起始球 → 注入「用户刚说的话」→ 完全无用，还挤占预算。

所以时序固定为：

```
T0  用户输入 X
    ├─► POST /mem/recall {query: X}        ← 同步，X 此时**不在**库里
    └─► POST /mem/archive {role: user, content: X}   ← 异步
```

`dsh` 的 `agent/pre-step` 早于 `session/event`（消息已进入会话但请求尚未发出），
天然满足这个顺序，**不需要额外加锁**。

---

## 四、注入的形态

### 4.1 用 `/mem/inject`，不自己拼

插件调 `POST /mem/inject`，拿到的是内核拼好的完整文本：

```
[记忆] 关于「数据库连接池怎么配的」，我记得：max_connections=32…

我对「部署环境」有比较深的印象……生产环境跑在 Kubernetes 1.28 上
```

四档措辞由 `crates/dayu-flow/src/settle.rs:835-855` 生成：

```
clear            → [记忆] 关于「{query}」，我记得：{content}
deep_impression  → 我对「{query}」有比较深的印象……{content}
impression       → 我对「{query}」有印象……{content}
faint_impression → 我对「{query}」有模糊的印象……{content}
```

**为什么必须用 `inject` 而不是 `recall` 自己拼**：

| 依赖 | 位置 | 插件能拿到吗 |
|:--|:--|:--|
| `TOPIC_MAX_CHARS = 24` | `crates/dayu-flow/src/settle.rs:899` | ❌ 硬编码常量 |
| `truncate_chars` 的截断语义 | 同上 | ❌ 要读源码 |
| 8 种措辞组合（4 档 × 有/无 topic） | `settle.rs:835-855` | ⚠️ 能抄，但抄了就是 N 份重复 |

拼接逻辑放在接口里，插件只负责「把拿到的字符串塞进 messages」。

### 4.2 注入消息的形状

照 `time-context` 的写法（`packages/context/time-context/src/index.ts:200`）：

```ts
import { createUserMessage } from '@deepseek-ai/dsh-llm'

const injected = createUserMessage({
  text: blocks.map(b => b.rendered).join('\n\n'),
  source: { kind: 'plugin', plugin: 'dayu-memory' },
})

return { ...decision, messages: [injected, ...decision.messages] }
```

**关键点**：

| 要求 | 原因 |
|:--|:--|
| `source.kind === 'plugin'` | dsh 用它区分「用户说的」和「系统插的」，避免被当作用户输入 |
| `plugin: 'dayu-memory'` | 可溯源，用户能在会话记录里看出这条来自记忆 |
| 插在 `messages` **前面** | 记忆作为背景，当前用户输入在最后（模型注意力更集中） |
| 一次只插一条 | 避免多条 plugin 消息割裂上下文 |

### 4.3 不注入的情况

| 条件 | 处理 |
|:--|:--|
| `decision.kind === 'reject'` | 直接返回，不注入 |
| `signal.aborted` | 直接返回 |
| `step > 1`（工具调用后的步进） | **不重复注入**（本轮第一次已注入） |
| `blocks.length === 0` | 不注入（无记忆时不产生空消息） |
| `content` 归一化后为空 | 不注入 |

---

## 五、插件结构（以 dsh-TUI 为基座）

### 5.1 dsh-TUI 的定位

dsh-TUI（`@deepseek-harness-tui/dsh-tui`）是 DSH 的终端界面，
**"Zero core changes: it consumes only DSH's public exports"**，
并且正在从「挂载插件」演进为「有自己的 entry 和 composition root 的 app」，
DSH 作为进程内后端加载。

**这对大禹是好事**：dsh-TUI 的 composition root 就是插件装配点，
不需要改 DSH 内核。

### 5.2 目录结构

实际落地位置：`packages/dayu-dsh-plugin/`（在 dayu 仓库内，与 `crates/` 平级，
cargo 不会扫到它）。

```
packages/dayu-dsh-plugin/
  package.json                        @dayu/dsh-memory（private）
  src/
    index.ts                          插件入口：name / inject / Config / apply
    client.ts                         HTTP 客户端（fetch + AbortSignal.timeout）
    queue.ts                          归档队列（串行 + 退避 + 上限 + 丢最旧）
    types.ts                          插件与 dsh 的唯一接口面（运行时零 dsh 依赖）
  tests/
    plugin.test.ts                    从插件外部驱动：fake ctx + mock server
    client.test.ts                    超时 / 非 200 / 服务不可达
    queue.test.ts                     丢最旧 / 重试 3 次 / flush 超时
    fake/
      ctx.ts                          假 Cordis 上下文（记录 handler、手动 emit）
      server.ts                       假 dayu-serve（node:http 真端口）
```

**为什么运行时零 dsh 依赖**：`types.ts` 自己声明了最小接口（`ContextLike`、
`PreStepDecisionLike`、`SessionEventLike`），形状是 dsh 类型的**子集**。
好处：

1. 插件可以被任意宿主加载（dsh / pi / 自研），不绑定 dsh 包
2. 测试不需要装 dsh 整棵依赖树，`node --test` 直接跑
3. dsh 改字段时，编译期在 `types.ts` 报错，而不是在插件逻辑里报

**TS 直接跑，不编译**：Node 22+ 的 strip-only 类型擦除支持 `node xxx.ts`。
代价是不能用参数属性（`constructor(private readonly x)`），已在代码里避开。

### 5.3 `index.ts` 骨架

```ts
import type { Context } from '@deepseek-ai/cordis'
import z from '@deepseek-ai/schemastery'
import type { PreStepDecision } from '@deepseek-ai/dsh-agent'
import { createUserMessage } from '@deepseek-ai/dsh-llm'
import { DayuClient } from './client.ts'
import { ArchiveQueue } from './queue.ts'
import { renderInjection } from './render.ts'

export const name = 'dayu-memory'
export const inject = ['agents']

export interface Config {
  /** dayu-serve 的地址 */
  baseUrl: string
  /** 召回条数上限，默认 5 */
  topK?: number
  /** 单次 HTTP 超时（毫秒），默认 3000 */
  timeoutMs?: number
  /** 归档队列上限，超出丢弃最旧，默认 64 */
  queueLimit?: number
}

export const Config: z<Config> = z.object({
  baseUrl: z.string().required(),
  topK: z.number().default(5),
  timeoutMs: z.number().default(3000),
  queueLimit: z.number().default(64),
})

export function apply(ctx: Context, config: Config): void {
  const client = new DayuClient(config.baseUrl, config.timeoutMs ?? 3000)
  const queue = new ArchiveQueue(client, config.queueLimit ?? 64)

  // 每轮的召回结果，按 turn 缓存（step > 1 时复用，不重复召回）
  const recallCache = new Map<number, string>()

  ctx.on('agent/pre-step', async ({ agent, turn, step, signal }, next): Promise<PreStepDecision> => {
    const decision = await next()
    if (decision.kind === 'reject' || signal.aborted) return decision

    // 只在本轮第一步召回
    if (step === 1) {
      const query = lastUserText(decision)
      if (query === undefined) return decision
      try {
        const blocks = await client.recall(query, config.topK ?? 5)
        const text = renderInjection(blocks)
        if (text.length > 0) recallCache.set(turn, text)
      } catch (e) {
        ctx.logger?.warn?.(`dayu-memory: recall 失败，本轮不注入：${String(e)}`)
        return decision
      }
    }

    const text = recallCache.get(turn)
    if (text === undefined) return decision

    return {
      ...decision,
      messages: [
        createUserMessage({ text, source: { kind: 'plugin', plugin: name } }),
        ...decision.messages,
      ],
    }
  })

  ctx.on('session/event', (event) => {
    const turn = pickTurn(event)
    if (turn === undefined) return
    queue.push(turn)
  })

  ctx.on('agent/turn-stopping', async () => {
    recallCache.clear()
    await queue.flush(2000)
  })

  ctx.on('agent/session-start', async () => {
    const ok = await client.health()
    if (!ok) ctx.logger?.warn?.('dayu-memory: dayu-serve 不可用，插件降级为不注入')
  })
}
```

### 5.4 `client.ts` 要点

```ts
export class DayuClient {
  constructor(private baseUrl: string, private timeoutMs: number) {}

  async recall(query: string, topK: number): Promise<MemoryOut[]> {
    const ctrl = new AbortController()
    const timer = setTimeout(() => ctrl.abort(), this.timeoutMs)
    try {
      const res = await fetch(`${this.baseUrl}/mem/recall`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ profile: 'default', query, top_k: topK }),
        signal: ctrl.signal,
      })
      if (!res.ok) throw new Error(`recall ${res.status}`)
      return (await res.json()).memories
    } finally {
      clearTimeout(timer)
    }
  }

  async archive(turn: TurnIn): Promise<void> { /* 同构 */ }
  async health(): Promise<boolean> { /* GET /admin/health */ }
}
```

**必须有 `AbortController` 超时**：`dayu-serve` 的 recall 需要嵌入（本地 LM Studio，~100ms），
但如果模型服务挂了，fetch 会挂到系统默认超时（可能 30s+），把整个对话卡住。

### 5.5 `queue.ts` 要点

```ts
export class ArchiveQueue {
  private items: TurnIn[] = []
  private running = false

  push(turn: TurnIn): void {
    if (this.items.length >= this.limit) this.items.shift()  // 丢最旧
    this.items.push(turn)
    void this.drain()
  }

  private async drain(): Promise<void> {
    if (this.running) return
    this.running = true
    while (this.items.length > 0) {
      const turn = this.items[0]
      try {
        await this.client.archive(turn)
        this.items.shift()
      } catch {
        // 指数退避，最多 3 次，之后丢弃（记忆可以丢，对话不能卡）
        if (++turn.attempts >= 3) this.items.shift()
        else await sleep(2 ** turn.attempts * 100)
      }
    }
    this.running = false
  }

  async flush(deadlineMs: number): Promise<void> { /* 最多等 deadlineMs */ }
}
```

**核心原则**：**记忆可以丢，对话不能卡**。归档失败最多重试 3 次，之后丢弃并记日志。

---

## 六、装配（cordis.yml）

### 6.1 最小配置

```yaml
# ~/.config/dsh/profiles/dayu/cordis.yml
- insert:
    - id: dayu-memory
      name: '@deepseek-ai/dsh-dayu-memory'
      config:
        baseUrl: 'http://127.0.0.1:8787'
        topK: 5
        timeoutMs: 3000
```

### 6.2 dayu-serve 的启动

插件**不负责**启动 `dayu-serve`。理由：

1. 进程生命周期属于用户，不属于插件（插件被 dispose 时不该杀服务）
2. dsh-TUI 是 app，用户可以在外面单独管理服务
3. 多个宿主（dsh / pi / Cursor）可以共享同一个 `dayu-serve`

**用已有的 `serve` 预设**（`crates/dayu-serve/src/preset.rs:28`）：

```bash
dayu-serve --preset serve --listen 127.0.0.1:8787 --store-dir ~/.local/share/dayu
```

`serve` 预设已经是「固定端口 + 单实例锁 + 无前端」，正是长驻服务要的。
不需要新增预设。

### 6.3 健康检查与降级

```
session-start → GET /admin/health
  ├─ 200 → 正常
  └─ 失败 → 记日志，本会话不注入（但归档队列继续尝试，服务恢复后补写）
```

**不重试、不阻塞启动**：dsh 没记忆也能用。

---

## 七、内核侧已完成与待办

| # | 改动 | 文件:行 | 状态 |
|:--|:--|:--|:--|
| **1** | 新增 `/mem/inject`（返回 `text/plain` + `X-Request-Id`） | `crates/dayu-serve/src/api/mem.rs` | ✅ 已完成 |
| **2** | 抽 `do_recall`，两个召回端点共用 | 同上 | ✅ 已完成 |
| **3** | 工具结果提炼（`digest.ts` + `tools/post-execute` 钩子） | `packages/dayu-dsh-plugin/src/digest.ts` | ✅ 已完成 |
| **3.5** | 链路追踪（`X-Request-Id` 透传 + 服务端兜底） | `crates/dayu-serve/src/request_id.rs` | ✅ 已完成 |
| 4 | （建议）`--preset serve` 的 `store_dir` 改到用户目录 | `crates/dayu-serve/src/preset.rs:36` | ⚠️ 待定 |

**`top_k` 默认值不改**：实测单条注入约 192 token（前缀 22 + 内容 170），
10 条 = 1920 < 预算 2048，装得下。

`serve` 预设已存在（`crates/dayu-serve/src/preset.rs:28`），不需要新增。

### 7.1 `/mem/inject` 的实现要点

```rust
async fn inject(State(reg): State<Arc<Registry>>, Json(req): Json<RecallReq>)
    -> ServeResult<impl IntoResponse>
{
    let outcome = do_recall(&reg, &req).await?;
    let text = outcome.output.as_ref().map(|o| {
        o.injection_blocks.iter()
            .map(|b| b.rendered.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    }).unwrap_or_default();
    Ok(([
        (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string()),
        (HeaderName::from_static("x-request-id"), outcome.request_id),
    ], text))
}
```

空结果返回 `200` + 空 body，不是 404/500——「没想起来」是正常状态。
`X-Request-Id` 保留 `/graph/activation/{id}` 反查能力。

### 7.2 工具结果必须提炼后再归档

**裸归档会炸。** 实测：三轮对话（问猫名 → 列目录 → 再数一遍），
工具结果原样归档后库里积了 **187 球 / 195 管道**，其中绝大多数是
`read` 返回的整文件内容被 `chunk_text` 切成的碎片。

**为什么不能裸归档**：

| 问题 | 后果 |
|:--|:--|
| 工具输出是**现场材料**，不是记忆 | 明天 `cat` 出来的可能就不是今天这份 |
| 单次 `read` 4000 字符 → 29 球 + 28 管道 | 三轮下来管道数破百，全是同质碎片 |
| `assistant/message` 的 `reasoning` 块也被归档 | 记忆里塞满「我需要先看看这个文件」 |

**做法**：`tools/post-execute` 钩子里提炼成「做了什么 + 结果特征」，
原文不入库（工具可重跑，真要回源模型自己会再调一次）。

```
read：src/config.ts；42 行 / 1580 字符（import { defineConfig } from 'vite'…）
pwsh：Get-ChildItem -Force；19 行 / 810 字符（Mode Length Name ---- ------ ----…）
grep：TODO\(.*\) in src；47 项（src/a.ts:1: TODO(x)…）
read：src/nope.ts；失败：ENOENT · no such file or directory
```

**三个硬约束**：

1. **不改模型看到的内容**。`tools/post-execute` 是 waterfall，返回 `{ content }`
   会替换模型看到的工具结果——规则提炼一旦有误，模型就基于错误信息推理。
   所以插件永远透传 `next()` 的原值。
2. **提炼结果 ≤ 170 字符**。超过会被 `chunk_text` 再切一次，一条工具调用
   变成三条记忆。`renderDigest` 末段硬截到 170。
3. **失败必须归档**。错误是记忆：「我以为这里有，其实没有」。

**提炼是纯规则，不用 LLM**：要可预测、可测试、零延迟。用 LLM 提炼会引入
每轮多一次推理、结果不确定、失败无兜底三个问题。规则做不到「理解」，
但能做到「稳定地少丢信息」。

**实测效果**（同一组三轮对话）：

| 版本 | 球 | 管道 |
|:--|--:|--:|
| 裸归档 | 187 | 195 |
| 提炼后 | 11 | 16 |

**实现**：`packages/dayu-dsh-plugin/src/digest.ts`（纯函数，18 个单测）。
`tools/post-execute` 的注册在 `src/index.ts`，`session/event` 不再处理
`tool/result`——两边都归档会让同一次调用产生两条记忆。

### 7.3 链路追踪：一轮对话一个 trace id

一轮对话会产生 4 个 HTTP 请求：归档用户消息 → 召回 → 归档模型回答 → 归档工具结果。
它们分属不同 handler、不同连接，没有共同的 id，日志里就是四段孤立的记录。

**谁生成 id**：客户端优先。客户端知道「这几次调用属于同一轮」，服务端只看到一个 POST 接一个 POST。

**兜底机制**：客户端不传时服务端自己生成（`QueryId::new()`，21 字符），
通过 `X-Request-Id` 响应头回传，客户端记住后后续请求带上。

```
① archive(user)      无头 → 服务端生成 A → 响应头 A → 客户端记 A
② recall             带头 A → 服务端用 A
③ archive(assistant) 带头 A
④ archive(tool)      带头 A
```

**为什么不用 `session_id` + `turn_idx` 拼**：那是 dsh 专有的。pi 或别的宿主未必有会话概念，
更未必有轮次编号。用它们拼 id 会把「能不能接入」绑死在宿主的具体实现上。
一个 UUID 是任何语言都有的东西。

**实现**：

| 位置 | 做什么 |
|:--|:--|
| `crates/dayu-serve/src/request_id.rs` | `TraceId::from_headers` + `trace_middleware`（套在整个 router 上） |
| `crates/dayu-serve/src/api/mem.rs` | 6 个 handler 读 `Extension<TraceId>`；`do_recall` 用它替代 `QueryId::new()` |
| `packages/dayu-dsh-plugin/src/client.ts` | `traceId` 字段 + `resetTrace()` + `captureTrace()` |
| `packages/dayu-dsh-plugin/src/index.ts` | 用户消息到达时 `client.resetTrace()` |

**校验规则**：白名单 `[A-Za-z0-9._:-]`，长度 ≤ 128。
这个值会进 URL 路径（`/graph/activation/{id}`）和日志，
`/` 会改路径、`#` 会截断、空格会断词——白名单比黑名单可靠。

**不一致时怎么办**：客户端已有 id 而服务端回了不同的，记 `warn` 但不覆盖本地。
这说明中间有代理改写了头，值得知道。

**日志效果**：

```bash
RUST_LOG=dayu_serve=info cargo run -p dayu-serve
# trace_id=round-42 method=POST path=/mem/archive role=user
# trace_id=round-42 method=POST path=/mem/inject
# trace_id=round-42 method=POST path=/mem/archive role=assistant
grep 'trace_id=round-42' 日志文件   # 这一轮的完整时序
```


---

## 八、验收标准

### 8.1 单元级（插件侧，不需要 dsh 运行时）

| 测试 | 断言 |
|:--|:--|
| `client.spec.ts` | recall 超时 3s 后抛错，不挂死 |
| `client.spec.ts` | 非 200 响应抛错，错误信息含状态码 |
| `queue.spec.ts` | 队列满时丢最旧 |
| `queue.spec.ts` | 失败重试 3 次后丢弃，不无限重试 |
| `render.spec.ts` | 空 blocks 返回空串（不产生空消息） |
| `render.spec.ts` | 多 block 用 `\n\n` 连接 |

### 8.2 集成级（对真实 dayu-serve）

| 测试 | 断言 |
|:--|:--|
| 归档三种 role | `/graph/snapshot` 里能看到 `Content.source` 分别是 user/assistant/tool |
| 不召回自己 | 归档 X 后立即 `recall X`，Top-1 不是 X 本身 |
| 切分生效 | 归档 3000 字长文，响应 `action === "chunked"` 且 `memory_ids.length > 1` |
| 服务不可用 | 停掉 dayu-serve，dsh 对话仍能继续（只是不注入） |
| **工具结果提炼** | 三轮带工具调用的对话，球数 < 20、管道数 < 30 |
| **reasoning 不入库** | `/mem/inject` 抽样不含「Let me」「我需要先」这类思考片段 |
| **trace id 透传** | 传 `X-Request-Id: abc-123`，响应头原样返回 |
| **trace id 兜底** | 不传头，响应头有 21 字符的 `QueryId` |
| **一轮串起来** | 同一轮 4 个请求的 id 相同；`/graph/activation/{id}` 能反查 |

### 8.3 端到端（dsh-TUI 真实对话）

**场景**：10 轮对话，第 1 轮告知一个事实，第 10 轮询问该事实。

```
第 1 轮：用户「我对花生过敏，严重会喉头水肿」
第 2–9 轮：讨论无关话题（Rust、Kubernetes、数据库）
第 10 轮：用户「晚饭吃什么好」
         期望：注入区出现「花生过敏」相关记忆（因为涉及「吃」）
```

**判定**：第 10 轮的请求体里，`messages[0].source.plugin === 'dayu-memory'` 且
`text` 包含「花生」。

---

## 九、分阶段实施

| 阶段 | 内容 | 依赖 | 可验证 |
|:--|:--|:--|:--|
| **P0** | 内核补 `/mem/inject` | 无 | `cargo test` | ✅ 已完成 |
| **P1** | `packages/dayu-dsh-plugin` 的 `client.ts` + `queue.ts` + 单测 | P0 | 单测 | ✅ 已完成（28 个测试） |
| **P2** | `index.ts` 挂 `agent/pre-step`（注入） | P1 | 假 ctx 驱动 | ✅ 已完成 |
| **P3** | `session/event` 挂归档 | P2 | 假 ctx 驱动 | ✅ 已完成 |
| **P4** | dsh-TUI 的 `cordis.patch.yml` 里装配 | P3 | `dsh-tui doctor` | ⚠️ 待做 |
| **P5** | 端到端验证（需要 API key + 真实对话） | P4 | 8.3 场景 | ⚠️ 未做（用户要求先不验证） |

**P0 和 P1 可以并行。P2 之后每一步都能单独验证，不需要等全部做完。**

---

## 十、明确不做的事

| 不做 | 理由 |
|:--|:--|
| 插件侧文本切分 | 违反理念 1，切分是内核的事（`crates/dayu-chunk`） |
| 插件侧噪音过滤 | 违反理念 6，实测噪音污染 0%（`noise_probe.rs`） |
| 插件侧拼注入文案 | 违反理念 3，用内核的 `rendered` |
| 插件启动/管理 `dayu-serve` | 进程生命周期属于用户，多宿主共享一个服务 |
| 会话级记忆隔离 | 违反理念 4，大禹无 session 概念 |
| 改系统提示注入记忆 | 用 `decision.messages`，`time-context` 已示范 |
| 归档同步等待 | 违反「对话不能卡」，异步队列 + 有限重试 |

---

## 十一、接入实录（2026-11-16 实测）

P4、P5 已完成。headless profile 里跑通了三轮真实对话，第四轮新会话召回
前三个会话的记忆（「我的爱好是什么」→「钓鱼、围棋、摄影」）。

### 实测数据

| 项 | 结果 |
|:--|:--|
| 装配方式 | `cordis.patch.yml` 的 `insert` + `file:///D:/...` 绝对路径 |
| 首次注入 | 第二轮就能召回第一轮的事实 |
| 跨会话召回 | 三个独立会话的事实，第四个会话一次全召回 |
| 3 轮后的图规模 | 球 100+（被 limit 截断），管道 723 |
| 服务稳定性 | 修复后 0 次崩溃 |

### 与设计不符的 5 处

设计时按 `packages/core/*/src/*.ts` 的**类型定义**推断的接口，实际运行时有 5 处对不上。
逐条记录，避免后人重踩。

| # | 设计假设 | 实际 | 影响 |
|:--|:--|:--|:--|
| 1 | `session/event` 监听器收 `(event)` | 收 `(session, event)` | `event.type` 全是 `undefined`，所有归档被跳过 |
| 2 | 注入消息 `source: { kind: 'plugin', plugin }` | v4 格式**禁止**裸 `kind: 'plugin'` | `format v4 message requires a producer-owned source kind`，整个 turn 失败 |
| 3 | `assistant/message` / `tool/result` 的 `data` 就是消息 | `data` 是 `{ turn, step, message }` | 模型回答与工具结果全部提取为空 |
| 4 | `PreStepDecision.kind` 有 `'continue'` | 只有 `'enter'` / `'reject'` | 类型标注错误，靠 `...decision` 展开才没出错 |
| 5 | `assistant/message` 的 `content` 里混着 `reasoning` 块 | 只取 `type: 'text'` | 思考过程每轮重新生成，归档它等于往记忆里倒垃圾 |
| 6 | `tools/post-execute` 是 waterfall，返回 `{content}` 会替换模型输入 | 永远透传 `next()` 原值 | 规则提炼有误时，模型会基于错误信息推理 |
| 5 | `/mem/archive` 传 `profile: 'default'` | 服务端默认 `human` | 插件写进 `default_dayu_mem.tdb`，GUI 和评测读 `human_dayu_mem.tdb`，看起来「归档成功但查不到」 |

### 修掉的一个内核 bug

`crates/dayu-serve/src/layout.rs` 的八叉树 `insert` 没有深度上限。

**触发条件**：两个 embedding 完全相同的球（比如同一条消息被归档两次），
随机投影后坐标完全重合 → `octant()` 用 `>=` 判定 → 永远落同一子节点 →
`half` 减半到浮点下溢、`child_center` 不再变化 → 无限递归。

**表现**：`thread 'tokio-rt-worker' has overflowed its stack`，`/graph/snapshot`
请求打崩一个 tokio worker；进程半死，后续请求 `fetch failed`。

**修法**：`MAX_OCTREE_DEPTH = 24`，超限丢弃重合点。丢弃是安全的——
`build_nodes` 对缺失位置有确定性占位坐标（按 `BallId` 哈希），不会让球消失。

**为什么 24 层够**：单位球半径 1，24 层后格边长 ≈ 1.2e-7，远小于任何视觉差异；
更深的点必然是重合点或超出 f64 分辨率。

回归测试 `coincident_points_do_not_overflow` 锁死这个场景。

### 已完成（原「待做」）

| 项 | 说明 |
|:--|:--|
| 工具结果提炼 | `digest.ts` + `tools/post-execute`，3 轮从 187 球降到 11 球 |
| 模型回答过滤 | `extractText` 只取 `type: 'text'`，`reasoning` 不入库 |

### 待做

| 项 | 优先级 | 说明 |
|:--|:--|:--|
| 注入文案调整 | 低 | 模型会把注入内容误认为来自 `AGENTS.md` |
| 球数增长监控 | 中 | 需要量化「一轮对话产生多少球算正常」；现在 3 轮 11 球 |
