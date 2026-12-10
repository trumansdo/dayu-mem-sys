/**
 * 假的 dayu-serve。
 *
 * 用 `node:http` 起一个只监听 127.0.0.1 随机端口的服务器，
 * 按测试给定的 handler 表响应。记录所有收到的请求，供断言「插件发了什么」。
 *
 * 为什么不 mock `fetch`：插件用的是全局 fetch，mock 它需要 monkey-patch
 * 全局对象，会污染同进程的其他测试；起真端口更接近生产形态，
 * 也顺带验证了 URL 拼接、Content-Type、超时这些真实路径。
 */

import { createServer } from 'node:http'
import type { IncomingMessage, Server, ServerResponse } from 'node:http'
import type { AddressInfo } from 'node:net'

export interface RecordedCall {
  method: string
  path: string
  body: unknown
  headers: Record<string, string>
}

export interface MockResponse {
  status?: number
  body?: string
  headers?: Record<string, string>
}

export type MockHandler = (body: unknown) => MockResponse | Promise<MockResponse>

export interface MockServer {
  url: string
  calls: RecordedCall[]
  /** 关服务器；测试结束时必须调，否则 Node 进程不退出 */
  close: () => Promise<void>
}

/**
 * 启动 mock server。
 *
 * @param routes 路径 → handler。未命中的路径返回 404。
 */
export async function startMockServer(routes: Record<string, MockHandler>): Promise<MockServer> {
  const calls: RecordedCall[] = []

  const server: Server = createServer((req: IncomingMessage, res: ServerResponse) => {
    void (async () => {
      const chunks: Buffer[] = []
      for await (const chunk of req) {
        chunks.push(chunk as Buffer)
      }
      const raw = Buffer.concat(chunks).toString('utf8')
      let body: unknown = undefined
      if (raw.length > 0) {
        try {
          body = JSON.parse(raw)
        } catch {
          body = raw
        }
      }

      const path = (req.url ?? '/').split('?')[0]!
      const headers: Record<string, string> = {}
      for (const [k, v] of Object.entries(req.headers)) {
        if (typeof v === 'string') headers[k.toLowerCase()] = v
      }
      calls.push({ method: req.method ?? 'GET', path, body, headers })

      const handler = routes[path]
      if (handler === undefined) {
        res.statusCode = 404
        res.end()
        return
      }

      const out = await handler(body)
      res.statusCode = out.status ?? 200
      for (const [k, v] of Object.entries(out.headers ?? {})) {
        res.setHeader(k, v)
      }
      res.end(out.body ?? '')
    })()
  })

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      resolve()
    })
  })

  const addr = server.address() as AddressInfo
  return {
    url: `http://127.0.0.1:${addr.port}`,
    calls,
    /**
     * 关服务器。
     *
     * **必须先 `closeAllConnections()` 再 `close()`。**
     * `fetch`（undici）默认 keep-alive，socket 用完留在连接池里，
     * 而 `server.close()` 的语义是「不再接受新连接，等现有连接自己结束」，
     * 于是每个 server 都要干等 keep-alive 超时（默认 4 秒）才回调。
     *
     * 单个文件 30 个用例时还不致命（就是慢）；`node --test` 跑多个文件
     * 时并发数 = CPU 核数，几十个 server 同时等 4 秒，整批就卡到超时。
     */
    close: () =>
      new Promise<void>((resolve, reject) => {
        server.close(err => (err ? reject(err) : resolve()))
        server.closeAllConnections()
      }),
  }
}
