// 参数寻优：六条结论里「真正有效」的 8 个参数，找最佳配合
//
// 为什么用坐标下降而不是全组合：
// 8 参数 × 4–5 档 = 5^8 = 39 万次。坐标下降是 8 × 5 × 轮数，两轮约 80 次，
// 且每步的结论可归因（「这个参数从 X 改到 Y 让 F1 涨了 Z」）。
//
// 为什么固定 strong_cue_threshold、只调 multiplier：
// 敏感度扫描显示两者幅度逐位相同——同一个二值开关的两端，同时动会互相抵消。
//
// 评价指标：
//   主指标 F1@0.6 = 2PR/(P+R)，阈值 0.6 是实测下唯一有分辨力的档位
//   参考 召回@0.7、点亮球数、注入球数
//
// 运行：
//   node test/code/bench/tune.cjs --balls 1000 --queries 30
//   node test/code/bench/tune.cjs --balls 1000 --rounds 3

const fs = require('fs');
const path = require('path');

const paths = require('../lib/paths.cjs');
const harness = require('../lib/harness.cjs');
const metrics = require('../lib/metrics.cjs');
const { expandCorpus, buildEdges, baseOf } = require('../lib/corpus.cjs');
const { QUERIES } = require('../tools/corpus.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};

const PROFILE = arg('profile', 'lms');
const N_BALLS = +arg('balls', 1000);
const N_QUERIES = +arg('queries', 30);
const ROUNDS = +arg('rounds', 2);
const MAIN_THRESHOLD = 0.6;

// 固定某些参数（不参与搜索）：用于验证「A 固定后 B 是否还有作用」
// 格式：--fix total_water_budget=1.0,base_loss=0.2
const FIXED = Object.fromEntries(
  (arg('fix', '') || '')
    .split(',')
    .filter(Boolean)
    .map((kv) => {
      const [k, v] = kv.split('=');
      return [k, Number(v)];
    }),
);

// ---------- 参数空间 ----------
//
// 只包含敏感度扫描里排前 8 的参数。每个参数给 4–5 档，覆盖「明显过小 / 默认 /
// 明显过大」，中间留一档用来判断是否单调。
const SPACE = {
  total_water_budget: [0.5, 1.0, 2.5, 4.0, 8.0],
  base_loss: [0.05, 0.1, 0.2, 0.35, 0.5],
  strong_cue_multiplier: [1.0, 2.0, 3.0, 5.0],
  start_top_n: [3, 5, 8, 10],
  start_ball_relative_threshold: [0.5, 0.7, 0.85, 0.95],
  start_dedupe_threshold: [0.8, 0.9, 0.95, 0.99],
  supplement_threshold: [0.3, 0.4, 0.45, 0.55],
  supplement_ratio: [0.1, 0.2, 0.4],
};

/** 默认值（与 base.toml 一致），作为坐标下降的起点 */
const DEFAULT = {
  total_water_budget: 2.5,
  base_loss: 0.2,
  strong_cue_multiplier: 3.0,
  start_top_n: 5,
  start_ball_relative_threshold: 0.85,
  start_dedupe_threshold: 0.95,
  supplement_threshold: 0.45,
  supplement_ratio: 0.2,
};

// ---------- 库文件操作 ----------

function storeFiles(dbPath) {
  const dir = path.dirname(dbPath);
  const stem = path.basename(dbPath);
  return fs
    .readdirSync(dir)
    .filter((f) => f === stem || f.startsWith(`${stem}.`))
    .map((f) => path.join(dir, f));
}

function copyStore(from, to) {
  const fromStem = path.basename(from);
  for (const src of storeFiles(from)) {
    const dst = path.join(path.dirname(to), path.basename(src).replace(fromStem, path.basename(to)));
    fs.copyFileSync(src, dst);
  }
}

function removeStore(dbPath) {
  for (const f of storeFiles(dbPath)) fs.unlinkSync(f);
}

// ---------- 建库 ----------

async function build(run, balls, ballVecs) {
  const { api } = await harness.init({ profile: PROFILE, run });
  const edges = buildEdges(balls);
  const ids = [];

  for (let i = 0; i < balls.length; i += 2000) {
    const slice = balls.slice(i, i + 2000);
    const got = await api.createBallsBatch(
      slice.map((b) => b.text),
      ballVecs.slice(i, i + 2000),
      slice.map(() => 1.0),
    );
    ids.push(...got);
  }

  const a = [];
  const b = [];
  const w = [];
  for (let i = 0; i < edges.a.length; i++) {
    const ia = edges.a[i];
    const ib = edges.b[i];
    if (ids[ia] === undefined || ids[ib] === undefined || ids[ia] === ids[ib]) continue;
    a.push(ids[ia]);
    b.push(ids[ib]);
    w.push(edges.w[i]);
  }
  if (a.length) await api.linkBallsBatch(a, b, w);

  // 球 id → 基础句下标。expandCorpus 会把 375 句铺成 n 条（加口语前缀），
  // 指标必须按基础句去重——否则 1000 球时每句 2.7 份副本，相关集虚胖，
  // 召回率恒低，任何参数都看不出差异。
  const baseIndex = new Map();
  const idToBase = new Map();
  const ballBase = [];
  balls.forEach((b, i) => {
    const key = baseOf(b.text);
    if (!baseIndex.has(key)) baseIndex.set(key, baseIndex.size);
    const bi = baseIndex.get(key);
    ballBase.push(bi);
    if (ids[i] !== undefined) idToBase.set(ids[i], bi);
  });

  api.shutdown();
  return { idToBase, ballBase, baseCount: baseIndex.size };
}

// ---------- 评估一组参数 ----------

async function evaluate(baseRun, overrides, queryVecs, ballVecs, queries, idToBase, ballBase) {
  const dir = path.dirname(baseRun.dbPath);
  const stem = path.basename(baseRun.dbPath);
  const dbPath = path.join(dir, `tune-${Date.now()}-${Math.random().toString(36).slice(2, 7)}.tdb`);

  copyStore(baseRun.dbPath, dbPath);
  try {
    const { api } = await harness.init({ profile: PROFILE, run: { ...baseRun, dbPath }, reuseDb: true, overrides });

    let lit = 0;
    const perThreshold = new Map([
      [0.6, { hit: 0, relevant: 0, injected: 0 }],
      [0.7, { hit: 0, relevant: 0, injected: 0 }],
    ]);
    let injectedTotal = 0;

    for (let qi = 0; qi < queries.length; qi++) {
      const r = await api.recall(queries[qi].q, 1.0);
      const injectedBalls = new Set();
      for (const blk of r.blocks) {
        for (const id of blk.ballIds ?? blk.ball_ids ?? []) injectedBalls.add(id);
      }
      injectedTotal += injectedBalls.size;
      lit += r.stats.litCount ?? r.stats.lit_count;

      // 去重口径：球 → 基础句
      const injectedBase = new Set();
      for (const id of injectedBalls) {
        const bi = idToBase.get(id);
        if (bi !== undefined) injectedBase.add(bi);
      }

      for (const [t, acc] of perThreshold) {
        const relevantBase = new Set();
        for (let i = 0; i < ballVecs.length; i++) {
          if (metrics.cosine(queryVecs[qi], ballVecs[i]) > t) {
            relevantBase.add(ballBase[i]);
          }
        }
        if (relevantBase.size === 0) continue;
        let hit = 0;
        for (const bi of injectedBase) if (relevantBase.has(bi)) hit++;
        acc.hit += hit;
        acc.relevant += relevantBase.size;
        acc.injected += injectedBase.size;
      }
    }

    api.shutdown();

    const a06 = perThreshold.get(0.6);
    const a07 = perThreshold.get(0.7);
    const recall06 = a06.relevant ? a06.hit / a06.relevant : NaN;
    const recall07 = a07.relevant ? a07.hit / a07.relevant : NaN;
    const precision06 = a06.injected ? a06.hit / a06.injected : NaN;
    const injectedAvg = injectedTotal / queries.length;
    const relevant06 = a06.relevant / queries.length;

    return {
      recall06,
      recall07,
      precision06,
      // F1 用召回@0.6 与精确@0.6：两者都在 [0,1]，F1 惩罚「靠多注入刷召回」
      f1: Number.isNaN(recall06) || Number.isNaN(precision06) || recall06 + precision06 === 0
        ? 0
        : (2 * recall06 * precision06) / (recall06 + precision06),
      lit: lit / queries.length,
      injected: injectedAvg,
      relevant06,
    };
  } finally {
    removeStore(dbPath);
  }
}

// ---------- 主流程 ----------

async function main() {
  const balls = expandCorpus(N_BALLS);
  const queries = QUERIES.slice(0, N_QUERIES);
  console.log(`\n[tune] profile=${PROFILE} balls=${balls.length} queries=${queries.length} rounds=${ROUNDS}`);

  const baseRun = paths.newRun('tune', `${PROFILE}-${N_BALLS}`);
  const probe = await harness.init({ profile: PROFILE, run: paths.newRun('tune', `${PROFILE}-probe`) });
  const ballDataset = harness.adhocDataset(`tune-balls-${balls.length}`, balls.map((b) => b.text));
  const queryDataset = harness.adhocDataset('tune-queries', queries.map((q) => q.q));
  const ballVecs = (await harness.embed(balls.map((b) => b.text), { identity: probe.identity, dataset: ballDataset })).vectors;
  const queryVecs = (await harness.embed(queries.map((q) => q.q), { identity: probe.identity, dataset: queryDataset })).vectors;
  probe.api.shutdown();

  const { idToBase, ballBase, baseCount } = await build(baseRun, balls, ballVecs);
  console.log('[tune] 库已就绪\n');

  const log = [];
  const base = await evaluate(baseRun, FIXED, queryVecs, ballVecs, queries, idToBase, ballBase);
  console.log(
    `[tune] 基线 F1=${base.f1.toFixed(3)} R@0.6=${metrics.pct(base.recall06)} R@0.7=${metrics.pct(
      base.recall07,
    )} lit=${base.lit.toFixed(1)} inj=${base.injected.toFixed(1)}`,
  );
  log.push({ round: 0, param: '(baseline)', value: '-', ...base });

  let current = { ...DEFAULT, ...FIXED };
  let best = base;

  for (let round = 1; round <= ROUNDS; round++) {
    console.log(`\n[tune] ── 第 ${round} 轮 ──`);
    let improved = false;

    for (const [param, values] of Object.entries(SPACE)) {
      if (param in FIXED) {
        console.log(`  ${param}: 固定 ${FIXED[param]}`);
        continue;
      }
      let localBest = { value: current[param], score: best };
      const tried = [];

      for (const v of values) {
        if (v === current[param]) {
          tried.push({ v, ...best, note: '当前值' });
          continue;
        }
        const overrides = { ...current, [param]: v };
        const r = await evaluate(baseRun, overrides, queryVecs, ballVecs, queries, idToBase, ballBase);
        tried.push({ v, ...r });
        log.push({ round, param, value: v, ...r });
        if (r.f1 > localBest.score.f1 + 1e-9) localBest = { value: v, score: r };
      }

      const before = current[param];
      if (localBest.value !== before) {
        current[param] = localBest.value;
        best = localBest.score;
        improved = true;
        console.log(
          `  ${param}: ${before} → ${localBest.value}  F1 ${base.f1.toFixed(3)} → ${best.f1.toFixed(3)}  ` +
            `R@0.6=${metrics.pct(best.recall06)} lit=${best.lit.toFixed(1)}`,
        );
      } else {
        console.log(`  ${param}: 保持 ${before}  (F1 ${best.f1.toFixed(3)})`);
      }
    }

    if (!improved) {
      console.log(`\n[tune] 第 ${round} 轮无改进，收敛`);
      break;
    }
  }

  // ---------- 输出 ----------

  const md = [
    `| 参数 | 基线 | 最优 | 变化 |`,
    `|:--|--:|--:|:--|`,
    ...Object.keys(SPACE).map((k) => {
      const d = current[k] - DEFAULT[k];
      return `| ${k} | ${DEFAULT[k]} | **${current[k]}** | ${d === 0 ? '—' : d > 0 ? `+${d.toFixed(2)}` : d.toFixed(2)} |`;
    }),
  ].join('\n');

  const cmp = [
    `| 指标 | 基线 | 最优 | 变化 |`,
    `|:--|--:|--:|--:|`,
    `| F1@0.6 | ${base.f1.toFixed(3)} | **${best.f1.toFixed(3)}** | ${(((best.f1 - base.f1) / base.f1) * 100).toFixed(1)}% |`,
    `| 召回@0.6 | ${metrics.pct(base.recall06)} | **${metrics.pct(best.recall06)}** | — |`,
    `| 召回@0.7 | ${metrics.pct(base.recall07)} | **${metrics.pct(best.recall07)}** | — |`,
    `| 精确@0.6 | ${metrics.pct(base.precision06)} | ${metrics.pct(best.precision06)} | — |`,
    `| 点亮球数 | ${base.lit.toFixed(1)} | ${best.lit.toFixed(1)} | — |`,
    `| 注入球数 | ${base.injected.toFixed(1)} | ${best.injected.toFixed(1)} | — |`,
  ].join('\n');

  const outDir = path.join(paths.DATA_DIR, 'runs');
  fs.mkdirSync(outDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, '-');
  const jsonPath = path.join(outDir, `tune-${PROFILE}-${N_BALLS}-${stamp}.json`);
  fs.writeFileSync(
    jsonPath,
    JSON.stringify({ profile: PROFILE, balls: N_BALLS, queries: N_QUERIES, default: DEFAULT, best: current, base, top: best, log }, null, 2),
  );

  console.log(`\n### 参数变化\n\n${md}\n\n### 指标对比\n\n${cmp}\n`);
  console.log(`[tune] 结果 ${paths.rel(jsonPath)}\n`);
}

main().catch((e) => {
  console.error('[tune] FAILED', e);
  process.exit(1);
});
