/**
 * `DayuClient` 的契约测试。
 *
 * 关注点不是「请求发出去了」，而是**失败时的行为**：
 * 超时会不会挂死、非 200 会不会被当成成功、服务不在会不会抛错。
 * 这三条决定了插件会不会把 dsh 的对话卡住。
 */

import { after, before, describe, it } from 'node:test'
import assert from 'node:assert/strict'

import { DayuClient } from '../src/client.ts'
import { startMockServer } from './fake/server.ts'
import type { MockServer } from './fake/server.ts'

const turn = {
  content: '用户喜欢 Rust',
  role: 'user' as const,
  session_id: 's1',
  turn_idx: 0,
}

describe('DayuClient', () => {
  let server: MockServer
  let client: DayuClient

  before(async () => {
    server = await startMockServer({
      '/admin/health': () => ({ body: '{"status":"ok"}' }),
      '/mem/inject': () => ({
        body: '[记忆] 关于「x」，我记得：y',
        headers: { 'x-request-id': 'req-42' },
      }),
      '/mem/archive': () => ({ body: '{"memory_id":"ball_1"}' }),
      '/mem/archive_500': () => ({ status: 500, body: 'boom' }),
    })
    client = new DayuClient(server.url, 1000)
  })

  after(async () => {
    await server.close()
  })

  it('inject 返回文本与 request_id', async () => {
    const r = await client.inject('查询', 5)
    assert.equal(r.text, '[记忆] 关于「x」，我记得：y')
    assert.equal(r.requestId, 'req-42')
  })

  it('inject 发送的 body 含 query / top_k（不传 profile，用服务端默认）', async () => {
    await client.inject('查询内容', 3)
    const call = server.calls.filter(c => c.path === '/mem/inject').at(-1)!
    assert.deepEqual(call.body, { query: '查询内容', top_k: 3 })
  })

  it('inject 空 body 不当作错误', async () => {
    const empty = await startMockServer({
      '/mem/inject': () => ({ body: '', headers: { 'x-request-id': 'r0' } }),
    })
    const c = new DayuClient(empty.url, 1000)
    const r = await c.inject('无结果', 5)
    assert.equal(r.text, '')
    assert.equal(r.requestId, 'r0')
    await empty.close()
  })

  it('archive 非 200 抛错（调用方据此重试）', async () => {
    const bad = await startMockServer({
      '/mem/archive': () => ({ status: 500 }),
    })
    const c = new DayuClient(bad.url, 1000)
    await assert.rejects(() => c.archive(turn), /archive 500/)
    await bad.close()
  })

  it('health 在服务不可达时返回 false，不抛错', async () => {
    const dead = new DayuClient('http://127.0.0.1:1', 300)
    assert.equal(await dead.health(), false)
  })

  it('超时抛错而不是挂死', async () => {
    // 用极短超时 + 永远不响应的 handler
    const slow = await startMockServer({
      '/mem/inject': () => new Promise(resolve => setTimeout(() => resolve({ body: 'late' }), 2000)),
    })
    const c = new DayuClient(slow.url, 100)
    const started = Date.now()
    await assert.rejects(() => c.inject('查询', 5))
    const elapsed = Date.now() - started
    assert.ok(elapsed < 1500, `应在超时后立即失败，实际 ${elapsed}ms`)
    await slow.close()
  })
})

// ============================================================
// 链路 id
// ============================================================

describe('链路 id', () => {
  it('未指定时采纳服务端生成的 id', async () => {
    const srv = await startMockServer({
      '/mem/archive': () => ({ body: '{}', headers: { 'x-request-id': 'srv-gen-1' } }),
    })
    try {
      const c = new DayuClient(srv.url, 1000)
      await c.archive(turn)
      assert.equal(c.currentTrace(), 'srv-gen-1')
      assert.equal(srv.calls[0].headers['x-request-id'], undefined, '第一次不带')
    } finally {
      await srv.close()
    }
  })

  it('建立后的后续请求带上同一个 id', async () => {
    const srv = await startMockServer({
      '/mem/archive': () => ({ body: '{}', headers: { 'x-request-id': 'srv-gen-2' } }),
    })
    try {
      const c = new DayuClient(srv.url, 1000)
      await c.archive(turn)
      await c.archive(turn)
      assert.equal(srv.calls[1].headers['x-request-id'], 'srv-gen-2')
    } finally {
      await srv.close()
    }
  })

  it('resetTrace 后下一轮重新协商', async () => {
    let n = 0
    const srv = await startMockServer({
      '/mem/archive': () => {
        n += 1
        return { body: '{}', headers: { 'x-request-id': `srv-${n}` } }
      },
    })
    try {
      const c = new DayuClient(srv.url, 1000)
      await c.archive(turn)
      c.resetTrace()
      await c.archive(turn)
      assert.equal(c.currentTrace(), 'srv-2')
      assert.equal(srv.calls[1].headers['x-request-id'], undefined, '新一轮第一次不带')
    } finally {
      await srv.close()
    }
  })

  it('inject 复用同一轮的 id', async () => {
    const srv = await startMockServer({
      '/mem/archive': () => ({ body: '{}', headers: { 'x-request-id': 'round-1' } }),
      '/mem/inject': () => ({ body: '记忆', headers: { 'x-request-id': 'round-1' } }),
    })
    try {
      const c = new DayuClient(srv.url, 1000)
      await c.archive(turn)
      await c.inject('查询', 5)
      const call = srv.calls.filter(x => x.path === '/mem/inject').at(-1)!
      assert.equal(call.headers['x-request-id'], 'round-1')
    } finally {
      await srv.close()
    }
  })

  it('服务端回不一致的 id 时不覆盖本地', async () => {
    let n = 0
    const srv = await startMockServer({
      '/mem/archive': () => {
        n += 1
        // 第一次给 A，第二次故意给 B
        return { body: '{}', headers: { 'x-request-id': n === 1 ? 'A' : 'B' } }
      },
    })
    const orig = console.warn
    const warns: string[] = []
    console.warn = (m: string) => { warns.push(m) }
    try {
      const c = new DayuClient(srv.url, 1000)
      await c.archive(turn)
      await c.archive(turn)
      assert.equal(c.currentTrace(), 'A', '保持本地值')
      assert.ok(warns.some(w => w.includes('不一致')), '要 warn')
    } finally {
      console.warn = orig
      await srv.close()
    }
  })
})
