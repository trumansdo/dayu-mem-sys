#!/usr/bin/env node
/**
 * 场景回放：把 pi session 的 turn 序列喂给 dayu-serve，模拟插件在真实会话里的行为
 *
 * 不做的事：
 *   - 不调 LLM。turn 的 `assistant_text` / `tool_calls` 来自真实会话，
 *     直接当已发生的事实归档。目的是复现「用户说这句话时，dayu 会想起什么」。
 *   - 不做命中判定。召回结果全部落盘，对着原文人工看准确与联想。
 *
 * 顺序（关键）：
 *
 *   turn N:  recall(user)  →  archive(整轮)
 *
 * 先召回后归档，否则当前轮会召回到自己。这也是插件的真实顺序——
 * 用户在 turn_start 说话时，上一轮已经进库，当前轮还没。
 *
 * 归档粒度：一轮拆成多条 `TurnIn`（user / assistant / tool 各一条），
 * 共用同一个 `turn_idx`。`role` 会参与球的 `chain_key` 分链，
 * 所以「用户说的」和「工具输出的」不会混在同一条链上。
 *
 * 用法：
 *   node packages/dayu-dsh-plugin/bin/replay.mjs \
 *     --scenario test/scenarios/pi-1-month.json \
 *     --out test/artifacts/replay-baseline
 *
 *   --limit 50     只跑前 50 轮（调试用）
 *   --url ...      覆盖默认的 http://127.0.0.1:8848
 *   --session-id   会话标识（默认取场景文件名）
 */

import { readFile, writeFile, mkdir } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, '../../..');

// 与 agent-extensions/dsh 的 ToolResultPruner 保持一致
//
// 阈值比 dsh 小得多：LM Studio 的 qwen3-embedding-0.6b 嵌入耗时随
// 字符数**超线性**增长（1K→1.2s，3K→3.9s，6K→14.5s）。归档一条 5K
// 字符的工具输出要 10 秒以上，而它对「以后能不能想起这段」的贡献远
// 不如前几百字符——真正的语义锚点几乎总在开头。
const PRUNE_THRESHOLD = 2048;
const PRUNE_HEAD = 1024;
const PRUNE_TAIL = 256;
const PRUNE_MARKER = '\n\n[... 已截断 ...]\n\n';
/** 单条工具结果低于此长度不入档：`ls` / `echo` / 状态码没信息量 */
const MIN_TOOL_RESULT = 200;
/** AI 回答同样截断：长回答的主体是解释与代码，语义密度低于结论句 */
const MAX_ASSISTANT = 1500;

function prune(text) {
  if (text.length <= PRUNE_THRESHOLD) return text;
  return text.slice(0, PRUNE_HEAD) + PRUNE_MARKER + text.slice(-PRUNE_TAIL);
}

/**
 * 把一个 turn 转成待归档的**一条**记录。
 *
 * 从「上一轮用户输入」到「这一轮用户输入」之间的一切——用户的话、AI 的回答、
 * 工具跑出来的结果——是**同一段时间里发生的一件事**。拆成多条会让同一次交互
 * 在库里变成 3–5 个独立记忆，语义链断掉：召回时只命中「工具输出」那一条，
 * 看不到当时用户在问什么。
 *
 * 语义切分是 dayu 内部的事（`chunk_text_batch` 按句子边界与主题偏移切），
 * 不需要在入口再拆一遍。这里只负责把一轮拼成一段带角色标记的文本。
 */
function toTurns(turn, sessionId, idx) {
  const parts = [];

  const user = (turn.user ?? '').trim();
  if (user) parts.push(`[user] ${user}`);

  const segs = Array.isArray(turn.assistant_text) ? turn.assistant_text : [];
  let answer = segs.filter((s) => typeof s === 'string' && s.trim()).join('\n');
  if (answer.length > MAX_ASSISTANT) {
    answer = answer.slice(0, MAX_ASSISTANT) + '\n[... 已截断 ...]';
  }
  if (answer) parts.push(`[assistant] ${answer}`);

  for (const call of turn.tool_calls ?? []) {
    const result = call?.result ?? '';
    if (typeof result !== 'string' || result.length < MIN_TOOL_RESULT) continue;
    parts.push(`[tool:${call?.name ?? 'tool'}] ${prune(result)}`);
  }

  if (parts.length === 0) return [];

  return [
    {
      content: parts.join('\n\n'),
      role: 'turn',
      session_id: sessionId,
      // 1-based：TriviumDB 把节点 ID 0 当作内部保留值，turn_idx=0 且
      // session_idx=0 时归档会报「节点 ID 0 为内部保留值」。
      // 报告里展示的仍是 0-based 的数组下标。
      turn_idx: idx + 1,
      session_idx: 0,
      timestamp: turn.at_ms ? new Date(turn.at_ms).toISOString() : null,
    },
  ];
}

