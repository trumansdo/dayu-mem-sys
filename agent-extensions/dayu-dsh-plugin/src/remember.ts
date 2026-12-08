/**
 * `dayu_remember` —— 让模型自己决定「这段值得记」。
 *
 * 自动归档（`session/event`）捞的是「这一轮说了什么」，模型无从选择。
 * 这个工具补上另一半：模型读到一份长文档、发现一条约定、被用户要求
 * 「记住这个」时，主动写一条记忆。
 *
 * # 为什么不是把长文本塞进去
 *
 * 大禹做的是记忆演进，不是 RAG 长文本存储。3 万字的规格文档送进
 * `/mem/archive` 会被切分器判成「不是一件事」而丢弃，或者切出几十个
 * 碎片互相竞争。正确做法是写一条**指向内容**的记忆：
 *
 * ```ts
 * dayu_remember({
 *   content: 'memory-core-eval 的对接规格在 test/scenarios/memory-core-eval.md，' +
 *            '规定了 /mem/archive_batch 的请求体、错误码、超时约定',
 * })
 * ```
 *
 * 下次对话问到「archive_batch 怎么传」，召回的是这一条，模型据此去读文件。
 *
 * # 为什么不 import `@deepseek-ai/dsh-tools`
 *
 * 与 `types.ts` 同一条理由：插件运行时零 dsh 依赖，可被任意宿主加载。
 * `defineTool` 在这里做的事只有两件——编译 JSON Schema、校验参数。
 * 参数只有一个字符串，手写校验比引入整棵依赖树便宜。
 */

import type { DayuClient } from './client.ts'
import type { TextBlock, ToolDefinitionLike } from './types.ts'

/** 工具名。模型看到的就是这个字符串。 */
export const REMEMBER_TOOL_NAME = 'dayu_remember'

/**
 * 给模型看的描述。
 *
 * 三条约束按重要性排序：**自包含** > **单件事** > **指向而非复制**。
 * 前两条决定这条记忆将来能不能被召回，第三条决定它会不会被切分器丢掉。
 */
const DESCRIPTION = `把一条内容写入长期记忆，下次对话会自动召回。

content 的要求：
1. 自包含——脱离当前上下文也能读懂。不要出现「这个」「刚才那个」「上面说的」，把主语写全。
2. 一条只说一件事。两件事写两条，合并会让召回时只能命中其中一件。
3. 长文档不要复制全文，写一句能定位它的摘要（文件名 + 它规定了什么），原文留在磁盘上。

典型场景：用户说「记住这个」、你发现了一条以后还会用到的约定、你读完长文档需要留下回源指针。`

/** 单条内容上限。超过说明不是在「记一件事」，而是在塞文档。 */
export const MAX_CONTENT_CHARS = 2000

/** `dayu_remember` 的输出值 */
export interface RememberValue {
  ok: boolean
  /** 失败原因，`ok === true` 时省略 */
  reason?: string
}

/**
 * 构造工具定义。
 *
 * `client` 由 `apply()` 传入——工具与钩子共用同一个 HTTP 客户端，
 * 因此共用同一个链路 id（服务端能把「记住」和这一轮的召回串起来）。
 */
export function createRememberTool(
  client: DayuClient,
  sessionId: () => string,
): ToolDefinitionLike {
  return {
    name: REMEMBER_TOOL_NAME,
    description: DESCRIPTION,
    parameters: {
      type: 'object',
      additionalProperties: false,
      required: ['content'],
      properties: {
        content: {
          type: 'string',
          description: '要记住的内容。自包含、单件事、长文档写摘要而非全文。',
        },
      },
    },
    output: {
      schema: {
        type: 'object',
        additionalProperties: false,
        required: ['ok'],
        properties: {
          ok: { type: 'boolean' },
          reason: { type: 'string' },
        },
      },
      render: (_args: unknown, value: RememberValue): TextBlock[] => [
        {
          type: 'text',
          text: value.ok
            ? '已写入长期记忆。'
            : `未能写入长期记忆：${value.reason ?? '未知原因'}。继续对话即可，不影响当前任务。`,
        },
      ],
    },
    async execute(args: unknown): Promise<RememberValue> {
      const content = (args as { content?: unknown } | undefined)?.content
      if (typeof content !== 'string') {
        return { ok: false, reason: 'content 必须是字符串' }
      }
      const trimmed = content.trim()
      if (trimmed.length === 0) {
        return { ok: false, reason: 'content 不能为空' }
      }
      if (trimmed.length > MAX_CONTENT_CHARS) {
        return {
          ok: false,
          reason: `content 超过 ${MAX_CONTENT_CHARS} 字，请写一句能定位原文的摘要，不要复制全文`,
        }
      }

      try {
        // `role: 'tool'` 让这条记忆在 `Content.source` 里可区分于自动归档的对话。
        // `turn_idx: 0` —— 它不属于任何一轮，`session_id` 仍然记下出处。
        await client.archive({
          content: trimmed,
          role: 'tool',
          session_id: sessionId(),
          turn_idx: 0,
        })
        return { ok: true }
      } catch (e) {
        // 记忆服务不可用不该让模型卡住：如实报告，任务继续
        return { ok: false, reason: String(e) }
      }
    },
  }
}
