/**
 * 插件与 dsh 之间**唯一**的接口面。
 *
 * 为什么自己定义而不 import `@deepseek-ai/dsh-agent`：
 * 1. 运行时零 dsh 依赖——插件可以被任意宿主（dsh / pi / 自研）加载
 * 2. 测试不需要装 dsh 的整棵依赖树
 * 3. dsh 的类型改字段时，编译期在这里报错，而不是在插件逻辑里报错
 *
 * 这些形状来自 dsh 0.1.5-rc.2 的实际源码，字段是**子集**：
 * 只声明插件真正读的，多声明一个字段就多一处会漂移的耦合。
 *
 * | 事实 | 来源 |
 * |:--|:--|
 * | `session/event` 是 `(session, event)` 两个参数 | `packages/core/session/src/index.ts:134` |
 * | `event = { type, seq, time, data }` | `packages/core/session/src/types.ts:396` |
 * | `user/message` 的 `data` 就是 `UserMessage` | `packages/core/session/src/types.ts:244` |
 * | `UserMessage = { id, role, content: Block[], source }` | `packages/llm/llm/src/message.ts:142` |
 * | `pre-step` 入参含 `{ agent, messages, turn, step, signal }` | `packages/core/agent/src/runtime-types.ts:238` |
 * | `PreStepDecision` 只有 `reject` / `enter` 两种 | `packages/core/agent/src/runtime-types.ts:56` |
 */

/**
 * 插件从 `session/event` 归档的两种事件。
 *
 * `tool/result` **不在**这里——工具结果由 `tools/post-execute` 提炼后归档
 * （见 `digest.ts`）。两边都归档会让同一次调用产生两条记忆。
 */
export type SurfaceEventType = 'user/message' | 'assistant/message'

/** 一条会话事件的形状（只保留插件读取的字段） */
export interface SessionEventLike {
  type: string
  seq: number
  time: number
  data: unknown
}

/** 会话对象（插件只读 `id`） */
export interface SessionLike {
  id: string
}

/** 插件要归档的内容 */
export interface TurnPayload {
  role: 'user' | 'assistant' | 'tool'
  content: string
  sessionId: string
  /** 事件序号，做溯源元数据；大禹不靠它检索 */
  turnIdx: number
}

/**
 * `agent/pre-step` 的 decision。
 *
 * dsh 只有两种：`reject` 拒绝本轮，`enter` 带着消息进入模型调用。
 * 没有 `continue` —— 想「不改」就把 `next()` 的返回值原样返回。
 */
export interface PreStepDecisionLike {
  kind: 'enter' | 'reject'
  messages: unknown[]
}

/** `agent/pre-step` 的入参（只保留插件读取的字段） */
export interface PreStepArgs {
  agent: unknown
  messages: unknown[]
  turn: number
  step: number
  signal: { aborted: boolean }
}

/**
 * 工具定义（`ctx.tools.register` 接受的形状）。
 *
 * 与 `@deepseek-ai/dsh-tools` 的 `ToolDefinition` 是**结构子集**：
 * dsh 那边还有 `finalizeContent` / `presentCall` / `presentResult` /
 * `isConcurrencySafe` / `timeoutMs`，插件一个都不用。
 *
 * `parameters` 是 JSON Schema 对象根（dsh 的 `defineTool` 会编译
 * `ParameterSchemaSpec`，手写这个形状时直接用编译后的结果）。
 */
export interface ToolDefinitionLike {
  name: string
  /** 给模型看的描述 */
  description: string
  parameters: {
    type: 'object'
    additionalProperties?: boolean
    required?: readonly string[]
    properties: Record<string, unknown>
  }
  output: {
    schema: Record<string, unknown>
    render(args: unknown, value: unknown): TextBlock[]
  }
  execute(args: unknown, exec: unknown): Promise<unknown>
}

/**
 * Cordis 插件上下文的最小面。
 *
 * `on` 的返回类型故意是 `void`：Cordis 的 `ctx.on` 返回 disposer，
 * 插件不用它（生命周期跟随 ctx），所以不声明。
 */
/**
 * `agent/created` 的 payload（dsh `runtime-types.ts:291`）。
 *
 * 只声明用得到的字段——`agent` 对象整个不用，`signal` 也不读。
 * 结构子集在 TS 里是安全的：宿主多传字段不影响。
 */
export interface AgentCreatedPayload {
  /** dsh `runtime-types.ts:152` 的 `SessionStartSource` */
  source: 'startup' | 'resume' | 'clear' | 'compact'
}

