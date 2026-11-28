#!/usr/code/smoke/env node
// 场景矩阵：跑多档跨度 / 多配置，汇总成对比表。
//
// 为什么要矩阵
// ------------
// 单跑一档只能回答「1 年后还行不行」。要知道「从哪一档开始不行」，
// 必须同时跑 7 天 / 30 天 / 1 年 / 2 年 / 3 年，横向对比命中率随跨度的曲线。
//
// 用法
// ----
//   # 只汇总已有结果
//   node test/code/cli.cjs run scenario-pi --scenarios pi-1w,pi-1m,pi-1y
//
//   # 跑完再汇总
//   node test/code/cli.cjs run scenario-pi --scenarios pi-1w,pi-1m --run
//
//   # 多配置：--configs a.toml,b.toml
//   node test/code/cli.cjs run scenario-pi --scenarios pi-1y --configs base.toml,no-merge.toml --run

'use strict';

const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');

const ROOT = path.resolve(__dirname, '../..');
const BIN = path.join(ROOT, 'target/debug/dayu-cli.exe');
const SCEN_DIR = path.join(ROOT, 'test/data/scenarios');
const RUNS_DIR = path.join(ROOT, 'test/runs');

function parseArgs(argv) {
  const out = {
    scenarios: ['pi-1w', 'pi-1m', 'pi-1y', 'pi-2y', 'pi-3y'],
    configs: ['scenario.toml'],
    run: false,
    date: new Date().toISOString().slice(0, 10),
  };
  for (let i = 2; i < argv.length; i++) {
    const a = argv[i];
    const next = () => argv[++i];
    switch (a) {
      case '--scenarios': out.scenarios = next().split(',').map((s) => s.trim()); break;
      case '--configs': out.configs = next().split(',').map((s) => s.trim()); break;
      case '--run': out.run = true; break;
      case '--date': out.date = next(); break;
      default: throw new Error(`未知参数：${a}`);
    }
  }
  return out;
}

function runOne(scenario, configName) {
  const input = path.join(SCEN_DIR, `${scenario}.json`);
  const config = path.join(SCEN_DIR, configName);
  const tag = `${scenario}__${path.basename(configName, '.toml')}`;
  const out = path.join(RUNS_DIR, `${tag}.json`);
  const store = path.join(RUNS_DIR, `${tag}.tdb`);

  if (!fs.existsSync(input)) throw new Error(`场景不存在：${input}`);
  if (!fs.existsSync(config)) throw new Error(`配置不存在：${config}`);

  // 每次清库：上一轮残留的球会污染这一轮
  for (const f of fs.readdirSync(RUNS_DIR)) {
    if (f.startsWith(`${tag}.tdb`)) {
      fs.unlinkSync(path.join(RUNS_DIR, f));
    }
  }

  console.error(`\n=== ${tag} ===`);
  const t0 = Date.now();
  execFileSync(
    BIN,
    ['--config', config, '--store', store, 'scenario', '--input', input, '--out', out],
    {
      stdio: 'inherit',
      env: { ...process.env, RUST_LOG: 'warn' },
      timeout: 4 * 3600 * 1000,
    },
  );
  const secs = ((Date.now() - t0) / 1000).toFixed(0);
  console.error(`=== ${tag} 完成，${secs}s ===`);

  // 清理库：结果已写进 json，tdb 留着占空间
  for (const f of fs.readdirSync(RUNS_DIR)) {
    if (f.startsWith(`${tag}.tdb`)) {
      fs.unlinkSync(path.join(RUNS_DIR, f));
    }
  }

  return out;
}

function summarize(outPath) {
  if (!fs.existsSync(outPath)) return null;
  const r = JSON.parse(fs.readFileSync(outPath, 'utf8'));
  const m = r.meta;
  return {
    scenario: m.scenario,
    span_days: m.span_days,
    archived: m.archived_turns,
    archived_mb: (m.archived_bytes / 1024 / 1024).toFixed(1),
    errors: m.archive_errors,
    queries: m.query_count,
    hits: m.hit_count,
    hit_rate: (m.hit_rate * 100).toFixed(1),
    avg_ms: m.avg_recall_ms.toFixed(0),
    sweeps: m.sweeps.map((s) => `${s.turn_idx}:${s.archived}/${s.revived}`).join(' ') || '—',
  };
}

function main() {
  const opts = parseArgs(process.argv);
  fs.mkdirSync(RUNS_DIR, { recursive: true });

  const outs = [];
  for (const cfg of opts.configs) {
    for (const sc of opts.scenarios) {
      const tag = `${sc}__${path.basename(cfg, '.toml')}`;
      const out = path.join(RUNS_DIR, `${tag}.json`);
      if (opts.run) {
        runOne(sc, cfg);
      }
      outs.push({ tag, out });
    }
  }

  // 汇总表
  const rows = [];
  for (const { tag, out } of outs) {
    const s = summarize(out);
    if (s) rows.push({ tag, ...s });
  }

  if (rows.length === 0) {
    console.error('\n没有可汇总的结果。加 --run 先跑。');
    process.exit(1);
  }

  console.log('\n## 场景矩阵\n');
  console.log('| 场景 | 跨度(天) | 归档 | 归档(MB) | 错误 | 查询 | 命中 | 命中率 | 平均recall(ms) | sweep(归档/唤醒) |');
  console.log('|:--|--:|--:|--:|--:|--:|--:|--:|--:|:--|');
  for (const r of rows) {
    console.log(
      `| ${r.tag} | ${r.span_days} | ${r.archived} | ${r.archived_mb} | ${r.errors} | ${r.queries} | ${r.hits} | ${r.hit_rate}% | ${r.avg_ms} | ${r.sweeps} |`,
    );
  }

  // 写 markdown
  const md = [];
  md.push(`# 场景矩阵 · ${opts.date}\n`);
  md.push('| 场景 | 跨度(天) | 归档 | 归档(MB) | 错误 | 查询 | 命中 | 命中率 | 平均recall(ms) | sweep(归档/唤醒) |');
  md.push('|:--|--:|--:|--:|--:|--:|--:|--:|--:|:--|');
  for (const r of rows) {
    md.push(
      `| ${r.tag} | ${r.span_days} | ${r.archived} | ${r.archived_mb} | ${r.errors} | ${r.queries} | ${r.hits} | ${r.hit_rate}% | ${r.avg_ms} | ${r.sweeps} |`,
    );
  }
  const mdPath = path.join(RUNS_DIR, `matrix-${opts.date}.md`);
  fs.writeFileSync(mdPath, md.join('\n'), 'utf8');
  console.error(`\n矩阵 → ${mdPath}`);
}

main();
