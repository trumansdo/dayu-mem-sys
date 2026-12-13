/**
 * 插件整体行为测试——**从插件外部驱动**。
 *
 * 每个用例都是：起 mock dayu-serve → 造 fake ctx → `apply(ctx, config)`
 * → `ctx.emit(...)` 触发钩子 → 断言产出（decision / mock 收到的请求）。
 *
 * 不启动 dsh、不需要 LLM key。
 */

import { after, before, describe, it } from 'node:test'
import assert from 'node:assert/strict'

import { apply, lastUserText, name, toTurnPayload } from '../src/index.ts'
import { FakeContext, decisionWithUser, fakeSession, pluginSurfaceEvent, preStepArgs, surfaceEvent } from './fake/ctx.ts'
import { startMockServer } from './fake/server.ts'
import type { MockServer } from './fake/server.ts'

describe('toTurnPayload', () => {
  it('只接受三种 surface 事件', () => {
    assert.equal(toTurnPayload({ type: 'turn/start', seq: 1, time: 0, data: {} }, 's1'), undefined)
    assert.equal(toTurnPayload({ type: 'usage', seq: 1, time: 0, data: {} }, 's1'), undefined)
  })

  it('把事件类型映射到 role', () => {
    const user = toTurnPayload(surfaceEvent('user/message', '你好'), 's1')
    const assistant = toTurnPayload(surfaceEvent('assistant/message', '你好'), 's1')
    assert.equal(user?.role, 'user')
    assert.equal(assistant?.role, 'assistant')
  })

  it('tool/result 不在这里归档——它走 tools/post-execute 提炼', () => {
    // 两边都归档会让同一次调用产生两条记忆
    assert.equal(toTurnPayload(surfaceEvent('tool/result', 'ok'), 's1'), undefined)
  })

  it('空内容不产生归档（宁可少归档，不写空球）', () => {
    assert.equal(toTurnPayload(surfaceEvent('user/message', '   '), 's1'), undefined)
    assert.equal(toTurnPayload({ type: 'user/message', seq: 1, time: 0, data: {} }, 's1'), undefined)
  })

  it('支持数组形态的多段内容', () => {
    const ev = {
      type: 'assistant/message' as const,
      seq: 3,
      time: 0,
      data: { turn: 1, step: 1, message: { content: [{ type: 'text', text: '第一段' }, { type: 'text', text: '第二段' }] } },
    }
    assert.equal(toTurnPayload(ev, 's1')?.content, '第一段\n第二段')
  })
})

describe('lastUserText', () => {
  it('取最后一条非插件用户消息', () => {
    const d = {
      kind: 'continue' as const,
      messages: [
        { role: 'user', content: '第一句' },
        { role: 'assistant', content: '回复' },
        { role: 'user', content: '第二句' },
      ],
    }
    assert.equal(lastUserText(d), '第二句')
  })

  it('跳过插件自己插的消息', () => {
    const d = {
      kind: 'continue' as const,
      messages: [
        { role: 'user', content: '用户真说的' },
        { role: 'user', content: '记忆注入', source: { kind: 'plugin', plugin: 'dayu-memory' } },
      ],
    }
    assert.equal(lastUserText(d), '用户真说的')
  })

  it('没有用户消息时返回 undefined', () => {
    assert.equal(lastUserText({ kind: 'continue', messages: [{ role: 'assistant', content: 'x' }] }), undefined)
  })

  it('剥掉 system-reminder 包裹', () => {
    const d = {
      kind: 'continue' as const,
      messages: [
        {
          role: 'user',
          content:
            '用 dayu_remember 记一条\n<system-reminder>环境信息若干行</system-reminder>',
        },
      ],
    }
    assert.equal(lastUserText(d), '用 dayu_remember 记一条')
  })

  it('剥掉 available_skills 包裹（第一轮技能目录）', () => {
    const d = {
      kind: 'continue' as const,
      messages: [
        {
          role: 'user',
          content: [
            { type: 'text', text: '你还记得我刚才让你记了什么吗' },
            { type: 'text', text: '<available_skills>\n- ast-grep: ...\n- db-tool: ...\n</available_skills>' },
          ],
        },
      ],
    }
    assert.equal(lastUserText(d), '你还记得我刚才让你记了什么吗')
  })

  it('只剩框架包裹时返回 undefined，不拿垃圾去算嵌入', () => {
    const d = {
      kind: 'continue' as const,
      messages: [{ role: 'user', content: '<system-reminder>只有这个</system-reminder>' }],
    }
    assert.equal(lastUserText(d), undefined)
  })
})

