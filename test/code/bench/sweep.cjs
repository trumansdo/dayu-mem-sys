// 参数敏感度扫描：哪些配置真正影响「点亮球数」
//
// 单因子扫描（OFAT）：每次只改一个参数，其余保持默认。相比全因子组合，
// 它能直接回答「这个参数值不值得调」，而不是「这堆参数里哪个组合最好」。
// 后者在 20+ 参数下要跑上万次，且结果无法归因。
//
// 每个配置用**独立的库副本**：结算会写库（强化球、加粗管道），共用一份库
// 会让后跑的配置继承前面配置留下的痕迹。
//
// 运行：
//   node test/code/bench/sweep.cjs --balls 1000
//   node test/code/bench/sweep.cjs --balls 10000 --queries 20
//   node test/code/bench/sweep.cjs --balls 100000 --queries 10

const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');

const paths = require('../lib/paths.cjs');
const harness = require('../lib/harness.cjs');
const { expandCorpus, buildEdges } = require('../lib/corpus.cjs');
const { QUERIES } = require('../tools/corpus.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};

const PROFILE = arg('profile', 'lms');
const N_BALLS = +arg('balls', 1000);
const N_QUERIES = +arg('queries', 30);
const ONLY = (arg('params', '') || '').split(',').filter(Boolean);

// ---------- 参数空间 ----------
//
// 每项：[参数名, 低值, 高值]。默认值取 test/config/base.toml 的实际值。
// 三档（低 / 默认 / 高）足以看出「单调还是有阈值」，不必做更细的网格。
const PARAMS = [
  // 水量与深度
  ['total_water_budget', 0.5, 8.0],
  ['max_flow_depth', 2, 10],
  ['max_lit_ball_count', 10, 200],
  // 补充（球释放的水）
  ['supplement_ratio', 0.05, 0.6],
  ['max_supplement_ratio', 1.0, 5.0],
  // 分配与阈值
  ['split_mode', 'Equal', null],
  ['min_water_threshold', 0.001, 0.1],
  // 损耗
  ['base_loss', 0.05, 0.5],
  ['loss_pipe_factor', 0.3, 1.0],
  ['loss_max', 0.3, 0.95],
  // 阻力
  ['blocked_discount', 0.0, 0.5],
  ['blocked_cap', 1.0, 20.0],
  // 起始球
  ['start_top_n', 1, 10],
  ['start_ball_threshold', 0.1, 0.5],
  ['start_ball_relative_threshold', 0.5, 0.95],
  ['start_dedupe_threshold', 0.8, 0.99],
  // 路径折扣
  ['discount_per_hop', 0.05, 0.3],
  ['min_discount', 0.2, 0.8],
  ['flow_context_blend_alpha', 0.0, 0.6],
  // 强线索
  ['strong_cue_threshold', 0.6, 0.95],
  ['strong_cue_multiplier', 1.0, 6.0],
];

const SELECTED = ONLY.length ? PARAMS.filter(([n]) => ONLY.includes(n)) : PARAMS;

// ---------- 库文件复制 ----------

/** TriviumDB 一个库由多个文件组成：base / .vec / .wal / .pld.* */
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
  const toStem = path.basename(to);
  for (const src of storeFiles(from)) {
    const name = path.basename(src);
    const dst = path.join(path.dirname(to), name.replace(fromStem, toStem));
    fs.copyFileSync(src, dst);
  }
}

function removeStore(dbPath) {
  for (const f of storeFiles(dbPath)) fs.unlinkSync(f);
}

// ---------- 建库（只做一次） ----------

