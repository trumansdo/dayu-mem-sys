/**
 * 假的 Cordis 上下文。
 *
 * 目的：**从插件代码外部**驱动插件——插件只暴露 `apply(ctx, config)`，
 * 测试就构造一个假 ctx、注册完监听器后手动 `emit` 事件，
 * 断言插件产出的 `PreStepDecision` / 归档请求。
 *
 * 这样不需要启动 dsh、不需要 LLM key、不需要真实终端。
 */

import type {
  ContextLike,
  PostToolDecisionLike,
  PostToolHandler,
  PreStepArgs,
  PreStepDecisionLike,
  PreStepHandler,
  SessionEventLike,
  ToolDefinitionLike,
  ToolExecutionLike,
  ToolResultLike,
} from '../../src/types.ts'

type AnyHandler = (...args: never[]) => unknown

export class FakeContext implements ContextLike {
  /** 事件名 → 已注册的监听器（保持注册顺序） */
  readonly handlers = new Map<string, AnyHandler[]>()
  /** 插件写进 `ctx.logger.warn` 的内容 */
  readonly warnings: string[] = []
  /** 插件注册的工具（名 → 定义） */
  readonly registeredTools = new Map<string, ToolDefinitionLike>()

  /** 模拟 `ctx.tools`：注册表存下定义，测试直接调 `execute` */
  readonly tools = {
    register: (definition: ToolDefinitionLike): void => {
      this.registeredTools.set(definition.name, definition)
    },
  }

  readonly logger = {
    warn: (msg: string): void => {
      this.warnings.push(msg)
    },
    info: (): void => {},
  }

  on(event: string, handler: AnyHandler): void {
    const list = this.handlers.get(event) ?? []
    list.push(handler)
    this.handlers.set(event, list)
  }

  /**
   * 假的 `ctx.inject`。
   *
   * 真实 cordis 里它声明依赖，服务可用时才执行回调。假 ctx 里 `tools`
   * 总是存在，所以只要声明里包含 `tools` 就立即回调。
   */
  inject(services: readonly string[], callback: (ctx: FakeContext) => void): void {
    if (!services.includes('tools')) return
    // 模拟老版本 dsh：`tools` 被删掉时不该回调
    if (this.tools === undefined) return
    callback(this)
  }

  /** 某事件是否注册了监听器 */
  has(event: string): boolean {
    return (this.handlers.get(event)?.length ?? 0) > 0
  }

  /** 触发所有该事件的监听器（`session/event`、`agent/turn-stopping` 用） */
  async emit(event: string, ...args: unknown[]): Promise<void> {
    for (const h of this.handlers.get(event) ?? []) {
      await (h as (...a: unknown[]) => unknown)(...args)
    }
  }

  /**
   * 触发 `tools/post-execute` 并返回插件产出的 decision。
   *
   * 和 `emitPreStep` 一样只允许一个监听器——多个插件叠加时的顺序由 Cordis 决定，
   * 测试里同时挂多个会掩盖「谁改了 content」。
   */
  async emitPostTool(
    exec: ToolExecutionLike,
    result: ToolResultLike,
    next: () => Promise<PostToolDecisionLike>,
  ): Promise<PostToolDecisionLike> {
    const list = this.handlers.get('tools/post-execute') ?? []
    if (list.length !== 1) {
      throw new Error(`tools/post-execute 监听器数量应为 1，实际 ${list.length}`)
    }
    return (list[0] as PostToolHandler)(exec, result, next)
  }

  /**
   * 触发 `agent/pre-step` 并返回插件产出的 decision。
   *
   * 只允许一个监听器：插件之间叠加注入的顺序在真实 dsh 里由 Cordis 决定，
   * 测试里同时挂多个会掩盖「谁改了 messages」的问题。
   */
  async emitPreStep(
    args: PreStepArgs,
    next: () => Promise<PreStepDecisionLike>,
  ): Promise<PreStepDecisionLike> {
    const list = this.handlers.get('agent/pre-step') ?? []
    if (list.length !== 1) {
      throw new Error(`agent/pre-step 监听器数量应为 1，实际 ${list.length}`)
    }
    return (list[0] as PreStepHandler)(args, next)
  }
}

/**
 * 造一条 surface 事件。
 *
 * 形状对齐真实 dsh：`data` 就是消息本体，
 * `content` 是 `ContentBlock[]`，`source` 区分真人输入与插件注入。
 */
export function surfaceEvent(
  type: 'user/message' | 'assistant/message' | 'tool/result',
  content: string,
  seq = 1,
  sourceKind: 'user' | 'plugin' = 'user',
): SessionEventLike {
  const source = sourceKind === 'user'
    ? { kind: 'user' as const }
    : { kind: 'plugin' as const, plugin: 'other' }
  const message = {
    id: `m-${seq}`,
    role: type === 'assistant/message' ? 'assistant' : 'user',
    content: [{ type: 'text', text: content }],
    source,
  }
  // 真实 dsh：`user/message` 的 data 就是消息本体；
  // assistant / tool 的 data 是 `{ turn, step, message }`。
  const data = type === 'user/message'
    ? message
    : { turn: 1, step: 1, message }
  return { type, seq, time: 1_700_000_000_000, data }
}

/** 造一条插件注入的 `user/message`（不该被归档） */
export function pluginSurfaceEvent(content: string, seq = 1): SessionEventLike {
  return surfaceEvent('user/message', content, seq, 'plugin')
}

/** 造一条 `agent/pre-step` 的入参 */
export function preStepArgs(turn = 1, step = 1, events: SessionEventLike[] = []): PreStepArgs {
  return {
    agent: { session: { events } },
    turn,
    step,
    signal: { aborted: false },
  }
}

/** 造一条 `agent/pre-step` 的 decision（模拟 `next()` 的返回值） */
export function decisionWithUser(content: string): PreStepDecisionLike {
  return {
    kind: 'enter',
    messages: [{
      id: 'm-user-1',
      role: 'user',
      content: [{ type: 'text', text: content }],
      source: { kind: 'user' },
    }],
  }
}

/** 假会话对象 */
export function fakeSession(id = 's1'): { id: string } {
  return { id }
}
