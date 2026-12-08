#!/usr/bin/env node
/**
 * 回放结果 → 人工审阅报告
 *
 * 把 `replay.json` 转成可读的 Markdown：每轮用户原话 + 当时召回的记忆。
 * 判断标准只有一条：**看着原文，这段召回准不准、有没有该联想到的没联想到**。
 * 不做自动打分——字符串相似度对这种任务毫无意义。
 *
 * 用法：
 *   node agent-extensions/dayu-dsh-plugin/bin/report.mjs --in test/artifacts/replay-full
 */

import { readFile, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';

function arg(name, fallback = null) {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 && process.argv[i + 1] && !process.argv[i + 1].startsWith('--')
    ? process.argv[i + 1]
    : fallback;
}

/** 注入文本里每个球都以「关于「...」，我记得」开头，剥掉前缀只看内容 */
function cleanBlock(text) {
  return text
    .replace(/^关于「[^」]*」，我记得[:：]?\s*/gm, '')
    .trim();
}

async function main() {
  const dir = resolve(arg('in', 'test/artifacts/replay-full'));
  const raw = JSON.parse(await readFile(join(dir, 'replay.json'), 'utf8'));
  const { meta, turns } = raw;

  const empty = turns.filter((t) => !t.injected.trim()).length;
  const withMem = turns.length - empty;

  const lines = [
    `# 回放报告：${meta.session_id}`,
    '',
    `- 场景：\`${meta.scenario}\``,
    `- profile：\`${meta.profile}\``,
    `- 轮数：${meta.turns}（有召回 ${withMem}，空召回 ${empty}）`,
    `- 耗时：${meta.total_secs}s（召回 ${meta.recall_ms_avg}ms / 归档 ${meta.archive_ms_avg}ms 每轮）`,
    `- 失败：${meta.failures}`,
    '',
    '---',
    '',
  ];

  for (const t of turns) {
    const at = t.at_ms ? new Date(t.at_ms).toISOString().slice(0, 16).replace('T', ' ') : '—';
    lines.push(`## [${t.turn_idx}] ${at}`);
    lines.push('');
    lines.push(`**用户**：${t.user || '（无）'}`);
    lines.push('');
    if (t.injected.trim()) {
      lines.push('**召回**：');
      lines.push('');
      lines.push('```');
      lines.push(cleanBlock(t.injected));
      lines.push('```');
    } else {
      lines.push('**召回**：（空）');
    }
    lines.push('');
  }

  const outPath = join(dir, 'report.md');
  await writeFile(outPath, lines.join('\n'), 'utf8');
  console.log(`报告：${outPath}`);
  console.log(`  ${turns.length} 轮，有召回 ${withMem}，空召回 ${empty}`);
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