async function build(run, balls, ballVecs) {
  const { api, identity, dim } = await harness.init({ profile: PROFILE, run });
  const edges = buildEdges(balls);

  const idToIndex = new Map();
  const ids = [];
  const CHUNK = 2000;
  for (let i = 0; i < balls.length; i += CHUNK) {
    const slice = balls.slice(i, i + CHUNK);
    const vecs = ballVecs.slice(i, i + CHUNK);
    const got = await api.createBallsBatch(slice.map((b) => b.text), vecs, slice.map(() => 1.0));
    for (let k = 0; k < got.length; k++) {
      const idx = i + k;
      if (!idToIndex.has(got[k])) idToIndex.set(got[k], idx);
      ids.push(got[k]);
    }
  }

  // 建边：按球下标映射到球 id
  const a = [];
  const b = [];
  const w = [];
  for (let i = 0; i < edges.a.length; i++) {
    const ia = edges.a[i];
    const ib = edges.b[i];
    if (ids[ia] === undefined || ids[ib] === undefined) continue;
    if (ids[ia] === ids[ib]) continue;
    a.push(ids[ia]);
    b.push(ids[ib]);
    w.push(edges.w[i]);
  }
  if (a.length) await api.linkBallsBatch(a, b, w);

  api.shutdown();
  return { identity, dim, idToIndex, edges: a.length };
}

// ---------- 跑一组查询 ----------

async function measureAsync(run, queries, overrides) {
  const { api } = await harness.init({ profile: PROFILE, run, reuseDb: true, overrides });

  let lit = 0;
  let litMax = 0;
  let start = 0;
  let injected = 0;
  let blocked = 0;
  let elapsed = 0;
  let strengthen = 0;

  for (let qi = 0; qi < queries.length; qi++) {
    const r = await api.recall(queries[qi].q, 1.0);
    const s = r.stats;
    lit += s.litCount ?? s.lit_count;
    litMax = Math.max(litMax, s.litCount ?? s.lit_count);
    start += s.startCount ?? s.start_count;
    blocked += s.blockedPipeCount ?? s.blocked_pipe_count;
    strengthen += s.strengthenedCount ?? s.strengthened_count;
    elapsed += s.elapsedMs ?? s.elapsed_ms;
    injected += r.blocks.reduce((n, b) => n + (b.ballIds ?? b.ball_ids ?? []).length, 0);
  }

  api.shutdown();
  const n = queries.length;
  return {
    lit: lit / n,
    litMax,
    start: start / n,
    injected: injected / n,
    blocked: blocked / n,
    strengthen: strengthen / n,
    elapsedMs: elapsed / n,
  };
}

// ---------- 单组合 ----------

async function runCombo(label, overrides, ctx) {
  const { baseRun, queryVecs, queries } = ctx;
  const dir = path.dirname(baseRun.dbPath);
  const stem = path.basename(baseRun.dbPath);
  const dbPath = path.join(dir, `${stem}.${label.replace(/[^\w.-]/g, '_')}.tdb`);

  copyStore(baseRun.dbPath, dbPath);
  try {
    const run = { ...baseRun, dbPath };
    return await measureAsync(run, queries, overrides);
  } finally {
    removeStore(dbPath);
  }
}

// ---------- 主流程 ----------

