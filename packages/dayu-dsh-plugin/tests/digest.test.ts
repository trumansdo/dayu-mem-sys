/**
 * 工具结果提炼的单元测试。
 *
 * 提炼是纯函数，所以这里不需要假 ctx、不需要假服务——
 * 直接喂 `{ name, args, content, value, isError }` 断言输出。
 */

import { describe, it } from 'node:test'
import assert from 'node:assert/strict'

import { digest, renderDigest } from '../src/digest.ts'

describe('digest · 动作描述', () => {
  it('bash：带命令', () => {
    const d = digest({
      name: 'bash',
      args: { command: 'tail -3 app.log' },
      content: [{ type: 'text', text: 'a\nb\nc' }],
      isError: false,
    })
    assert.match(d?.action ?? '', /bash：tail -3 app\.log/)
  })

  it('read：带路径', () => {
    const d = digest({
      name: 'read',
      args: { path: 'src/config.ts' },
      content: [{ type: 'text', text: 'x\ny' }],
      isError: false,
    })
    assert.match(d?.action ?? '', /read：src\/config\.ts/)
  })

  it('grep：带模式与路径', () => {
    const d = digest({
      name: 'grep',
      args: { pattern: 'TODO\\(.*\\)', path: 'src' },
      content: [{ type: 'text', text: 'a.ts:1: TODO(x)' }],
      isError: false,
    })
    assert.match(d?.action ?? '', /grep：TODO/)
    assert.match(d?.action ?? '', /in src/)
  })

  it('参数取不到时只报工具名，不编造', () => {
    const d = digest({
      name: 'unknown_tool',
      args: {},
      content: [{ type: 'text', text: 'ok' }],
      isError: false,
    })
    assert.equal(d?.action, 'unknown_tool')
  })
})

describe('digest · 结果描述', () => {
  it('成功：报行数与字符数', () => {
    const d = digest({
      name: 'read',
      args: { path: 'a.txt' },
      content: [{ type: 'text', text: 'l1\nl2\nl3' }],
      isError: false,
    })
    assert.match(d?.outcome ?? '', /3 行/)
  })

  it('成功：结构化 value 里有 count 时优先用它', () => {
    const d = digest({
      name: 'grep',
      args: { pattern: 'TODO' },
      content: [{ type: 'text', text: 'a\nb' }],
      value: { count: 47 },
      isError: false,
    })
    assert.match(d?.outcome ?? '', /47 项/)
  })

  it('成功：value 里有 items 时报条目数', () => {
    const d = digest({
      name: 'find',
      args: { path: '.' },
      content: [{ type: 'text', text: 'a\nb\nc' }],
      value: { items: ['a', 'b', 'c'] },
      isError: false,
    })
    assert.match(d?.outcome ?? '', /3 项/)
  })

  it('失败：带错误码与消息', () => {
    const d = digest({
      name: 'read',
      args: { path: 'nope.ts' },
      content: [],
      isError: true,
      error: { message: 'ENOENT: no such file', code: 'ENOENT' },
    })
    assert.match(d?.outcome ?? '', /失败/)
    assert.match(d?.outcome ?? '', /ENOENT/)
    assert.match(d?.outcome ?? '', /no such file/)
  })

  it('失败但没有错误信息时也给一条', () => {
    const d = digest({ name: 'x', args: {}, content: [], isError: true })
    assert.match(d?.outcome ?? '', /失败/)
  })
})

describe('digest · 边界', () => {
  it('成功且无任何输出 → 不归档', () => {
    assert.equal(
      digest({ name: 'ls', args: { path: '.' }, content: [], isError: false }),
      undefined,
    )
  })

  it('失败且无输出 → 仍然归档（错误是记忆）', () => {
    const d = digest({
      name: 'read',
      args: { path: 'x' },
      content: [],
      isError: true,
      error: { message: 'boom' },
    })
    assert.notEqual(d, undefined)
  })

  it('长输出被截断，提炼结果远短于原文', () => {
    const huge = 'x'.repeat(50_000)
    const d = digest({
      name: 'read',
      args: { path: 'big.log' },
      content: [{ type: 'text', text: huge }],
      isError: false,
    })
    const rendered = renderDigest(d!)
    assert.ok(rendered.length < 400, `实际 ${rendered.length} 字符`)
    assert.ok(rendered.length < huge.length / 100)
  })

  it('提炼结果必须落在 170 字符内——超过会被内核再切一次', () => {
    // 长路径 + 长命令 + 长输出，三个维度都撑满
    const d = digest({
      name: 'bash',
      args: { command: `Get-ChildItem ${'a/'.repeat(80)} | Measure-Object` },
      content: [{ type: 'text', text: 'x'.repeat(50_000) }],
      isError: false,
    })
    const rendered = renderDigest(d!)
    assert.ok(rendered.length <= 170, `实际 ${rendered.length} 字符：${rendered}`)
  })

  it('多行空白被压成一行，避免归档里出现大段换行', () => {
    const d = digest({
      name: 'bash',
      args: { command: 'echo' },
      content: [{ type: 'text', text: 'a\n\n\n   b\t\tc' }],
      isError: false,
    })
    const rendered = renderDigest(d!)
    assert.ok(!rendered.includes('\n\n'), '不该有连续换行')
  })

  it('reasoning 块不算内容——思考过程不是记忆', () => {
    const d = digest({
      name: 'read',
      args: { path: 'a.ts' },
      content: [
        { type: 'reasoning', text: '我需要先看看这个文件' },
        { type: 'text', text: 'export const x = 1' },
      ],
      isError: false,
    })
    assert.match(d?.outcome ?? '', /1 行/, '只该统计 text 块')
    assert.ok(!(d?.outcome ?? '').includes('我需要先看看'), 'reasoning 不该进提炼')
  })

  it('只有 reasoning 块 → 不归档', () => {
    assert.equal(
      digest({
        name: 'read',
        args: { path: 'a.ts' },
        content: [{ type: 'reasoning', text: '想想' }],
        isError: false,
      }),
      undefined,
    )
  })

  it('renderDigest 把动作与结果拼成一句话', () => {
    const d = digest({
      name: 'read',
      args: { path: 'a.ts' },
      content: [{ type: 'text', text: 'x' }],
      isError: false,
    })
    assert.equal(renderDigest(d!), 'read：a.ts；1 行 / 1 字符（x）')
  })
})
