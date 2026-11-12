// 公开基准上的参数寻优（LoCoMo × dayu adapter）
//
// 与 test/bin/tune.cjs 的分工：
//   tune.cjs     自有语料，秒级一轮，用来快速摸清参数敏感性
//   tune-eval.cjs 公开基准，分钟级一轮，用来验证「自有语料上的结论是否成立」
//
// 为什么用单因子（OFAT）而不是坐标下降：
// 基准一轮 3–5 分钟（每题要重灌几百个回合），坐标下降 8 参数 × 4 档 × 2 轮
// 要 64 轮 = 4 小时以上。单因子 13 组约 1 小时，够回答「哪些参数在真实基准
// 上还有效」。
//
// 运行：
//   node test/memory-eval/tune-eval.cjs --sample 20 --workers 4
//   node test/memory-eval/tune-eval.cjs --sample 30 --workers 6 --params total_water_budget,start_top_n

const fs = require('fs');
const path = require('path');
const { spawnSync } = require('child_process');

const paths = require('../lib/paths.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};

const SAMPLE = +arg('sample', 20);
const WORKERS = +arg('workers', 4);
const SEED = +arg('seed', 0);
const CONFIG = arg('config', 'lms');
const DATASET = arg('dataset', 'locomo');

// ---------- 参数网格 ----------
//
// 每项：[参数名, [档位...]]。档位包含 base.toml 的默认值，基线单独跑一次。
// 只保留自有语料寻优里「有作用」和「疑似有作用」的参数，其余不浪费基准时间。
const GRID = {
  // 6.0 是新默认（要够过单跳阻力门槛）。2.5/1.0 留着看「水走不动」时的退化行为。
  total_water_budget: [2.5, 6.0, 10.0, 16.0],
  start_top_n: [3, 5, 10],
  start_ball_relative_threshold: [0.7, 0.85],
  base_loss: [0.2, 0.5],
  supplement_threshold: [0.4, 0.45, 0.55],
  // link_weight 不是 Config 字段，是 dayu-serve 的启动参数，
  // runOne 里单独提出来传给 --link-weight
  link_weight: [0.5, 0.8, 0.9],
};

const ONLY = (arg('params', '') || '').split(',').filter(Boolean);
const SELECTED = ONLY.length
  ? Object.entries(GRID).filter(([k]) => ONLY.includes(k))
  : Object.entries(GRID);

// ---------- 跑一组 ----------

function runOne(overrides, tag) {
  // link_weight 走 serve 的启动参数，其余走 --set
  const { link_weight, ...cfg } = overrides;
  const setArg = Object.entries(cfg)
    .map(([k, v]) => `${k}=${v}`)
    .join(',');

  const args = [
    path.join(paths.TEST_DIR, 'memory-eval', 'run-eval.cjs'),
    '--dataset',
    DATASET,
    '--sample',
    String(SAMPLE),
    '--stratified',
    '--seed',
    String(SEED),
    '--workers',
    String(WORKERS),
    '--config',
    CONFIG,
    '--tag',
    tag,
  ];
  if (setArg) args.push('--set', setArg);
  if (link_weight !== undefined) args.push('--link-weight', String(link_weight));

  const t0 = Date.now();
  const r = spawnSync(process.execPath, args, {
    cwd: paths.REPO_ROOT,
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
  });
  const elapsed = (Date.now() - t0) / 1000;

  if (r.status !== 0) {
    return { error: (r.stderr || r.stdout || '').trim().split('\n').slice(-3).join(' ') };
  }

  // run-eval 把产物写在 test/memory-eval/<run>/<adapter>_*.json
  //
  // 同一 tag 跑多次会留下多个目录，**必须按 mtime 取本次的**：
  // 之前用 `sort()` 按名字排，字典序和创建顺序不一致，读到上一次的
  // 空目录就报「找不到结果 json」（2026-11-12 实际踩过）。
  const evalRoot = path.join(paths.TEST_DIR, 'memory-eval');
  const dirs = fs
    .readdirSync(evalRoot)
    .filter((d) => d.includes(`-${tag}`))
    .map((d) => {
      const full = path.join(evalRoot, d);
      return { full, mtime: fs.statSync(full).mtimeMs };
    })
    // 只认本次运行之后创建的（t0 前留 10s 容差：目录名时间戳可能早于记录点）
    .filter((d) => d.mtime >= t0 - 10_000)
    .sort((a, b) => b.mtime - a.mtime);
  const dir = dirs[0]?.full;
  if (!dir) return { error: `找不到产物目录（tag=${tag}）` };

  const file = fs.readdirSync(dir).find((f) => /^dayu_.*\.json$/.test(f));
  if (!file) return { error: `找不到结果 json（${dir}）` };

  const data = JSON.parse(fs.readFileSync(path.join(dir, file), 'utf8'));
  const m = data.metrics.overall;
  return {
    r1: m['recall@1'],
    r5: m['recall@5'],
    r10: m['recall@10'],
    n: data.metrics.n_answerable,
    elapsed,
    dir: paths.rel(dir),
  };
}

// ---------- 主流程 ----------

function main() {
  console.log(
    `\n[tune-eval] dataset=${DATASET} sample=${SAMPLE} workers=${WORKERS} seed=${SEED} config=${CONFIG}`,
  );
  const total = 1 + SELECTED.reduce((n, [, vs]) => n + vs.length, 0);
  console.log(`[tune-eval] 共 ${total} 组，预计 ${(total * 3).toFixed(0)}–${(total * 6).toFixed(0)} 分钟\n`);

  const rows = [];

  process.stdout.write('[tune-eval] 基线 … ');
  const base = runOne({}, 'tune-base');
  if (base.error) {
    console.log(`失败：${base.error}`);
    process.exit(1);
  }
  console.log(`R@1=${base.r1}% R@5=${base.r5}% R@10=${base.r10}%  (${base.elapsed.toFixed(0)}s)`);
  rows.push({ param: '(baseline)', value: '-', ...base });

  for (const [param, values] of SELECTED) {
    for (const v of values) {
      const tag = `tune-${param.replace(/_/g, '')}-${String(v).replace(/\./g, 'p')}`;
      process.stdout.write(`[tune-eval] ${param}=${v} … `);
      const r = runOne({ [param]: v }, tag);
      if (r.error) {
        console.log(`失败：${r.error}`);
        rows.push({ param, value: v, error: r.error });
        continue;
      }
      const d = (r.r10 - base.r10) / base.r10;
      console.log(
        `R@1=${r.r1}% R@5=${r.r5}% R@10=${r.r10}%  (${d >= 0 ? '+' : ''}${(d * 100).toFixed(1)}% R@10)`,
      );
      rows.push({ param, value: v, ...r });
    }
  }

  // ---------- 汇总 ----------

  const ok = rows.filter((r) => !r.error && r.param !== '(baseline)');

  const md = [
    `| 参数 | 值 | R@1 | R@5 | R@10 | Δ R@10 | 耗时 |`,
    `|:--|--:|--:|--:|--:|--:|--:|`,
    `| (基线) | — | ${base.r1} | ${base.r5} | ${base.r10} | — | ${base.elapsed.toFixed(0)}s |`,
    ...ok.map((r) => {
      const d = ((r.r10 - base.r10) / base.r10) * 100;
      return `| ${r.param} | ${r.value} | ${r.r1} | ${r.r5} | ${r.r10} | ${d >= 0 ? '+' : ''}${d.toFixed(
        1,
      )}% | ${r.elapsed.toFixed(0)}s |`;
    }),
  ].join('\n');

  const ranked = [...ok]
    .map((r) => ({ ...r, d: Math.abs(r.r10 - base.r10) }))
    .sort((a, b) => b.d - a.d);

  const rankMd = [
    `| 排名 | 参数 | 值 | R@10 | 与基线差 |`,
    `|--:|:--|--:|--:|--:|`,
    ...ranked.slice(0, 10).map((r, i) => `| ${i + 1} | ${r.param} | ${r.value} | ${r.r10} | ${r.r10 - base.r10 >= 0 ? '+' : ''}${(r.r10 - base.r10).toFixed(1)}pp |`),
  ].join('\n');

  const outDir = path.join(paths.TEST_DIR, 'memory-eval');
  const stamp = new Date().toISOString().replace(/[:.]/g, '-');
  const jsonPath = path.join(outDir, `tune-${stamp}.json`);
  fs.writeFileSync(jsonPath, JSON.stringify({ sample: SAMPLE, workers: WORKERS, seed: SEED, config: CONFIG, base, rows }, null, 2));

  console.log(`\n### 明细\n\n${md}\n\n### 按 R@10 影响排序\n\n${rankMd}\n`);
  console.log(`[tune-eval] 结果 ${paths.rel(jsonPath)}\n`);
}

main();
