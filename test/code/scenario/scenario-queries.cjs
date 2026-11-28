#!/usr/code/smoke/env node
// 给场景补查询点。
//
// 为什么单独一步
// --------------
// 生成器只负责「把原始对话变成带时间的 turn 序列」，查询点是评测问题，和生成无关。
// 分开之后，可以换不同的问题集跑同一个场景（消融实验）。
//
// 查询点怎么来的
// --------------
// 不用 LLM 生成，避免引入主观性。做法是「从历史里挑稀有标识符」：
//
//   1. 扫所有 turn 的 user / assistant / tool_call input，抽出候选标识符
//      （路径、函数名、错误码、版本号）
//   2. 对每个 query turn i，只在 turn < i 的范围内统计
//   3. 挑「在 i 之后不再出现、在 i 之前只出现少数几次」的标识符作为 expect
//
// 这样构造的问题有明确的时间边界：expect 一定在查询点之前出现过，
// 后面没再提。如果模型在 1 年后还能召回它，说明是记忆不是运气。
//
// 用法
// ----
//   node test/code/scenario/scenario-queries.cjs --input test/data/scenarios/pi-1y.json \
//       --out test/data/scenarios/pi-1y.json --every 40 --per 2

'use strict';

const fs = require('fs');

function parseArgs(argv) {
  const out = { input: null, out: null, every: 40, per: 2, minLen: 6 };
  for (let i = 2; i < argv.length; i++) {
    const a = argv[i];
    const next = () => argv[++i];
    switch (a) {
      case '--input': out.input = next(); break;
      case '--out': out.out = next(); break;
      case '--every': out.every = Number(next()); break;
      case '--per': out.per = Number(next()); break;
      case '--min-len': out.minLen = Number(next()); break;
      default: throw new Error(`未知参数：${a}`);
    }
  }
  if (!out.input) throw new Error('缺少 --input');
  if (!out.out) out.out = out.input;
  return out;
}

// ---------- 候选标识符抽取 ----------

