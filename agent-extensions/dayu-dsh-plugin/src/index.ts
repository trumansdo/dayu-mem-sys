/**
 * 插件入口。
 *
 * 三个职责，各自对应一个 dsh 钩子：
 *
 * | 钩子 | 职责 |
 * |:--|:--|
 * | `agent/pre-step` | 本轮第一步召回，把注入文本插进 `decision.messages` |
 * | `session/event` | 三种 surface 事件 → 归档队列 |
 * | `agent/created` | 健康检查，服务不在则本会话静默降级 |
 * | `ctx.tools.register` | 注册 `dayu_remember`，让模型自己决定「这段值得记」 |
 *
 * **不做的事**（见 `docs/15-dsh插件嵌入方案.md` 第十节）：
 * 不切分文本、不过滤噪音、不拼注入文案、不管理 dayu-serve 进程。
 *
 * # `dayu_remember`
 *
 * 自动归档把每轮对话送进队列，模型无从选择。`dayu_remember` 补上另一半：
 * 模型读到长文档、发现约定、被用户要求「记住这个」时，主动写一条记忆。
 *
 * 设计意图（用户 2026-12-02）：
 *
 * > 大禹做的是记忆演进，不是 RAG 长文本存储。长文本应该由 AI 自己塞一条
 * > 指向内容的记忆，后面它能在对话中自行回忆起「那长文本在哪」。
 *
 * 典型用法：模型读到一份 3 万字的规格文档后，不把全文送进 `/mem/archive`
 * （会被切分器判为「不是一件事」而丢弃），而是调用：
 *
 * ```ts
 * await ctx.tools.dayu_remember({
 *   content: 'memory-core-eval 对接规格在 test/scenarios/memory-core-eval.md，
 *             规定了 /mem/archive_batch 的请求体、错误码、超时约定',
 * })
 * ```
 *
 * 实现见 `remember.ts`。
 */

import { appendFileSync } from 'node:fs'
import { DayuClient } from './client.ts'
import type { ArchiveTurn } from './client.ts'
import { ArchiveQueue } from './queue.ts'
import { digest, renderDigest } from './digest.ts'
import { createRememberTool } from './remember.ts'
import { createPluginMessage } from './types.ts'
import type {
  ContextLike,
  PostToolDecisionLike,
  PreStepArgs,
  PreStepDecisionLike,
  SessionEventLike,
  SessionLike,
  SurfaceEventType,
  ToolExecutionLike,
  ToolResultLike,
  TurnPayload,
} from './types.ts'

/** Cordis 插件名，用于加载器诊断与 `source.plugin` 标记 */
export const name = 'dayu-memory'

/** 依赖的 Cordis 服务 */
export const inject = ['agents']

export interface Config {
  /** dayu-serve 地址 */
  baseUrl: string
  /** 召回条数，默认 5 */
  topK?: number
  /** 单次 HTTP 超时，默认 3000ms */
  timeoutMs?: number
  /** 归档队列上限，默认 64 */
  queueLimit?: number
  /** `agent/turn-stopping` 冲刷超时，默认 2000ms */
  flushMs?: number
  /** 调试日志文件路径。仅在 `DAYU_DEBUG=1` 时写入。 */
  debugLog?: string
}

const SURFACE: ReadonlySet<string> = new Set<SurfaceEventType>([
  'user/message',
  'assistant/message',
])

/**
 * 从 surface 事件里抽归档内容。
 *
 * 三种事件的 `data` 形状不同（user/assistant 是消息、tool 是结果），
 * 但插件只需要「一段文本 + 角色」。抽不出来就跳过——
 * 宁可少归档，也不要写进一条空内容。
 */
