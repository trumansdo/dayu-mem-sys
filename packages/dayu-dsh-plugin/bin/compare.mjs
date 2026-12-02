#!/usr/bin/env node
// 对比多组回放结果，产出三份 Markdown。
//
// 1. SUMMARY.md —— 五组指标的横向表格
// 2. review.md  —— 单组逐轮对照（用户原话 + 召回内容 + 判断栏）
// 3. diff.md    —— 同一轮在不同组里的召回差异（只看有差异的轮）
//
// 用法：
//   node compare.mjs --dir test/artifacts/exp
//   node compare.mjs --dir test/artifacts/exp --review a-baseline --review-limit 100

import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

function parseArgs(argv) {
  const out = { dir: 'test/artifacts/exp', review: null, reviewLimit: 0 };
  for (let i = 0; i < argv.length; i += 1) {
    const k = argv[i];
    if (k === '--dir') out.dir = argv[++i];
    else if (k === '--review') out.review = argv[++i];
    else if (k === '--review-limit') out.reviewLimit = Number(argv[++i]);
  }
  return out;
}

function load(dir, name) {
  try {
    return JSON.parse(readFileSync(join(dir, name, 'replay.json'), 'utf8'));
  } catch {
    return null;
  }
}

// 注入文本里每个块的起始标记。用于数「这一轮给了模型几段记忆」。
const BLOCK_MARK = /^(\[记忆\]|另外，|还有些模糊的印象)/gm;

function blocksOf(text) {
  return (String(text || '').match(BLOCK_MARK) || []).length;
}

function summarize(name, r) {
  const turns = r.turns;
  const lens = turns.map((t) => String(t.injected || '').length);
  const nonEmpty = lens.filter((l) => l > 0);
  const sorted = [...nonEmpty].sort((a, b) => a - b);
  const avg = (xs) => (xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : 0);
  return {
    name,
    turns: turns.length,
    recall: r.meta.recall_ms_avg,
    archive: r.meta.archive_ms_avg,
    secs: r.meta.total_secs,
    failures: r.meta.failures,
    chars: Math.round(avg(nonEmpty)),
    median: sorted.length ? sorted[Math.floor(sorted.length / 2)] : 0,
    max: sorted.length ? sorted[sorted.length - 1] : 0,
    empty: lens.length - nonEmpty.length,
    blocks: avg(turns.map((t) => blocksOf(t.injected))).toFixed(2),
  };
}

function summaryTable(rows) {
  const head = '| 组 | 轮数 | 召回ms | 归档ms | 总时长s | 失败 | 注入字(均值) | 中位 | 最大 | 块数 | 空召回 |';
  const sep = '|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|';
  const body = rows
    .map(
      (r) =>
        `| ${r.name} | ${r.turns} | ${r.recall.toFixed(1)} | ${r.archive.toFixed(1)} | ${r.secs.toFixed(0)} | ${r.failures} | ${r.chars} | ${r.median} | ${r.max} | ${r.blocks} | ${r.empty} |`,
    )
    .join('\n');
  return `${head}\n${sep}\n${body}\n`;
}

// 逐轮对照：召回内容按块拆开，每块单独一段，便于对着原话判断。
function reviewDoc(name, r, limit) {
  const turns = limit > 0 ? r.turns.slice(0, limit) : r.turns;
  const parts = [
    `# ${name} 逐轮对照`,
    '',
    `场景 ${r.meta.scenario}`,
    `${r.turns.length} 轮，召回均值 ${r.meta.recall_ms_avg.toFixed(1)}ms，归档均值 ${r.meta.archive_ms_avg.toFixed(1)}ms。`,
    '',
    '判断栏说明：**准** = 召回的确实是这轮要用的上下文；**联想** = 不是直接答案但有合理关联；**无关** = 纯粹噪声。',
    '',
  ];
  for (const t of turns) {
    const inj = String(t.injected || '').trim();
    parts.push(`## [${t.turn_idx}] ${String(t.user || '').replace(/\n+/g, ' ').slice(0, 120)}`);
    parts.push('');
    if (!inj) {
      parts.push('> （空召回）');
    } else {
      for (const chunk of inj.split(/\n{2,}/)) {
        parts.push('```');
        parts.push(chunk.slice(0, 1200));
        parts.push('```');
      }
    }
    parts.push('');
    parts.push('判断：☐准 ☐联想 ☐无关　备注：');
    parts.push('');
  }
  return parts.join('\n');
}

// 同一轮在不同组里的召回差异。只输出至少两组不同的轮次。
function diffDoc(loaded) {
  const base = loaded[0];
  const parts = [
    '# 组间差异',
    '',
    `以 ${base.name} 为基准，列出其它组召回文本不同的轮次。`,
    '',
  ];
  for (const other of loaded.slice(1)) {
    const differing = [];
    const n = Math.min(base.data.turns.length, other.data.turns.length);
    for (let i = 0; i < n; i += 1) {
      const a = String(base.data.turns[i].injected || '');
      const b = String(other.data.turns[i].injected || '');
      if (a !== b) differing.push(i);
    }
    parts.push(`## ${other.name} vs ${base.name}`);
    parts.push('');
    parts.push(`${n} 轮中 ${differing.length} 轮召回不同（${((differing.length / n) * 100).toFixed(1)}%）。`);
    parts.push('');
    for (const i of differing.slice(0, 20)) {
      const a = String(base.data.turns[i].injected || '');
      const b = String(other.data.turns[i].injected || '');
      parts.push(`### [${i}] ${String(base.data.turns[i].user || '').replace(/\n+/g, ' ').slice(0, 80)}`);
      parts.push('');
      parts.push(`- ${base.name}：${a.length} 字 / ${blocksOf(a)} 块`);
      parts.push(`- ${other.name}：${b.length} 字 / ${blocksOf(b)} 块`);
      parts.push('');
      parts.push('```');
      parts.push(b.slice(0, 800));
      parts.push('```');
      parts.push('');
    }
    if (differing.length > 20) {
      parts.push(`（其余 ${differing.length - 20} 轮略）`);
      parts.push('');
    }
  }
  return parts.join('\n');
}

const args = parseArgs(process.argv.slice(2));
const names = [
  'a-baseline',
  'b-tight-budget',
  'c-loose-budget',
  'd-multi-start',
  'e-fast-decay',
  'f-multi-start-wide',
];

const loaded = names
  .map((n) => ({ name: n, data: load(args.dir, n) }))
  .filter((x) => x.data);

if (loaded.length === 0) {
  console.error(`没有在 ${args.dir} 下找到任何 replay.json`);
  process.exit(1);
}

const rows = loaded.map((x) => summarize(x.name, x.data));
writeFileSync(join(args.dir, 'SUMMARY.md'), `# 配置对比\n\n${summaryTable(rows)}\n`);
console.log(`SUMMARY.md 已写（${rows.length} 组）`);

if (args.review) {
  const target = loaded.find((x) => x.name === args.review);
  if (!target) {
    console.error(`找不到组 ${args.review}`);
    process.exit(1);
  }
  const doc = reviewDoc(args.review, target.data, args.reviewLimit);
  writeFileSync(join(args.dir, args.review, 'review.md'), doc);
  console.log(`${args.review}/review.md 已写（${args.reviewLimit || target.data.turns.length} 轮）`);
}

if (loaded.length > 1) {
  writeFileSync(join(args.dir, 'diff.md'), diffDoc(loaded));
  console.log('diff.md 已写');
}