export interface ContextLike {
  on(event: 'agent/pre-step', handler: PreStepHandler): void
  on(
    event: 'session/event',
    handler: (session: SessionLike, event: SessionEventLike) => void,
  ): void
  on(
    event: 'tools/post-execute',
    handler: PostToolHandler,
  ): void
  on(event: 'agent/turn-stopping', handler: () => void | Promise<void>): void
  /**
   * agent 创建（dsh 0.2.x）。0.1.x 的 `agent/session-start` 已不存在。
   *
   * `source` 区分四种来源：`startup` / `resume` / `clear` / `compact`。
   * `compact` 是上下文压缩后重建 agent，用户这一轮的问题没变，
   * 不该重新做健康检查与播种。
   */
  on(
    event: 'agent/created',
    handler: (payload: AgentCreatedPayload) => void | Promise<void>,
  ): void
  /**
   * 工具注册表。宿主不提供时（老版本 dsh / 其他宿主）工具不注册，
   * 其余钩子照常工作——`dayu_remember` 是增强，不是必需。
   *
   * 不要用 `ctx.tools !== undefined` 判空：cordis 的 Context 是 Proxy，
   * 没在 `inject` 里声明的服务属性一读就抛（cannot get property "tools"
   * without inject），防御写法反而先炸。用 `inject` 声明。
   */
  tools?: {
    register(definition: ToolDefinitionLike): void
  }
  /**
   * 声明式服务注入（cordis）。
   *
   * 第二个参数只在声明的服务可用时执行，天然就是可选的。
   * 宿主不实现这个方法时（测试替身、其他宿主）工具注册被跳过。
   */
  inject?(services: readonly string[], callback: (ctx: ContextLike) => void): void
  logger?: {
    warn?: (msg: string) => void
    info?: (msg: string) => void
  }
}

export type PostToolHandler = (
  exec: ToolExecutionLike,
  result: ToolResultLike,
  next: () => Promise<PostToolDecisionLike>,
) => Promise<PostToolDecisionLike>

export type PreStepHandler = (
  args: PreStepArgs,
  next: () => Promise<PreStepDecisionLike>,
) => Promise<PreStepDecisionLike>

/** `tools/post-execute` 的执行上下文（只保留插件读取的字段） */
export interface ToolExecutionLike {
  /** 工具名，如 `read` / `bash` / `grep` */
  name: string
  /** 已解析的参数对象 */
  arguments: unknown
  /** 调用方 agent（取会话 id 用） */
  agent?: { session?: { id?: string } }
}

/** `tools/post-execute` 的结果（只保留插件读取的字段） */
export interface ToolResultLike {
  /** 模型看到的内容块 */
  content: readonly { type?: string; text?: string }[]
  /** 结构化返回值 */
  value?: unknown
  /** 是否失败 */
  isError: boolean
  /** 失败信息 */
  error?: { message?: string; code?: string }
}

/**
 * `tools/post-execute` 的决策。
 *
 * 插件**只观察**，不改模型看到的内容：规则提炼一旦有误，
 * 改 content 会让模型基于错误信息推理。所以永远返回 `next()` 的原值。
 */
export type PostToolDecisionLike =
  | { kind: 'accept'; content?: unknown[]; value?: unknown; additionalContexts?: unknown[] }
  | { kind: 'block'; feedback: unknown[]; additionalContexts?: unknown[] }

/** 一条内容块。dsh 的 `ContentBlock` 有很多种，插件只产文本。 */
export interface TextBlock {
  type: 'text'
  text: string
}

/**
 * 注入消息，形状对齐 dsh 的 `UserMessage`。
 *
 * `source.kind === 'plugin'` 是 dsh 区分「系统插的」与「用户说的」的唯一标记；
 * `form: 'recall'` 让 GUI 把这条消息渲染成「回忆」而不是「用户输入」。
 */
export interface PluginMessage {
  id: string
  role: 'user'
  content: TextBlock[]
  source: { kind: `plugin:${string}` }
}

/**
 * 构造一条插件注入消息。
 *
 * 不 import dsh 的 `createUserMessage`：那会把插件钉死在 dsh 的依赖树上。
 * 这里手工构造同样的形状——`id` 用 `crypto.randomUUID()`，
 * dsh 只要求它在一个会话内唯一。
 */
export function createPluginMessage(plugin: string, content: string): PluginMessage {
  return {
    id: globalThis.crypto.randomUUID(),
    role: 'user',
    content: [{ type: 'text', text: content }],
    source: { kind: `plugin:${plugin}` },
  }
}