export function toTurnPayload(event: SessionEventLike, sessionId: string): TurnPayload | undefined {
  if (!SURFACE.has(event.type)) return undefined

  // 三种事件的 `data` 形状不同：
  // - `user/message`：data 就是 UserMessage
  // - `assistant/message`：data = { turn, step, message, usage? }
  // - `tool/result`：data = { turn, step, message, error?, meta? }
  const outer = event.data as Record<string, unknown> | undefined
  if (outer === undefined || outer === null) return undefined
  const data = event.type === 'user/message'
    ? outer
    : (outer.message as Record<string, unknown> | undefined)
  if (data === undefined || data === null) return undefined

  // 只归档真人输入：`source.kind === 'plugin'` 是别的插件插的上下文（含本插件自己的回忆），
  // 归档它会让记忆自我繁殖。
  const source = data.source as Record<string, unknown> | undefined
  if (event.type === 'user/message' && source?.kind !== 'user') return undefined

  const content = extractText(data)
  if (content.length === 0) return undefined

  const role = event.type === 'user/message' ? 'user' : 'assistant'

  return {
    role,
    content,
    sessionId,
    // `seq` 是会话内单调序号，做 `turn_idx` 的稳定代理。
    // 大禹不靠它做检索，只作为 `Content.source` 的溯源元数据。
    turnIdx: event.seq,
  }
}

/**
 * 从消息体里取文本。
 *
 * dsh 的 `content` 是 `ContentBlock[]`。只取 `type: 'text'`：
 * - `reasoning` 块也有 `text` 字段，但那是思考过程——每轮重新生成，
 *   归档它会让记忆里塞满「我需要先看看这个文件」这类噪音
 * - `tool-call` / `tool-result` 块是结构化的，由 `tools/post-execute` 提炼后归档
 *
 * 一个纯 `tool-call` 的 assistant 消息没有任何 text 块，返回空串——
 * 调用方据此跳过归档。**不要**退回 `JSON.stringify`：那会把整个
 * content 数组（含 reasoning）原样存进去。
 */
function extractText(data: Record<string, unknown>): string {
  const raw = data.content
  if (typeof raw === 'string') return raw.trim()
  if (!Array.isArray(raw)) {
    // 兜底：`text` 字段（少数事件直接给字符串）
    const t = data.text
    return typeof t === 'string' ? t.trim() : ''
  }
  const parts: string[] = []
  for (const block of raw) {
    if (typeof block === 'string') {
      parts.push(block)
      continue
    }
    if (block === null || typeof block !== 'object') continue
    const b = block as Record<string, unknown>
    // 只取 `type: 'text'`：`reasoning` 块也是 `text` 字段，
    // 但思考过程不是记忆——它每轮都重新生成，且噪音极大。
    if (b.type === 'text' && typeof b.text === 'string') {
      parts.push(b.text)
    }
  }
  return parts.join('\n').trim()
}

/**
 * dsh 会往 user 消息里追加的框架包裹
 *
 * 第一轮（有时每轮）宿主把技能目录、环境提示这些拼到用户消息尾部，
 * 它们不是用户说的话。不剥掉的话，整段会被当成查询去算嵌入：
 * 实测第一轮 `/mem/inject` 的请求体是 7284 字节，其中绝大部分是技能清单。
 */
const ENVELOPE_PATTERNS: readonly RegExp[] = [
  /<system-reminder>[\s\S]*?<\/system-reminder>/g,
  /<available_skills>[\s\S]*?<\/available_skills>/g,
  /<environment_context>[\s\S]*?<\/environment_context>/g,
]

/** 剥掉宿主追加的框架包裹，只留用户真正说的话 */
export function stripEnvelopes(text: string): string {
  let out = text
  for (const re of ENVELOPE_PATTERNS) out = out.replace(re, '')
  return out.trim()
}

/** 从 `decision.messages` 里取本轮最后一条用户消息的文本 */
export function lastUserText(decision: PreStepDecisionLike): string | undefined {
  for (let i = decision.messages.length - 1; i >= 0; i -= 1) {
    const m = decision.messages[i] as Record<string, unknown> | undefined
    if (m === undefined || m === null) continue
    if (m.role !== 'user') continue
    // 插件自己插的消息不该当查询
    const source = m.source as Record<string, unknown> | undefined
    if (source?.kind === 'plugin') continue
    // 剥完是空的就跳过——不注入比注入一堆技能清单好
    const text = stripEnvelopes(extractText(m))
    if (text.length > 0) return text
  }
  return undefined
}

/**
 * 注册插件。
 *
 * @param ctx Cordis 插件上下文，监听器随它一起销毁
 * @param config 已校验的配置
 */
