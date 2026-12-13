/**
 * `ArchiveQueue` 的契约测试。
 *
 * 三件事必须锁死：
 * 1. 满了丢**最旧**（新的更可能是「刚说的」）
 * 2. 失败最多重试 3 次就丢（不能无限重试卡住队列）
 * 3. `flush` 有超时（不能因为服务挂了把轮次结束也卡住）
 */

import { describe, it } from 'node:test'
import assert from 'node:assert/strict'

import { ArchiveQueue } from '../src/queue.ts'
import type { ArchiveTurn } from '../src/client.ts'

function turnOf(n: number): ArchiveTurn {
  return { content: `第 ${n} 条`, role: 'user', session_id: 's1', turn_idx: n }
}

/** 记录所有调用、按脚本决定第几次失败 */
class FakeClient {
  readonly archived: ArchiveTurn[] = []
  private failuresLeft: number

  constructor(failuresLeft = 0) {
    this.failuresLeft = failuresLeft
  }

  async archiveBatch(turns: ArchiveTurn[]): Promise<void> {
    if (this.failuresLeft > 0) {
      this.failuresLeft -= 1
      throw new Error('boom')
    }
    this.archived.push(...turns)
  }
}

const sleep = (ms: number): Promise<void> => new Promise(r => setTimeout(r, ms))

describe('ArchiveQueue', () => {
  it('正常入队的条目最终都被归档', async () => {
    const client = new FakeClient()
    const q = new ArchiveQueue(client, 64)
    q.push(turnOf(1))
    q.push(turnOf(2))
    q.push(turnOf(3))
    await q.flush(2000)
    assert.deepEqual(
      client.archived.map(t => t.turn_idx),
      [1, 2, 3],
      '串行按入队顺序',
    )
  })

  it('超过上限时丢最旧，保留最新', async () => {
    // 慢客户端：让队列真的积压，否则第一条立即被取走，测不到「满则丢最旧」
    const archived: ArchiveTurn[] = []
    const slow = {
      async archiveBatch(turns: ArchiveTurn[]): Promise<void> {
        await sleep(100)
        archived.push(...turns)
      },
    }
    // limit=2：入 5 条。第 1 条被 drain 立即取走（在途，不受 limit 管），
    // 剩下 2/3/4/5 里只有最后两条 4/5 活下来。
    const q = new ArchiveQueue(slow, 2)
    for (let i = 1; i <= 5; i += 1) q.push(turnOf(i))
    await q.flush(5000)
    assert.deepEqual(
      archived.map(t => t.turn_idx),
      [1, 4, 5],
      '在途的 1 条 + 队列里最后 2 条；中间的 2/3 被挤掉',
    )
  })

  it('失败重试 3 次后丢弃，不无限重试', async () => {
    // 永远失败的客户端
    let attempts = 0
    const alwaysFail = {
      async archiveBatch(): Promise<void> {
        attempts += 1
        throw new Error('down')
      },
    }
    const q = new ArchiveQueue(alwaysFail, 8)
    q.push(turnOf(1))
    await q.flush(5000)
    assert.equal(attempts, 3, 'MAX_ATTEMPTS=3，含首次共 3 次')
    assert.equal(q.size, 0, '放弃后队列应为空')
  })

  it('失败两次后成功，不丢弃', async () => {
    const client = new FakeClient(2)   // 前两次失败，第三次成功
    const q = new ArchiveQueue(client, 8)
    q.push(turnOf(1))
    await q.flush(5000)
    assert.deepEqual(
      client.archived.map(t => t.turn_idx),
      [1],
      '第三次成功应落库',
    )
  })

  it('flush 超时后返回，不无限等待', async () => {
    // 永不响应的客户端
    const hang = {
      archiveBatch: (): Promise<void> => new Promise(() => {}),
    }
    const q = new ArchiveQueue(hang, 8)
    q.push(turnOf(1))
    const started = Date.now()
    await q.flush(200)
    const elapsed = Date.now() - started
    assert.ok(elapsed < 1000, `flush 应在超时附近返回，实际 ${elapsed}ms`)
    // 超时后条目已被 drain 取走（正在处理中），不在队列里
    assert.equal(q.size, 0, '处理中的条目不在队列')
  })

  it('push 不返回 Promise，调用方不需要等', async () => {
    const client = new FakeClient()
    const q = new ArchiveQueue(client, 8)
    const ret = q.push(turnOf(1))
    assert.equal(ret, undefined, 'push 必须立即返回')
    await sleep(50)
  })
})
