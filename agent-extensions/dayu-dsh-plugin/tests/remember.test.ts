/**
 * `dayu_remember` 的契约测试。
 *
 * 关注点不是「请求发出去了」，而是三条边界：
 * 1. 空 / 超长内容会不会被拦住（内容要求由工具把关，不指望模型自觉）
 * 2. 服务挂掉时会不会抛错卡住模型（记忆是增强，不是必需）
 * 3. 归档请求的形状对不对（`role: 'tool'` 让这条记忆可区分于自动归档）
 */

import { after, before, describe, it } from 'node:test'
import assert from 'node:assert/strict'

import { DayuClient } from '../src/client.ts'
import { createRememberTool, MAX_CONTENT_CHARS, REMEMBER_TOOL_NAME } from '../src/remember.ts'
import type { RememberValue } from '../src/remember.ts'
import { startMockServer } from './fake/server.ts'
import type { MockServer } from './fake/server.ts'

describe('dayu_remember', () => {
  let server: MockServer
  let client: DayuClient
  let tool: ReturnType<typeof createRememberTool>

  /** 最后一次打到 `path` 的请求体 */
  const lastBody = (path: string): unknown => {
    const hit = [...server.calls].reverse().find(c => c.path === path)
    return hit?.body
  }
  /** 打到 `path` 的请求次数 */
  const countOf = (path: string): number =>
    server.calls.filter(c => c.path === path).length

  before(async () => {
    server = await startMockServer({
      '/mem/archive': () => ({ body: '{"memory_id":"ball_1"}' }),
    })
    client = new DayuClient(server.url, 1000)
    tool = createRememberTool(client, () => 's-remember')
  })

  after(async () => {
    await server.close()
  })

  it('工具名与描述给模型看的信息齐全', () => {
    assert.equal(tool.name, REMEMBER_TOOL_NAME)
    // 描述必须说清「自包含」「单件事」「长文档写摘要」三条要求
    assert.match(tool.description, /自包含/)
    assert.match(tool.description, /一条只说一件事/)
    assert.match(tool.description, /长文档/)
    // content 是唯一必填参数
    assert.deepEqual(tool.parameters.required, ['content'])
    assert.equal(tool.parameters.additionalProperties, false)
  })

  it('正常内容归档成功，role 标为 tool', async () => {
    const value = (await tool.execute({
      content: '构建必须用 ./build.sh，不能直接 cargo',
    }, {})) as RememberValue

    assert.equal(value.ok, true)
    const posted = lastBody('/mem/archive') as {
      turn: { content: string; role: string; session_id: string; turn_idx: number }
    }
    assert.equal(posted.turn.content, '构建必须用 ./build.sh，不能直接 cargo')
    assert.equal(posted.turn.role, 'tool')
    assert.equal(posted.turn.session_id, 's-remember')
    assert.equal(posted.turn.turn_idx, 0)
  })

  it('首尾空白被裁掉', async () => {
    const value = (await tool.execute({
      content: '  前后有空格  \n',
    }, {})) as RememberValue

    assert.equal(value.ok, true)
    const posted = lastBody('/mem/archive') as { turn: { content: string } }
    assert.equal(posted.turn.content, '前后有空格')
  })

  it('空内容被拒绝，不发请求', async () => {
    const before = countOf('/mem/archive')
    const value = (await tool.execute({ content: '   \n\t ' }, {})) as RememberValue

    assert.equal(value.ok, false)
    assert.match(value.reason ?? '', /不能为空/)
    assert.equal(countOf('/mem/archive'), before, '空内容不该发请求')
  })

  it('超长内容被拒绝，提示写摘要', async () => {
    const before = countOf('/mem/archive')
    const value = (await tool.execute({
      content: 'x'.repeat(MAX_CONTENT_CHARS + 1),
    }, {})) as RememberValue

    assert.equal(value.ok, false)
    assert.match(value.reason ?? '', /摘要/)
    assert.equal(countOf('/mem/archive'), before, '超长内容不该发请求')
  })

  it('content 不是字符串时被拒绝', async () => {
    const value = (await tool.execute({ content: 42 }, {})) as RememberValue
    assert.equal(value.ok, false)
    assert.match(value.reason ?? '', /字符串/)
  })

  it('服务不可用时返回 ok:false，不抛错', async () => {
    const dead = new DayuClient('http://127.0.0.1:1', 200)
    const deadTool = createRememberTool(dead, () => 's1')
    const value = (await deadTool.execute({ content: '一条记忆' }, {})) as RememberValue

    assert.equal(value.ok, false)
    assert.ok((value.reason ?? '').length > 0, '失败要给原因')
  })

  it('渲染：成功与失败两种文案', () => {
    const ok = tool.output.render({}, { ok: true })
    assert.equal(ok[0]?.type, 'text')
    assert.match(ok[0]?.text ?? '', /已写入/)

    const bad = tool.output.render({}, { ok: false, reason: '服务超时' })
    assert.match(bad[0]?.text ?? '', /服务超时/)
    // 失败文案必须说明「不影响当前任务」，否则模型会停下来道歉
    assert.match(bad[0]?.text ?? '', /不影响当前任务/)
  })
})