export function apply(ctx: ContextLike, config: Config): void {
  // 调试开关：`DAYU_DEBUG=1` + `config.debugLog` 指向文件时，
  // 把加载与钩子触发写进去——dsh 的 loader 不把插件日志转发到 stderr。
  const debugLog = config.debugLog
  const dbg = (msg: string): void => {
    if (process.env.DAYU_DEBUG !== '1' || debugLog === undefined) return
    try {
      appendFileSync(debugLog, `${new Date().toISOString()} ${msg}\n`)
    } catch {
      /* 调试失败不影响主流程 */
    }
  }
  dbg(`apply 被调用，baseUrl=${config.baseUrl}`)
  const topK = config.topK ?? 5
  const timeoutMs = config.timeoutMs ?? 3000
  const queueLimit = config.queueLimit ?? 64
  const flushMs = config.flushMs ?? 2000

  const client = new DayuClient(config.baseUrl, timeoutMs)
  const queue = new ArchiveQueue(
    client,
    queueLimit,
    (e) => {
      dbg(`归档失败已丢弃：${String(e)}`)
      ctx.logger?.warn?.(`dayu-memory: 归档失败已丢弃：${String(e)}`)
    },
    dbg,
  )

  /** 本轮召回结果，按 turn 缓存——`step > 1` 不重复召回 */
  const recallCache = new Map<number, string>()
  /** 最近一次见到的会话 id（`tools/post-execute` 用它做归档归属） */
  let sessionId = 'unknown'
  /** 服务不可用时置 false，本会话不再尝试注入（归档仍然尝试） */
  let injectionEnabled = true

  /**
   * 当前轮累积的分段。
   *
   * 一轮 = 从这次用户输入到下次用户输入之间的全部内容：用户说的话、AI 的回答、
   * 工具跑出来的结果。它们在时间上是连续的一件事，拆成多条归档会让同一次交互
   * 在库里变成 3–5 个独立记忆，语义链断掉——召回时命中「工具输出」那一条，
   * 却看不到当时用户在问什么。
   *
   * 语义切分是 dayu 内部的事（按句子边界与主题偏移切），入口不再拆。
   */
  let turnParts: ArchiveTurn[] = []
  let turnIndex = 0
  /** `flushTurn` 被调用的次数。与 turnIndex 不相等就说明一轮被拆成了多次提交。 */
  let flushCount = 0

  /** 把累积的一轮整条入队，然后清空 */
  const flushTurn = (): void => {
    if (turnParts.length === 0) return
    // 用内容指纹区分「同一份被重复提交」和「两轮刚好长度相同」。
    // 定位重复归档时，长度一样不算证据，字节一样才算。
    const body = JSON.stringify(turnParts)
    let h = 0
    for (let i = 0; i < body.length; i += 1) {
      h = (h * 31 + body.charCodeAt(i)) | 0
    }
    flushCount += 1
    dbg(
      `  归档整轮 #${turnIndex}：${turnParts.length} 段 ` +
      `${body.length}B hash=${h.toString(16)} flush#${flushCount}`,
    )
    // 一次请求发整轮，但每条带自己的 role——服务端按角色分开建球。
    queue.push(turnParts)
    turnParts = []
  }

  // dsh 0.2.x 把「会话启动」并进了「agent 创建」。`source` 四种来源里
  // `compact` 是上下文压缩后重建 agent——用户这一轮的问题没变，
  // 上一轮的注入还在 messages 里，重新做健康检查只是白花一次往返。
  ctx.on('agent/created', async (payload) => {
    if (payload.source === 'compact') return
    injectionEnabled = await client.health()
    if (!injectionEnabled) {
      ctx.logger?.warn?.(`dayu-memory: ${config.baseUrl} 不可用，本会话不注入记忆`)
    }
  })

  // `dayu_remember`：让模型自己决定「这段值得记」。
  // 与钩子共用同一个 `client`（同一个链路 id），`sessionId` 用 getter
  // 而不是值——`session/event` 可能在注册之后才第一次触发。
  //
  // 必须走 `ctx.inject`：cordis 的 Context 是 Proxy，没在 inject 里
  // 声明的服务属性**一读就抛**（cannot get property "tools" without inject），
  // 所以 `ctx.tools !== undefined` 这种防御写法反而会先炸。
  // `inject` 的第二个参数是回调，服务可用时才执行，天然就是可选的。
  ctx.inject(['tools'], (ctx) => {
    ctx.tools.register(createRememberTool(client, () => sessionId))
    dbg('已注册 dayu_remember 工具')
  })

  // 本轮是否已经注入过。`recallCache` 只挡住了重复召回，注入在 if 外面，
  // 每个 step 都会插一遍——实测一轮最多插 123 次同样的记忆块。
  const injectedTurns = new Set<number>()

  ctx.on('agent/pre-step', async (args: PreStepArgs, next: () => Promise<PreStepDecisionLike>) => {
    const decision = await next()
    if (decision.kind === 'reject' || args.signal.aborted) return decision
    if (!injectionEnabled) return decision

    // 只在本轮第一步召回：后续 step 是工具调用回环，query 没变
    dbg(`pre-step: turn=${args.turn} step=${args.step}`)
    if (args.step === 1) {
      const query = lastUserText(decision)
      if (query !== undefined) {
        try {
          const { text } = await client.inject(query, topK)
          if (text.length > 0) recallCache.set(args.turn, text)
        } catch (e) {
          // 召回失败不影响对话：本轮不注入，下一轮再试
          ctx.logger?.warn?.(`dayu-memory: 召回失败，本轮不注入：${String(e)}`)
          return decision
        }
      }
    }

    // 一轮只注入一次。工具回环会反复触发 pre-step，每次都插一遍就是
    // 把同一段记忆复读给模型看——`docs/15` §3.3 的「本轮非第一步：用缓存，
    // 不重复注入」。
    if (injectedTurns.has(args.turn)) return decision
    const text = recallCache.get(args.turn)
    if (text === undefined) return decision
    injectedTurns.add(args.turn)

    // 插在 messages 前面：记忆作背景，当前用户输入在最后
    return {
      ...decision,
      messages: [createPluginMessage(name, text), ...decision.messages],
    }
  })

  ctx.on('session/event', (session: SessionLike, event: SessionEventLike) => {
    sessionId = session.id
    dbg(`session/event: ${event.type} session=${session.id}`)
    const payload = toTurnPayload(event, session.id)
    if (payload === undefined) {
      dbg(`  跳过：role=${event.type} 无文本或非真人输入`)
      return
    }
    if (payload.role === 'user') {
      // 新的一轮开始：上一轮先落盘，再开新轮。
      // 同时清掉链路 id，让服务端为这轮重新生成一个
      //（响应头回传后 `captureTrace` 记下）。
      flushTurn()
      turnIndex += 1
      client.resetTrace()
    }
    turnParts.push({
      content: payload.content,
      role: payload.role,
      session_id: sessionId,
      turn_idx: turnIndex,
    })
  })

  /**
   * 工具结果：提炼后归档。
   *
   * **只观察，不改模型看到的内容**。`tools/post-execute` 是 waterfall，
   * 返回 `{ content }` 会替换模型看到的工具结果——规则提炼一旦有误，
   * 模型就基于错误信息推理。所以这里永远把 `next()` 的原值透传回去。
   */
  ctx.on('tools/post-execute', async (
    exec: ToolExecutionLike,
    result: ToolResultLike,
    next: () => Promise<PostToolDecisionLike>,
  ): Promise<PostToolDecisionLike> => {
    const decision = await next()
    try {
      const d = digest({
        name: exec.name,
        args: exec.arguments,
        content: result.content,
        value: result.value,
        isError: result.isError,
        error: result.error,
      })
      if (d !== undefined) {
        const text = renderDigest(d)
        dbg(`  工具提炼：${text}`)
        // 追加到当前轮，不单独入队——它属于这一轮发生的事。
        // 带上工具名，否则多条 tool 消息在库里长得一模一样。
        turnParts.push({
          content: `[${exec.name}] ${text}`,
          role: 'tool',
          session_id: sessionId,
          turn_idx: turnIndex,
        })
      }
    } catch (e) {
      // 提炼失败不影响工具结果——记一笔就走
      ctx.logger?.warn?.(`dayu-memory: 工具提炼失败：${String(e)}`)
    }
    return decision
  })

  ctx.on('agent/turn-stopping', async () => {
    dbg(`turn-stopping: 本轮 ${turnParts.length} 段，队列 ${queue.size}`)
    recallCache.clear()
    injectedTurns.clear()
    // 一轮结束才落盘：这是「整轮一条」的收口点
    flushTurn()
    await queue.flush(flushMs)
    dbg(`turn-stopping: 冲刷完成，剩余 ${queue.size}`)
  })
}
