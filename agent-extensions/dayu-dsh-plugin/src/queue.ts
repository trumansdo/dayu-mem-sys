/**
 * 归档队列：串行、有限重试、满则丢最旧。
 *
 * 核心原则：**记忆可以丢，对话不能卡**。
 *
 * 为什么串行而不是并发：`dayu-serve` 的 archive 会做嵌入 + 切分 + 事务写入，
 * 并发写同一 profile 会撞 `revision` 冲突，重试反而更多。
 * 单条 ~150ms，10 条积压也只有 1.5s，用户感知不到。
 */

import type { DayuClient } from './client.ts'
import type { ArchiveTurn } from './client.ts'

/** 单条最多重试次数（不含首次） */
const MAX_ATTEMPTS = 3

/** 第 n 次失败后的退避：100 / 200 / 400 ms */
function backoffMs(attempt: number): number {
  return 100 * 2 ** (attempt - 1)
}

const sleep = (ms: number): Promise<void> => new Promise(resolve => setTimeout(resolve, ms))

interface Pending {
  turn: ArchiveTurn
  attempts: number
}

export class ArchiveQueue {
  private readonly items: Pending[] = []
  /** 只依赖 `archive` 一个方法：测试可以传鸭子类型的假客户端 */
  private readonly client: Pick<DayuClient, 'archive'>
  private readonly limit: number
  /** 归档失败回调（重试耗尽时）。默认丢弃——记忆可以丢，对话不能卡。 */
  private readonly onDrop?: (error: unknown) => void
  private running = false

  constructor(
    client: Pick<DayuClient, 'archive'>,
    limit: number,
    onDrop?: (error: unknown) => void,
  ) {
    this.client = client
    this.limit = limit
    this.onDrop = onDrop
  }

  /** 队列长度（测试与诊断用） */
  get size(): number {
    return this.items.length
  }

  /** 入队并异步冲刷。不返回 Promise——调用方不该等归档。 */
  push(turn: ArchiveTurn): void {
    if (this.items.length >= this.limit) {
      // 丢最旧：新的更可能是「刚说的」，旧的可能已在别处落过
      this.items.shift()
    }
    this.items.push({ turn, attempts: 0 })
    void this.drain()
  }

  /**
   * 冲刷到空或超时。
   *
   * `agent/turn-stopping` 调它，避免进程退出时丢最后几条。
   *
   * 轮询 `running` 而不是只看 `items.length`：`drain` 处理时会把条目
   * `shift` 出来，此时队列是空的但归档还没完成。只看队列长度会提前
   * 返回，调用方以为写完了。
   */
  async flush(deadlineMs: number): Promise<void> {
    const deadline = Date.now() + deadlineMs
    while (Date.now() < deadline) {
      if (this.items.length === 0 && !this.running) return
      await sleep(10)
    }
  }

  private async drain(): Promise<void> {
    if (this.running) return
    this.running = true
    try {
      while (this.items.length > 0) {
        // 先弹出再 await：`await` 期间 `push` 可能因满而 `shift`，
        // 如果等完再 shift，会误删队列头部的新条目（而不是刚处理的那条）。
        const head = this.items.shift()!
        try {
          await this.client.archive(head.turn)
        } catch (error) {
          head.attempts += 1
          if (head.attempts >= MAX_ATTEMPTS) {
            // 三次都失败：丢弃并继续。通知调用方，队列本身不持有 logger。
            this.onDrop?.(error)
            continue
          }
          // 放回队首优先重试，否则会被新条目挤掉
          this.items.unshift(head)
          await sleep(backoffMs(head.attempts))
        }
      }
    } finally {
      this.running = false
    }
  }
}