async function main() {
  const balls = expandCorpus(N_BALLS);
  const queries = QUERIES.slice(0, N_QUERIES);
  console.log(`\n[sweep] profile=${PROFILE} balls=${balls.length} queries=${queries.length}`);

  const baseRun = paths.newRun('sweep', `${PROFILE}-${N_BALLS}`);
  const t0 = Date.now();

  // 向量：一次性算好，后续所有配置复用
  const probe = await harness.init({ profile: PROFILE, run: paths.newRun('sweep', `${PROFILE}-probe`) });
  const ballDataset = harness.adhocDataset(`sweep-balls-${balls.length}`, balls.map((b) => b.text));
  const queryDataset = harness.adhocDataset('sweep-queries', queries.map((q) => q.q));
  const ballVecs = (
    await harness.embed(balls.map((b) => b.text), { identity: probe.identity, dataset: ballDataset })
  ).vectors;
  const queryVecs = (
    await harness.embed(queries.map((q) => q.q), { identity: probe.identity, dataset: queryDataset })
  ).vectors;
  probe.api.shutdown();
  console.log(`[sweep] 向量就绪 ${((Date.now() - t0) / 1000).toFixed(0)}s`);

  // 建库
  const built = await build(baseRun, balls, ballVecs);
  console.log(
    `[sweep] 建库完成 ${built.idToIndex.size} 球 / ${built.edges} 边，${((Date.now() - t0) / 1000).toFixed(0)}s`,
  );

  const ctx = { baseRun, queryVecs, queries };

  // 基线
  const base = await runCombo('baseline', {}, ctx);
  console.log(
    `[sweep] 基线 lit=${base.lit.toFixed(1)} start=${base.start.toFixed(1)} inj=${base.injected.toFixed(
      1,
    )} blocked=${base.blocked.toFixed(1)}`,
  );

  const rows = [{ param: '(baseline)', value: '-', ...base }];

  for (const [name, lo, hi] of SELECTED) {
    // 取默认值：不传 override 即为默认
    // 只有单值可调的参数（如 split_mode）高值为 null，跳过
    const levels = [['低', lo], ['高', hi]].filter(([, v]) => v !== null);
    for (const [tag, value] of levels) {
      const label = `${name}_${tag}`;
      process.stdout.write(`  ${label}=${value} … `);
      try {
        const r = await runCombo(label, { [name]: value }, ctx);
        rows.push({ param: name, value: `${value}(${tag})`, ...r });
        const d = ((r.lit - base.lit) / base.lit) * 100;
        console.log(`lit=${r.lit.toFixed(1)} (${d >= 0 ? '+' : ''}${d.toFixed(1)}%)`);
      } catch (e) {
        rows.push({ param: name, value: `${value}(${tag})`, error: String(e.message || e) });
        console.log(`失败：${e.message || e}`);
      }
    }
  }

  // ---------- 汇总 ----------

  const ok = rows.filter((r) => !r.error && r.param !== '(baseline)');
  const impact = new Map();
  for (const r of ok) {
    const d = Math.abs((r.lit - base.lit) / base.lit);
    impact.set(r.param, Math.max(impact.get(r.param) ?? 0, d));
  }
  const ranked = [...impact].sort((a, b) => b[1] - a[1]);

  const md = [
    `| 参数 | 值 | 点亮球数 | Δ vs 基线 | 起始球 | 注入球 | 被挡管道 | 强化球 | 耗时ms |`,
    `|:--|:--|--:|--:|--:|--:|--:|--:|--:|`,
    `| (基线) | — | ${base.lit.toFixed(1)} | — | ${base.start.toFixed(1)} | ${base.injected.toFixed(
      1,
    )} | ${base.blocked.toFixed(1)} | ${base.strengthen.toFixed(1)} | ${base.elapsedMs.toFixed(0)} |`,
    ...ok.map((r) => {
      const d = ((r.lit - base.lit) / base.lit) * 100;
      return `| ${r.param} | ${r.value} | ${r.lit.toFixed(1)} | ${d >= 0 ? '+' : ''}${d.toFixed(
        1,
      )}% | ${r.start.toFixed(1)} | ${r.injected.toFixed(1)} | ${r.blocked.toFixed(
        1,
      )} | ${r.strengthen.toFixed(1)} | ${r.elapsedMs.toFixed(0)} |`;
    }),
  ].join('\n');

  const rankMd = [
    `| 排名 | 参数 | 最大影响幅度 | 方向 |`,
    `|--:|:--|--:|:--|`,
    ...ranked.map(([p, d], i) => {
      const hi = ok.find((r) => r.param === p && String(r.value).includes('高'));
      const lo = ok.find((r) => r.param === p && String(r.value).includes('低'));
      const dir =
        hi && lo ? (hi.lit > lo.lit ? '值↑ 点亮↑' : '值↑ 点亮↓') : hi ? '仅高值有效' : '仅低值有效';
      return `| ${i + 1} | ${p} | ${(d * 100).toFixed(1)}% | ${dir} |`;
    }),
  ].join('\n');

  const outDir = path.join(paths.DATA_DIR, 'runs');
  fs.mkdirSync(outDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, '-');
  const jsonPath = path.join(outDir, `sweep-${PROFILE}-${N_BALLS}-${stamp}.json`);
  fs.writeFileSync(jsonPath, JSON.stringify({ profile: PROFILE, balls: N_BALLS, queries: N_QUERIES, base, rows }, null, 2));

  console.log(`\n### 明细\n\n${md}\n\n### 敏感度排名\n\n${rankMd}\n`);
  console.log(`[sweep] 结果 ${paths.rel(jsonPath)}  总耗时 ${((Date.now() - t0) / 1000).toFixed(0)}s\n`);
}

main().catch((e) => {
  console.error('[sweep] FAILED', e);
  process.exit(1);
});