describe('apply 的注册面', () => {
  it('注册四个钩子，插件名固定', () => {
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: 'http://127.0.0.1:1' })
    assert.equal(name, 'dayu-memory')
    assert.ok(ctx.has('agent/pre-step'))
    assert.ok(ctx.has('session/event'))
    assert.ok(ctx.has('agent/turn-stopping'))
    assert.ok(ctx.has('agent/created'))
  })
})

describe('apply 的运行时行为', () => {
  let server: MockServer

  before(async () => {
    server = await startMockServer({
      '/admin/health': () => ({ body: '{"status":"ok"}' }),
      '/mem/inject': () => ({
        body: '[记忆] 关于「我喜欢什么语言」，我记得：用户喜欢 Rust',
        headers: { 'x-request-id': 'req-1' },
      }),
      '/mem/archive': () => ({ body: '{"memory_id":"ball_1"}' }),
      '/mem/archive_batch': () => ({ body: '{"memory_ids":["ball_1"]}' }),
    })
  })

  after(async () => {
    await server.close()
  })

  it('pre-step 注入记忆，且插在 messages 前面', async () => {
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })
    await ctx.emit('agent/created', { source: 'startup' })

    const decision = await ctx.emitPreStep(
      preStepArgs(1, 1),
      async () => decisionWithUser('我喜欢什么语言'),
    )

    assert.equal(decision.messages.length, 2, '应注入一条 + 原有用户消息')
    const injected = decision.messages[0] as {
      id: string
      role: string
      content: { type: string; text: string }[]
      source: { kind: string }
    }
    assert.equal(injected.role, 'user')
    // v4 格式禁止裸 `kind: 'plugin'`（会被判为「非 producer-owned」），
    // 正确写法是 `plugin:<插件名>`。
    assert.equal(injected.source.kind, 'plugin:dayu-memory', 'dsh 靠这个区分系统插入与用户输入')
    assert.ok(injected.id.length > 0, 'dsh 要求消息有唯一 id')
    assert.match(injected.content[0].text, /Rust/)

    const last = decision.messages[1] as { content: { type: string; text: string }[] }
    assert.equal(last.content[0].text, '我喜欢什么语言', '用户消息必须仍在最后')
  })

  it('step > 1 不再注入', async () => {
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })
    await ctx.emit('agent/created', { source: 'startup' })

    const before = server.calls.filter(c => c.path === '/mem/inject').length
    // 第 1 步召回并注入
    const d1 = await ctx.emitPreStep(preStepArgs(7, 1), async () => decisionWithUser('查询 A'))
    // 第 2 步同 turn：工具回环，不该再召回，也不该再插一遍
    const d2 = await ctx.emitPreStep(preStepArgs(7, 2), async () => decisionWithUser('查询 A'))
    const after = server.calls.filter(c => c.path === '/mem/inject').length

    assert.equal(after - before, 1, '同一 turn 只应召回一次')
    assert.equal(d1.messages.length, 2, 'step 1 注入')
    assert.equal(d2.messages.length, 1, 'step 2 不注入——同一轮的记忆只插一次')
  })

  it('reject 时不注入', async () => {
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })
    await ctx.emit('agent/created', { source: 'startup' })

    const decision = await ctx.emitPreStep(preStepArgs(1, 1), async () => ({
      kind: 'reject' as const,
      messages: [],
    }))
    assert.equal(decision.messages.length, 0)
  })

  it('一轮归档为一批：user 与 assistant 各自一条，带自己的 role', async () => {
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })
    await ctx.emit('agent/created', { source: 'startup' })

    const before = server.calls.filter(c => c.path === '/mem/archive_batch').length
    await ctx.emit('session/event', fakeSession(), surfaceEvent('user/message', '用户说的', 1))
    await ctx.emit('session/event', fakeSession(), surfaceEvent('assistant/message', '模型答的', 2))
    await ctx.emit('session/event', fakeSession(), surfaceEvent('tool/result', '工具结果', 3))
    await ctx.emit('agent/turn-stopping')

    // 一次请求发整轮（省往返），但每条消息带自己的 role 单独建球——
    // 记忆单元应该是「一条完整的语义」，不是「一轮对话」（`docs/15` §4.1）。
    const batches = server.calls.filter(c => c.path === '/mem/archive_batch').slice(before)
    assert.equal(batches.length, 1, '一轮只发一次批量请求')
    const turns = (batches[0].body as { turns: Array<{ role: string; content: string }> }).turns
    assert.equal(turns.length, 2, 'user + assistant 两条（tool/result 走 digest，不走这里）')
    assert.equal(turns[0].role, 'user')
    assert.equal(turns[0].content, '用户说的')
    assert.equal(turns[1].role, 'assistant')
    assert.equal(turns[1].content, '模型答的')
  })

  it('工具结果经 tools/post-execute 提炼后归档，且不改模型看到的内容', async () => {
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })
    await ctx.emit('agent/created', { source: 'startup' })
    await ctx.emit('session/event', fakeSession(), surfaceEvent('user/message', '看看日志', 1))
    // 先把用户消息冲下去，否则它和工具结果会混在 before 之后
    await ctx.emit('agent/turn-stopping')

    const before = server.calls.filter(c => c.path === '/mem/archive_batch').length
    const original = [{ type: 'text', text: 'line 1\nline 2\nline 3' }]
    const decision = await ctx.emitPostTool(
      { name: 'bash', arguments: { command: 'tail -3 app.log' }, agent: { session: { id: 's1' } } },
      { content: original, value: { exitCode: 0 }, isError: false },
      async () => ({ kind: 'accept' as const }),
    )
    await ctx.emit('agent/turn-stopping')

    // 1) 不改模型看到的内容
    assert.equal(decision.kind, 'accept')
    assert.equal(
      (decision as { content?: unknown }).content,
      undefined,
      '必须透传 next() 的原值，不能替换 content',
    )

    // 2) 归档的是提炼版，不是原文，且归在当前轮这条里
    const batches = server.calls.filter(c => c.path === '/mem/archive_batch').slice(before)
    assert.equal(batches.length, 1)
    const turns = (batches[0].body as { turns: Array<{ role: string; content: string }> }).turns
    const tool = turns.find(t => t.role === 'tool')
    assert.ok(tool !== undefined, 'tool 消息要带 role=tool')
    assert.match(tool.content, /bash：tail -3 app\.log/, '动作要含工具名与关键参数')
    assert.match(tool.content, /3 行/, '结果要含行数特征')
    assert.ok(
      tool.content.length < 250,
      `提炼后必须远短于原文，实际 ${tool.content.length} 字符`,
    )
  })

  it('失败的工具调用也归档——错误是记忆', async () => {
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })
    await ctx.emit('agent/created', { source: 'startup' })
    await ctx.emit('session/event', fakeSession(), surfaceEvent('user/message', '读文件', 1))
    await ctx.emit('agent/turn-stopping')

    const before = server.calls.filter(c => c.path === '/mem/archive_batch').length
    await ctx.emitPostTool(
      { name: 'read', arguments: { path: 'src/config.ts' }, agent: { session: { id: 's1' } } },
      {
        content: [],
        isError: true,
        error: { message: "ENOENT: no such file or directory, open 'src/config.ts'", code: 'ENOENT' },
      },
      async () => ({ kind: 'accept' as const }),
    )
    await ctx.emit('agent/turn-stopping')

    const batches = server.calls.filter(c => c.path === '/mem/archive_batch').slice(before)
    assert.equal(batches.length, 1, '失败必须归档，即使没有输出')
    const turns = (batches[0].body as { turns: Array<{ role: string; content: string }> }).turns
    const tool = turns.find(t => t.role === 'tool')
    assert.ok(tool !== undefined)
    assert.match(tool.content, /ENOENT/)
    assert.match(tool.content, /src\/config\.ts/)
  })

  it('非 surface 事件不归档', async () => {
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })
    await ctx.emit('agent/created', { source: 'startup' })

    const before = server.calls.filter(c => c.path === '/mem/archive_batch').length
    await ctx.emit('session/event', fakeSession(), { type: 'turn/start', seq: 1, time: 0, data: {} })
    await ctx.emit('session/event', fakeSession(), { type: 'assistant/chunk', seq: 2, time: 0, data: {} })
    await ctx.emit('agent/turn-stopping')

    assert.equal(server.calls.filter(c => c.path === '/mem/archive_batch').length, before)
  })

  it('turn-stopping 清空召回缓存', async () => {
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })
    await ctx.emit('agent/created', { source: 'startup' })

    await ctx.emitPreStep(preStepArgs(3, 1), async () => decisionWithUser('查询 B'))
    await ctx.emit('agent/turn-stopping')
    // 同一 turn 号再次出现（真实场景不会，但缓存必须已清）
    const before = server.calls.filter(c => c.path === '/mem/inject').length
    await ctx.emitPreStep(preStepArgs(3, 1), async () => decisionWithUser('查询 B'))
    const after = server.calls.filter(c => c.path === '/mem/inject').length
    assert.equal(after - before, 1, '缓存清空后应重新召回')
  })
})

