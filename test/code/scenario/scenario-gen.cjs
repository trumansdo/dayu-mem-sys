#!/usr/code/smoke/env node
// 场景生成器：把原始对话源（pi-session / locomo / longmem）转成「带时间跨度」的场景 JSON。
//
// 为什么需要这一层
// ----------------
// 原始数据里的时间戳是「真实发生时间」，跨度可能只有几天。要测「记忆在一年后还准不准」，
// 必须重新分配时间。重新分配不是均匀铺开——均匀铺开会把「连续对话 + 长静默」这个特征
// 抹平，而那正是 dayu 要面对的形态。所以用 lognormal 缩放：保留原始间隔的**形态**，
// 只把总长度拉到目标跨度。
//
// 输出 schema 见 test/data/scenarios/README.md。
//
// 用法
// ----
//   node test/code/scenario/scenario-gen.cjs --source pi-session \
//       --input "C:/Users/Truma/.pi/agent/sessions/--D--code_space-rust-ztool--/xxx.jsonl" \
//       --span 365 --out test/data/scenarios/pi-1y.json
//
//   node test/code/scenario/scenario-gen.cjs --source locomo --input ... --span 30 --out ...
//
// 决策依据（test/data/scenarios/PROGRESS.md）
//   D1 thinking 不归档 → 生成时保留但标记，执行层忽略
//   D2 tool_result > 8 KB 截断
//   D5 lognormal 缩放
//   D6 五档跨度

'use strict';

const fs = require('fs');
const path = require('path');
const readline = require('readline');

// ---------- 参数 ----------

function parseArgs(argv) {
  const out = {
    source: 'pi-session',
    input: null,
    span: 365,
    out: null,
    seed: 20241106,
    gapModel: 'lognormal',
    maxResultBytes: 8 * 1024,
    maxTurns: 0,
  };
  for (let i = 2; i < argv.length; i++) {
    const a = argv[i];
    const next = () => argv[++i];
    switch (a) {
      case '--source': out.source = next(); break;
      case '--input': out.input = next(); break;
      case '--span': out.span = Number(next()); break;
      case '--out': out.out = next(); break;
      case '--seed': out.seed = Number(next()); break;
      case '--gap-model': out.gapModel = next(); break;
      case '--max-result-bytes': out.maxResultBytes = Number(next()); break;
      case '--max-turns': out.maxTurns = Number(next()); break;
      case '-h':
      case '--help':
        console.log(fs.readFileSync(__filename, 'utf8').split('// ---------- 参数')[0]);
        process.exit(0);
        break;
      default:
        throw new Error(`未知参数：${a}`);
    }
  }
  if (!out.input) throw new Error('缺少 --input');
  if (!out.out) throw new Error('缺少 --out');
  return out;
}

// ---------- 可复现随机 ----------