function arg(name, fallback = null) {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 && process.argv[i + 1] && !process.argv[i + 1].startsWith('--')
    ? process.argv[i + 1]
    : fallback;
}

async function postJson(url, body, timeoutMs = 120_000) {
  const res = await fetch(url, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(timeoutMs),
  });
  if (!res.ok) throw new Error(`${url} → ${res.status} ${await res.text()}`);
  return res.json();
}

async function postText(url, body, timeoutMs = 120_000) {
  const res = await fetch(url, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(timeoutMs),
  });
  if (!res.ok) throw new Error(`${url} → ${res.status} ${await res.text()}`);
  return res.text();
}

async function main() {
  const scenarioPath = resolve(
    arg('scenario', join(ROOT, 'test/scenarios/pi-1-month.json')),
  );
  const baseUrl = arg('url', 'http://127.0.0.1:8848').replace(/\/$/, '');
  const outDir = resolve(arg('out', join(ROOT, 'test/artifacts/replay-' + Date.now())));
  const limit = Number(arg('limit', '0'));
  const profile = arg('profile', 'default');
  const sessionId = arg('session-id', basename(scenarioPath, '.json'));

  if (!existsSync(scenarioPath)) {
    console.error(`缺少场景文件：${scenarioPath}`);
    process.exit(1);
  }

  const scenario = JSON.parse(await readFile(scenarioPath, 'utf8'));
  const turns = limit > 0 ? scenario.turns.slice(0, limit) : scenario.turns;
  await mkdir(outDir, { recursive: true });

  console.log(`场景：${scenarioPath}`);
  console.log(`轮数：${turns.length}${limit > 0 ? `（前 ${limit}）` : ''}`);
  console.log(`服务：${baseUrl}  profile=${profile}`);
  console.log(`输出：${outDir}`);
  console.log();

  const results = [];
  const t0 = Date.now();
  let recallMs = 0;
  let archiveMs = 0;
  let failures = 0;

  for (let i = 0; i < turns.length; i++) {
    const turn = turns[i];
    const user = (turn.user ?? '').trim();

    // ---------- 1. 召回 ----------
    let injected = '';
    if (user) {
      const a = Date.now();
      try {
        injected = await postText(`${baseUrl}/mem/inject`, {
          profile,
          query: user,
          as_of_date: turn.at_ms ? new Date(turn.at_ms).toISOString() : null,
        });
      } catch (e) {
        failures++;
        console.error(`[${i}] 召回失败：${e.message}`);
      }
      recallMs += Date.now() - a;
    }

    // ---------- 2. 归档 ----------
    const batch = toTurns(turn, sessionId, i);
    if (batch.length > 0) {
      const b = Date.now();
      try {
        await postJson(`${baseUrl}/mem/archive_batch`, { profile, turns: batch });
      } catch (e) {
        failures++;
        console.error(`[${i}] 归档失败：${e.message}`);
      }
      archiveMs += Date.now() - b;
    }

    results.push({
      turn_idx: i,
      user,
      at_ms: turn.at_ms,
      injected,
      archived: batch.map((t) => ({ role: t.role, chars: t.content.length })),
    });

    if ((i + 1) % 50 === 0 || i === turns.length - 1) {
      const el = ((Date.now() - t0) / 1000).toFixed(0);
      console.log(`  ${i + 1}/${turns.length}  ${el}s`);
    }
  }

  const total = (Date.now() - t0) / 1000;
  const report = {
    meta: {
      scenario: scenarioPath,
      session_id: sessionId,
      profile,
      turns: turns.length,
      failures,
      total_secs: Number(total.toFixed(1)),
      recall_ms_avg: Number((recallMs / Math.max(1, turns.length)).toFixed(1)),
      archive_ms_avg: Number((archiveMs / Math.max(1, turns.length)).toFixed(1)),
    },
    turns: results,
  };

  const outPath = join(outDir, 'replay.json');
  await writeFile(outPath, JSON.stringify(report, null, 2), 'utf8');

  console.log();
  console.log(`完成 ${total.toFixed(0)}s，失败 ${failures}`);
  console.log(`  召回 ${report.meta.recall_ms_avg}ms/turn`);
  console.log(`  归档 ${report.meta.archive_ms_avg}ms/turn`);
  console.log(`结果：${outPath}`);
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