describe('服务不可用时的降级', () => {
  it('health 失败后不注入，但也不抛错', async () => {
    const server = await startMockServer({})   // 全部 404
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })

    await ctx.emit('agent/created', { source: 'startup' })
    assert.equal(ctx.warnings.length, 1, '应记一条降级日志')
    assert.match(ctx.warnings[0]!, /不可用/)

    const decision = await ctx.emitPreStep(preStepArgs(1, 1), async () => decisionWithUser('查询'))
    assert.equal(decision.messages.length, 1, '降级时不应注入')

    await server.close()
  })

  it('inject 失败时本轮不注入，但不阻断对话', async () => {
    const server = await startMockServer({
      '/admin/health': () => ({ body: '{"status":"ok"}' }),
      '/mem/inject': () => ({ status: 500, body: 'boom' }),
    })
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })
    await ctx.emit('agent/created', { source: 'startup' })

    const decision = await ctx.emitPreStep(preStepArgs(1, 1), async () => decisionWithUser('查询'))
    assert.equal(decision.messages.length, 1, '召回失败不应注入')
    assert.equal(decision.kind, 'enter', '必须继续本轮')

    await server.close()
  })
})

describe('dayu_remember 注册', () => {
  it('宿主提供 ctx.tools 时注册，session_id 取当前会话', async () => {
    const server = await startMockServer({
      '/admin/health': () => ({ body: '{"status":"ok"}' }),
      '/mem/archive': () => ({ body: '{}' }),
    })
    const ctx = new FakeContext()
    apply(ctx, { baseUrl: server.url })

    // 注册发生在 apply 期间，不等 agent/created
    const tool = ctx.registeredTools.get('dayu_remember')
    assert.ok(tool !== undefined, 'dayu_remember 应已注册')

    // 会话 id 由 session/event 更新；工具用 getter 读，所以注册后仍能拿到新值
    await ctx.emit('session/event', fakeSession('s-live'), surfaceEvent('user/message', '你好'))

    const value = await tool!.execute({ content: '一条记忆' }, {}) as { ok: boolean }
    assert.equal(value.ok, true)

    const posted = [...server.calls].reverse().find(c => c.path === '/mem/archive')
    assert.equal((posted?.body as { turn: { session_id: string } }).turn.session_id, 's-live')

    await server.close()
  })

  it('宿主不提供 ctx.tools 时不注册，其余钩子照常', () => {
    const ctx = new FakeContext()
    // 模拟老版本 dsh：删掉 tools 字段
    Object.defineProperty(ctx, 'tools', { value: undefined, writable: true })
    apply(ctx, { baseUrl: 'http://127.0.0.1:1' })

    assert.equal(ctx.registeredTools.size, 0)
    assert.ok(ctx.has('agent/pre-step'), '钩子仍应注册')
    assert.ok(ctx.has('session/event'), '钩子仍应注册')
  })
})