/** mulberry32：32 位状态，足够生成间隔，且完全可复现 */
function makeRng(seed) {
  let a = seed >>> 0;
  return function next() {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Box-Muller：从均匀分布生成标准正态 */
function makeGaussian(rng) {
  let spare = null;
  return function gauss() {
    if (spare !== null) {
      const v = spare;
      spare = null;
      return v;
    }
    let u, v, s;
    do {
      u = rng() * 2 - 1;
      v = rng() * 2 - 1;
      s = u * u + v * v;
    } while (s >= 1 || s === 0);
    const m = Math.sqrt((-2 * Math.log(s)) / s);
    spare = v * m;
    return u * m;
  };
}

// ---------- 文本清洗 ----------

/** 去掉用户拼接的 `[消息时间 2026-11-06 23:50:04]` 前缀 */
const TIME_PREFIX = /^\s*\[消息时间[:：]\s*[^\]]*\]\s*/;

function stripTimePrefix(text) {
  return String(text ?? '').replace(TIME_PREFIX, '').trim();
}

/** 截断超长文本，保留头尾 */
function truncate(text, maxBytes) {
  const s = String(text ?? '');
  if (Buffer.byteLength(s, 'utf8') <= maxBytes) {
    return { text: s, truncated: false };
  }
  // 按字符切，再回退到不破坏 UTF-8 的位置
  const head = Math.floor(maxBytes * 0.7);
  const tail = maxBytes - head - 40;
  return {
    text:
      s.slice(0, head) +
      `\n…[截断 ${s.length - head - tail} 字]…\n` +
      s.slice(-tail),
    truncated: true,
  };
}

// ---------- pi-session 解析 ----------

/**
 * 把 jsonl 事件流还原成 turn。
 *
 * pi-session 的结构（实测 29372 行）：
 *   message(role=user)          → 一个 turn 开始
 *   message(role=assistant)     → 含 text / thinking / toolCall 三种 part
 *   message(role=toolResult)    → 对应上一个 toolCall
 *
 * 一条 user 消息后面可能跟多个 assistant 消息（每次工具调用一轮），
 * 直到下一个 user 消息，才算这个 turn 结束。
 */
async function parsePiSession(file, opts) {
  const turns = [];
  let cur = null;
  const toolResults = new Map(); // toolCallId → result

  const rl = readline.createInterface({
    input: fs.createReadStream(file, { encoding: 'utf8' }),
    crlfDelay: Infinity,
  });

  const pushTurn = () => {
    if (cur && (cur.user || cur.toolCalls.length > 0)) turns.push(cur);
    cur = null;
  };

  for await (const line of rl) {
    if (!line.trim()) continue;
    let ev;
    try {
      ev = JSON.parse(line);
    } catch {
      continue; // 坏行跳过，不中断整个文件
    }

    const msg = ev.message;
    if (!msg) continue;

    if (msg.role === 'user') {
      pushTurn();
      const text = extractText(msg.content);
      cur = {
        user: stripTimePrefix(text),
        assistantText: [],
        toolCalls: [],
        thinking: [],
        at: ev.timestamp ?? null,
      };
      continue;
    }

    if (msg.role === 'assistant' && cur) {
      for (const part of msg.content ?? []) {
        if (part.type === 'text') {
          const t = stripTimePrefix(part.text);
          if (t) cur.assistantText.push(t);
        } else if (part.type === 'thinking') {
          // D1：保留但不归档，执行层忽略
          cur.thinking.push(String(part.thinking ?? '').slice(0, 2000));
        } else if (part.type === 'toolCall') {
          cur.toolCalls.push({
            id: part.id ?? null,
            name: part.name ?? 'unknown',
            input: part.arguments ?? part.input ?? {},
            result: '',
            truncated: false,
            isError: false,
          });
        }
      }
      continue;
    }

    if (msg.role === 'toolResult') {
      const callId = msg.toolCallId ?? msg.tool_call_id ?? null;
      const text = extractText(msg.content);
      toolResults.set(callId, {
        text,
        isError: Boolean(msg.isError),
      });
      continue;
    }
  }
  pushTurn();

  // 把 toolResult 回填到对应的 toolCall
  for (const turn of turns) {
    for (const call of turn.toolCalls) {
      const r = toolResults.get(call.id);
      if (!r) continue;
      const t = truncate(r.text, opts.maxResultBytes); // D2
      call.result = t.text;
      call.truncated = t.truncated;
      call.isError = r.isError;
    }
  }

  return turns;
}

function extractText(content) {
  if (typeof content === 'string') return content;
  if (!Array.isArray(content)) return '';
  return content
    .filter((p) => p && p.type === 'text')
    .map((p) => p.text ?? '')
    .join('\n');
}

// ---------- 时间重排 ----------

/**
 * 重新分配间隔。
 *
 * 1. 原始间隔（相邻 turn 的 timestamp 差）归一化到 [0,1]
 * 2. 用 lognormal 重新采样，保留「多数短 + 少数长」的形态
 * 3. 整体缩放到目标跨度
 *
 * 为什么不是直接用原始间隔乘以倍数：原始数据里可能有「一天 500 条」的密集段，
 * 直接缩放会把这个密集段也放大 100 倍，变成「每条间隔 10 小时」，反而失真。
 * lognormal 采样是重新生成形态，只保留「有突发」这个统计特征。
 */
function reflow(turns, spanDays, opts) {
  const rng = makeRng(opts.seed);
  const gauss = makeGaussian(rng);

  const n = turns.length;
  if (n === 0) return turns;

  // lognormal 参数：μ 决定典型间隔，σ 决定离散程度
  // 目标：中位数约 30 分钟，长尾能到几天
  const MU = Math.log(30 * 60 * 1000);
  const SIGMA = 1.8;

  let raw = [];
  for (let i = 0; i < n; i++) {
    if (i === 0) {
      raw.push(0);
      continue;
    }
    const g = Math.exp(MU + SIGMA * gauss());
    raw.push(Math.max(1000, g)); // 最小 1 秒
  }

  // 缩放：让总间隔 = 目标跨度
  const targetMs = spanDays * 24 * 3600 * 1000;
  const sum = raw.reduce((a, b) => a + b, 0);
  const scale = sum > 0 ? targetMs / sum : 1;

  // 起点固定：让不同跨度的场景可用同一个绝对时间基准对比
  const t0 = Date.UTC(2024, 0, 1, 0, 0, 0);

  let acc = 0;
  for (let i = 0; i < n; i++) {
    if (i > 0) acc += raw[i] * scale;
    turns[i].elapsedMs = i === 0 ? 0 : Math.round(raw[i] * scale);
    turns[i].atMs = t0 + Math.round(acc);
  }
  return turns;
}

// ---------- 主流程 ----------

async function main() {
  const opts = parseArgs(process.argv);

  if (opts.source !== 'pi-session') {
    throw new Error(
      `暂只支持 pi-session（D3）。locomo / longmem 的解析器待补，` +
        `它们的 tool_calls 为空，schema 是 pi-session 的子集。`,
    );
  }

  process.stderr.write(`读取 ${opts.input} …\n`);
  let turns = await parsePiSession(opts.input, opts);

  if (opts.maxTurns > 0 && turns.length > opts.maxTurns) {
    // 均匀抽样，保留首尾
    const step = turns.length / opts.maxTurns;
    const sampled = [];
    for (let i = 0; i < opts.maxTurns; i++) {
      sampled.push(turns[Math.floor(i * step)]);
    }
    turns = sampled;
  }

  turns = reflow(turns, opts.span, opts);

  const toolCount = turns.reduce((a, t) => a + t.toolCalls.length, 0);
  const resultBytes = turns.reduce(
    (a, t) => a + t.toolCalls.reduce((b, c) => b + c.result.length, 0),
    0,
  );
  const truncated = turns.reduce(
    (a, t) => a + t.toolCalls.filter((c) => c.truncated).length,
    0,
  );

  const scenario = {
    meta: {
      name: path.basename(opts.out, '.json'),
      source: opts.source,
      source_file: opts.input,
      span_days: opts.span,
      turn_count: turns.length,
      tool_call_count: toolCount,
      tool_result_bytes: resultBytes,
      truncated_count: truncated,
      gap_model: opts.gapModel,
      seed: opts.seed,
      generated_at: new Date().toISOString(),
      schema_version: 1,
    },
    turns: turns.map((t, i) => ({
      idx: i,
      at_ms: t.atMs,
      elapsed_ms: t.elapsedMs,
      user: t.user,
      assistant_text: t.assistantText.join('\n'),
      tool_calls: t.toolCalls.map((c) => ({
        name: c.name,
        input: c.input,
        result: c.result,
        truncated: c.truncated,
        is_error: c.isError,
      })),
      // D1：thinking 保留但不归档，执行层忽略
      thinking_len: t.thinking.join('').length,
    })),
    // 查询点由人工或后续工具注入，生成阶段留空
    queries: [],
  };

  fs.mkdirSync(path.dirname(opts.out), { recursive: true });
  fs.writeFileSync(opts.out, JSON.stringify(scenario, null, 2), 'utf8');

  const sizeMb = (fs.statSync(opts.out).size / 1024 / 1024).toFixed(2);
  process.stderr.write(
    `\n写入 ${opts.out}（${sizeMb} MB）\n` +
      `  turn        ${turns.length}\n` +
      `  tool_call   ${toolCount}（截断 ${truncated}）\n` +
      `  结果字节    ${(resultBytes / 1024 / 1024).toFixed(2)} MB\n` +
      `  跨度        ${opts.span} 天\n`,
  );
}

main().catch((e) => {
  console.error('失败：', e.message);
  process.exit(1);
});
