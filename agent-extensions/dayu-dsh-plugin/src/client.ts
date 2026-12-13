/**
 * dayu-serve 的 HTTP 客户端。
 *
 * 只做三件事：recall / archive / health。每个都带超时——
 * 没有超时的 fetch 在服务挂掉时会挂到系统默认（Node 上是 300s），
 * 而 dsh 的 `agent/pre-step` 是同步阻塞的，会把整个对话卡死。
 */

/** `/mem/inject` 的返回 */
export interface InjectResult {
  text: string
  requestId: string
}

/** `/mem/archive` 的请求体（对齐 `crates/dayu-serve/src/api/mem.rs` 的 `TurnIn`） */
export interface ArchiveTurn {
  content: string
  role: 'user' | 'assistant' | 'tool'
  session_id: string
  turn_idx: number
  session_idx?: number
}

export class DayuClient {
  private readonly baseUrl: string
  private readonly timeoutMs: number
  /**
   * 当前轮次的链路 id。
   *
   * 空串 = 「我不知道这一轮的 id」——服务端会自己生成一个，通过
   * `X-Request-Id` 响应头回传，`captureTrace` 把它记下来，后续请求带上。
   * 这样客户端可以先不带、后补上，不需要在轮次开头就知道 id。
   */
  private traceId = ''

  constructor(baseUrl: string, timeoutMs: number) {
    this.baseUrl = baseUrl
    this.timeoutMs = timeoutMs
  }

  /** 清空链路 id，下一轮让服务端重新生成 */
  resetTrace(): void {
    this.traceId = ''
  }

  /** 当前链路 id（未建立时为空串） */
  currentTrace(): string {
    return this.traceId
  }

  /** 召回并拿到可直接注入的文本 */
  async inject(query: string, topK: number): Promise<InjectResult> {
    // 不传 profile：服务端默认 `human`，与 GUI / 评测 harness 同一个库
    const res = await this.post('/mem/inject', { query, top_k: topK })
    // 空结果也是 200 + 空 body，不是错误
    const text = await res.text()
    return { text, requestId: this.traceId }
  }

  /** 归档一条。`role` 直接映射到球的 `Content.source`。 */
  async archive(turn: ArchiveTurn): Promise<void> {
    // 不传 profile：与服务端默认保持一致，否则会写到另一个 .tdb
    const res = await this.post('/mem/archive', { turn })
    // 只关心成败，不解析响应体——插件不需要知道落了几个球
    if (!res.ok) throw new Error(`archive ${res.status}`)
  }

  /**
   * 批量归档：整轮的多条消息一次发过去。
   *
   * 服务端 `/mem/archive_batch` 在一个事务里建球，比逐条 `archive` 快一个
   * 数量级（`crates/dayu-mem-serve/src/api/mem.rs:432` 的注释：逐条 fsync
   * 实测 ~37ms/球）。
   *
   * 每条仍然带自己的 `role`，所以球还是按角色分开存——这正是「整轮一次
   * 请求、但粒度仍是逐条」的实现方式。
   */
  async archiveBatch(turns: ArchiveTurn[]): Promise<void> {
    if (turns.length === 0) return
    const res = await this.post('/mem/archive_batch', { turns })
    if (!res.ok) throw new Error(`archive_batch ${res.status}`)
  }

  /** 健康检查。服务不在时不抛错，返回 false。 */
  async health(): Promise<boolean> {
    try {
      const res = await this.fetchWithTimeout('/admin/health', { method: 'GET' })
      return res.ok
    } catch {
      return false
    }
  }

  private async post(path: string, body: unknown): Promise<Response> {
    const headers: Record<string, string> = { 'content-type': 'application/json' }
    if (this.traceId) headers['x-request-id'] = this.traceId
    const res = await this.fetchWithTimeout(path, {
      method: 'POST',
      headers,
      body: JSON.stringify(body),
    })
    this.captureTrace(res)
    if (!res.ok) throw new Error(`${path} ${res.status}`)
    return res
  }

  /**
   * 从响应头捕获服务端生成的链路 id。
   *
   * 只在本地为空时采纳——已经有一个时说明这轮是我们在主导，
   * 服务端回什么都应该一致；不一致就是中间有代理改写，记 warn 但不覆盖。
   */
  private captureTrace(res: Response): void {
    const id = res.headers.get('x-request-id')
    if (!id) return
    if (!this.traceId) {
      this.traceId = id
      return
    }
    if (this.traceId !== id) {
      console.warn(`[dayu] trace id 不一致：本地 ${this.traceId}，服务端 ${id}`)
    }
  }

  /**
   * 带超时的 fetch。
   *
   * `AbortSignal.timeout` 在 Node 18+ 可用，不引入第三方依赖。
   * 超时后 fetch 抛 `TimeoutError`，由调用方决定降级策略。
   */
  private async fetchWithTimeout(path: string, init: RequestInit): Promise<Response> {
    return fetch(`${this.baseUrl}${path}`, {
      ...init,
      signal: AbortSignal.timeout(this.timeoutMs),
    })
  }
}
