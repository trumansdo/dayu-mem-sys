# test/scenarios/

从真实 pi session 导出的对话序列，喂给 `packages/dayu-dsh-plugin/bin/replay.mjs`
做端到端回放。

## 为什么不进版本库

单个文件 40 MB 量级，且是个人对话记录。`.gitignore` 里忽略 `*.json`，
本文件与将来可能的 `.md` 说明除外。

## 文件格式

```jsonc
{
  "session_id": "pi-1-month",
  "source": "C:/Users/.../pi/sessions/xxx.jsonl",
  "exported_at": "2026-11-28T...",
  "turns": [
    {
      "idx": 0,
      "ts": 1764000000000,          // 毫秒时间戳
      "user": "用户原话",
      "assistant": ["模型回复（可能多段）"],
      "tool_calls": [
        { "name": "bash", "args": "...", "result": "..." }
      ]
    }
  ]
}
```

`user` 字段直接当 recall 的查询——不做任何改写。判断召回准不准，
靠的是拿它和召回结果对照，改写过的查询会让这个判断失真。

## 如何生成

从 pi 的 session jsonl 提取。核心是：按 `role` 切分消息，把一次
「user 提问 → assistant 回复 → 若干 tool 调用」折叠成一个 turn。
工具结果要截断（默认 head 1024 / tail 256 字符），否则单个 turn
能到几十 KB，嵌入会慢到不可用。