// 路径：先试完整 Windows / POSIX 路径，再退到片段
const RE_PATH_WIN = /[A-Za-z]:[\\/](?:[^\s"'`)\]|,;]{1,120})/g;
const RE_PATH_POSIX = /\/(?:[\w.-]+\/){2,}[\w.-]+/g;
// 标识符：snake_case / camelCase / 带扩展名
const RE_IDENT = /\b[a-zA-Z_][a-zA-Z0-9_]{3,40}(?:\.[a-zA-Z0-9_]+)?\b/g;
// 错误码：E0599 / TS2345 / HTTP 404
const RE_CODE = /\b(?:E\d{4}|TS\d{4}|HTTP \d{3})\b/g;

function extractCandidates(text, minLen) {
  const found = new Set();
  const push = (s) => {
    const t = s.trim();
    if (t.length < minLen || t.length > 100) return;
    // 丢掉明显被截断的路径：以单个字母结尾（`D:/a/b/c/d` 这种是工具输出截断的产物，
    // 库里存的是完整路径，拿截断版做 expect 永远匹配不上）
    if (/^[A-Za-z]:[\\/]/.test(t) && /[\\/][A-Za-z]$/.test(t)) return;
    if (/^\//.test(t) && /\/[A-Za-z]$/.test(t)) return;
    found.add(t);
  };
  for (const m of text.matchAll(RE_PATH_WIN)) push(m[0]);
  for (const m of text.matchAll(RE_PATH_POSIX)) push(m[0]);
  for (const m of text.matchAll(RE_CODE)) push(m[0]);
  // 标识符只保留「看起来是专名」的：含下划线、含点、或全大写
  for (const m of text.matchAll(RE_IDENT)) {
    const s = m[0];
    if (/[_]/.test(s) || /\./.test(s) || /^[A-Z]{3,}$/.test(s)) push(s);
  }
  return [...found];
}

/**
 * 从 `turn < limit` 的范围内找一句包含 `needle` 的话。
 *
 * 优先级：user 原话 > assistant 文本 > tool 结果。
 * user 原话最像「真人会再问一次的问题」，tool 结果里的路径很难构成自然句子。
 */
function findContextSentence(turns, limit, needle) {
  const tryText = (text) => {
    if (!text || !text.includes(needle)) return null;
    // 按句末标点 + 换行切，取包含 needle 的那一句
    const parts = String(text).split(/(?<=[。！？.!?\n])\s*/);
    for (const p of parts) {
      if (p.includes(needle) && p.trim().length >= 10) {
        return p.trim();
      }
    }
    // 切不开就取 needle 前后各 80 字
    const idx = text.indexOf(needle);
    return text.slice(Math.max(0, idx - 80), idx + needle.length + 80).trim();
  };

  for (let j = limit - 1; j >= 0; j--) {
    const t = turns[j];
    const fromUser = tryText(t.user);
    if (fromUser) return fromUser;
  }
  for (let j = limit - 1; j >= 0; j--) {
    const t = turns[j];
    const fromAsst = tryText(t.assistant_text);
    if (fromAsst) return fromAsst;
  }
  // 退到工具结果：大部分稀有标识符（路径 / 函数名）只在工具输出里出现
  for (let j = limit - 1; j >= 0; j--) {
    const t = turns[j];
    for (const c of t.tool_calls ?? []) {
      const fromTool = tryText(c.result);
      if (fromTool) return fromTool;
    }
  }
  return null;
}

function main() {
  const opts = parseArgs(process.argv);
  const scenario = JSON.parse(fs.readFileSync(opts.input, 'utf8'));
  const turns = scenario.turns;

  // 预扫：每个 turn 的候选集
  const perTurn = turns.map((t) => {
    const parts = [t.user ?? '', t.assistant_text ?? ''];
    for (const c of t.tool_calls ?? []) {
      parts.push(JSON.stringify(c.input ?? {}));
      parts.push(c.result ?? '');
    }
    return new Set(extractCandidates(parts.join('\n'), opts.minLen));
  });

  const queries = [];
  // 同一个 expect 只用一个：它在多个查询点都「之后不再出现」，会重复构造同一题
  const used = new Set();

  for (let i = opts.every; i < turns.length; i += opts.every) {
    // 只在 i 之前统计
    const before = new Map(); // 候选 → 出现次数
    const after = new Set();
    for (let j = 0; j < i; j++) {
      for (const c of perTurn[j]) before.set(c, (before.get(c) ?? 0) + 1);
    }
    for (let j = i; j < turns.length; j++) {
      for (const c of perTurn[j]) after.add(c);
    }

    // 只保留「i 之后不再出现」的候选 —— 保证它是被遗忘的那批
    const forgotten = [...before.entries()].filter(([c]) => !after.has(c));

    // 优先选「出现次数少」的；候选池开大，因为后面的 findContextSentence 可能找不到上下文
    forgotten.sort((a, b) => a[1] - b[1]);
    const pool = forgotten
      .filter(([c, n]) => n >= 1 && n <= 4 && !used.has(c))
      .slice(0, opts.per * 8)
      .map(([c]) => c);

    if (pool.length === 0) continue;

    let added = 0;
    for (const expect of pool) {
      if (added >= opts.per) break;
      // 查询文本：用**包含 expect 的那句话**，而不是该 turn 的 user 原文。
      //
      // 第一版用 user 原文，结果 39 个查询 0 命中——因为 query 是「流经水管损失」，
      // expect 是某个路径，两者语义无关，embedding 根本不会把路径召回。
      // 改成「包含 expect 的上下文句子」，query 与 expect 才有语义关联。
      const ctx = findContextSentence(turns, i, expect);
      if (!ctx) continue;
      const qtext = ctx.slice(0, 300);
      used.add(expect);
      added++;

      queries.push({
        turn_idx: i,
        text: qtext,
        expect,
        // 这个 expect 在查询点之前出现几次、之后是否彻底消失
        prior_count: before.get(expect) ?? 0,
        is_forgotten: true,
      });
    }
  }

  scenario.queries = queries;
  scenario.meta.query_count = queries.length;
  scenario.meta.query_every = opts.every;

  fs.writeFileSync(opts.out, JSON.stringify(scenario, null, 2), 'utf8');

  const spanDays = scenario.meta.span_days;
  console.error(
    `写入 ${opts.out}\n  查询点 ${queries.length}（每 ${opts.every} turn 取一组，每组 ${opts.per} 个）\n  跨度 ${spanDays} 天`,
  );
}

main();
