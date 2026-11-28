// 召回球的语义级相关率测量
//
// 不看「领域命中」这种粗粒度标签，直接算 query 与每个召回球的余弦。
//
// 指标：
//   1. 注入球余弦分布（均值 / 中位 / P10 / P90 / 分档占比）
//   2. 精确率：注入球中落在「全库 Top-20 近邻」内的比例
//   3. 召回率：全库 Top-20 近邻中被注入的比例
//   4. 随机基线：随机 5 球的平均余弦（噪音水位）
//
// 运行：node test/code/bench/relevance.cjs --profile http --balls 5000 --budget 10 --top 5
//       node test/code/bench/relevance.cjs --profile http --balls 5000 --inject 5   # 测预算截断
//
// 产物：test/runs/<run>/{meta.json, result.json, db/, logs/}

const paths = require('../lib/paths.cjs');
const harness = require('../lib/harness.cjs');
const datasetLib = require('../lib/dataset.cjs');
const { cos, mean, percentile, orderDesc } = require('../lib/stats.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};

const PROFILE = arg('profile', 'http');
const DATASET = arg('dataset', 'main');
const BALLS = +arg('balls', 5000);
const BUDGET = +arg('budget', 10);
const TOP = +arg('top', 5);
// 起始球的相对阈值：`cos >= 最佳命中 × RELATIVE`。
// 0.85 是默认值，但实测它会挡住大部分「强关联但非最佳」的球——
// best 约 0.75 时阈值就是 0.64，cos 在 0.60~0.64 的强关联球全部出局。
const RELATIVE = +arg('relative', 0.85);
// 注入条数上限：默认放开（测召回/点亮质量）。设为 N 则测「只注入 N 条」时的实际质量。
const INJECT = +arg('inject', 5000);
const EMBED_CHUNK = +arg('chunk', 64);
// 灌入后先跑一轮离线合并，测「合并对召回的影响」。
// 只比 meanCos / cos@K —— precision@20 依赖「全库真值集」，合并后集合变了，
// 与未合并的跑不可比。
const MERGE = process.argv.includes('--merge');

// 强关联 / 印象球的两条余弦门槛，与引擎默认值对齐：
//   strengthen_eligibility_threshold = 0.6（够格被强化）
//   impression_threshold            = 0.4（够格进注入）
// 写死在这里而不是读配置，是因为这两个数是「测量口径」而非「可调参数」——
// 调了配置就该同时调口径，否则跨运行不可比。
const STRONG_COS = 0.6;
const IMPRESSION_COS = 0.4;

(async () => {
  const ds = datasetLib.load(DATASET);
  const startedAt = new Date().toISOString();
  // 目录名必须带 budget / top：只带球数的话，同规模不同预算会互相覆盖，
  // 「一次运行 = 一个自描述目录」就失效了
  const run = paths.newRun(
    'relevance',
    `${PROFILE}-${BALLS}b-b${BUDGET}-t${TOP}-r${RELATIVE}-i${INJECT}${MERGE ? '-merged' : ''}`,
  );

  // 放宽注入预算：让尽可能多的点亮球都渲染出来，测的是「召回」而不是「预算截断」
  const { api, dim, identity } = await harness.init({
    profile: PROFILE,
    run,
    overrides: {
      total_water_budget: BUDGET,
      start_top_n: TOP,
      start_ball_relative_threshold: RELATIVE,
      token_budget: 1_000_000,
      max_balls_per_inject: INJECT,
      // max_balls_per_inject 只在 BallCount 模式下生效；Token 模式下由 token_budget 截断
      injection_mode: INJECT < 5000 ? 'BallCount' : 'Token',
    },
  });

  const mems = datasetLib.memories(ds, BALLS);
  const emb = await harness.embed(
    mems.map((m) => m.text),
    { identity, dataset: ds, chunk: EMBED_CHUNK },
  );
  const { ids } = await harness.seedGraph(api, mems, emb.vectors, datasetLib.edges(ds, BALLS));

  let mergeReport = null;
  if (MERGE) {
    mergeReport = await api.mergeSweep(null, null, null, null, null);
    console.log(
      `
[merge] 扫描=${mergeReport.scanned} 簇=${mergeReport.clusters} ` +
        `合并=${mergeReport.merged} 删除=${mergeReport.ballsRemoved} ` +
        `最大簇=${mergeReport.maxClusterSize}`,
    );
  }

  const idToIdx = new Map(ids.map((id, i) => [id, i]));
  const queryVecs = await harness.embed(
    ds.queries.map((q) => q.q),
    { identity, dataset: ds, chunk: EMBED_CHUNK },
  );

  const perQuery = [];
  for (let qi = 0; qi < ds.queries.length; qi++) {
    const { q, domain } = ds.queries[qi];
    const qv = queryVecs.vectors[qi];

    // 全库余弦 → 真值排序
    const all = mems.map((_, i) => cos(qv, emb.vectors[i]));
    const order = orderDesc(all);
    const gtTop20 = new Set(order.slice(0, 20).map((i) => ids[i]));

    const r = await api.recall(q, 1.0);
    const recalled = [];
    for (const blk of r.blocks) {
      for (const bid of blk.ballIds || []) {
        const idx = idToIdx.get(bid);
        if (idx === undefined) continue;
        recalled.push({
          id: bid,
          cos: all[idx],
          domain: mems[idx].domain,
          text: mems[idx].text,
          tier: blk.confidence,
        });
      }
    }

    const cosines = recalled.map((x) => x.cos);
    const hitTop20 = recalled.filter((x) => gtTop20.has(x.id)).length;
    // 随机基线：确定性抽 5 个球
    const rnd = Array.from({ length: 5 }, (_, k) => all[(qi * 977 + k * 131) % BALLS]);

    // 全库的强关联球 / 印象球数量（不看注入，只看库里有多少该被想起的）
    //
    // 这两个数才是「扩散范围该多大」的答案：小规模时它们本来就少，
    // 注入上限一盖就把全部相关球装进来了，扩散与否看不出差别；
    // 规模上去后它们变多，注入装不下，才需要「强关联优先、印象球补位」的分层。
    const strongTotal = all.filter((c) => c >= STRONG_COS).length;
    const impressionTotal = all.filter((c) => c >= IMPRESSION_COS).length;
    const strongRecalled = recalled.filter((x) => x.cos >= STRONG_COS).length;
    const impressionRecalled = recalled.filter((x) => x.cos >= IMPRESSION_COS).length;

    perQuery.push({
      query: q,
      domain,
      gtBest: all[order[0]],
      gtTop20Floor: all[order[19]],
      litCount: r.stats.litCount,
      recalledCount: recalled.length,
      meanCos: mean(cosines),
      medianCos: percentile(cosines, 50),
      minCos: cosines.length ? Math.min(...cosines) : null,
      maxCos: cosines.length ? Math.max(...cosines) : null,
      precisionAt20: recalled.length ? hitTop20 / recalled.length : null,
      recallAt20: hitTop20 / 20,
      randomBaseline: mean(rnd),
      strongTotal,
      impressionTotal,
      strongRecalled,
      impressionRecalled,
      // 强关联覆盖率：该想起的强关联球里，真正被注入的比例
      strongCoverage: strongTotal ? strongRecalled / strongTotal : null,
      // 联想密度：注入集里非「起始球量级」的补位球占比（用户口径：1 − 强关联/注入数）
      recallDensity: recalled.length
        ? 1 - Math.min(strongRecalled, recalled.length) / recalled.length
        : null,
      recalled,
    });
    process.stdout.write('.');
  }
  console.log('');

  api.shutdown();

  // ---- 汇总 ----
  const allCos = perQuery.flatMap((p) => p.recalled.map((x) => x.cos));
  const buckets = [
    ['>=0.60 强相关', (c) => c >= 0.6],
    ['0.50~0.60 相关', (c) => c >= 0.5 && c < 0.6],
    ['0.40~0.50 弱相关', (c) => c >= 0.4 && c < 0.5],
    ['0.35~0.40 边缘', (c) => c >= 0.35 && c < 0.4],
    ['<0.35 不相关', (c) => c < 0.35],
  ];

  const summary = {
    merge: mergeReport,
    dataset: ds.id,
    datasetSourceHash: ds.sourceHash.slice(0, 8),
    balls: BALLS,
    dim,
    profile: PROFILE,
    budget: BUDGET,
    topN: TOP,
    relative: RELATIVE,
    inject: INJECT,
    queries: perQuery.length,
    recalledTotal: allCos.length,
    meanCos: +mean(allCos).toFixed(4),
    medianCos: +percentile(allCos, 50).toFixed(4),
    p10: +percentile(allCos, 10).toFixed(4),
    p90: +percentile(allCos, 90).toFixed(4),
    buckets: buckets.map(([label, fn]) => {
      const count = allCos.filter(fn).length;
      return { label, count, ratio: +(count / allCos.length).toFixed(3) };
    }),
    meanPrecisionAt20: +mean(perQuery.map((p) => p.precisionAt20)).toFixed(3),
    meanRecallAt20: +mean(perQuery.map((p) => p.recallAt20)).toFixed(3),
    meanRandomBaseline: +mean(perQuery.map((p) => p.randomBaseline)).toFixed(4),
    meanGtBest: +mean(perQuery.map((p) => p.gtBest)).toFixed(4),
    meanLit: +mean(perQuery.map((p) => p.litCount)).toFixed(1),
    meanRecalled: +mean(perQuery.map((p) => p.recalledCount)).toFixed(1),
    // 规模相关：库里有多少「该想起的球」，注入又装下了多少
    meanStrongTotal: +mean(perQuery.map((p) => p.strongTotal)).toFixed(1),
    meanImpressionTotal: +mean(perQuery.map((p) => p.impressionTotal)).toFixed(1),
    meanStrongRecalled: +mean(perQuery.map((p) => p.strongRecalled)).toFixed(1),
    meanImpressionRecalled: +mean(perQuery.map((p) => p.impressionRecalled)).toFixed(1),
    meanStrongCoverage: +mean(perQuery.map((p) => p.strongCoverage ?? 0)).toFixed(3),
    meanRecallDensity: +mean(perQuery.map((p) => p.recallDensity ?? 0)).toFixed(3),
  };

  console.log('=== 汇总 ===');
  console.log(JSON.stringify(summary, null, 2));
  console.log('\n=== 分档 ===');
  for (const b of summary.buckets) {
    console.log(`${b.label.padEnd(16)} ${String(b.count).padStart(5)}  ${(b.ratio * 100).toFixed(1)}%`);
  }
  console.log('\n=== 每查询 ===');
  console.log('查询 | 点亮 | 召回 | 均值cos | 中位 | 精确率@20 | 召回率@20 | 随机基线 | 真值最佳');
  for (const p of perQuery) {
    console.log(
      `${p.query.slice(0, 18).padEnd(18)} | ${String(p.litCount).padStart(3)} | ${String(p.recalledCount).padStart(3)} | ` +
        `${p.meanCos.toFixed(3)} | ${p.medianCos.toFixed(3)} | ${p.precisionAt20.toFixed(2)} | ` +
        `${p.recallAt20.toFixed(2)} | ${p.randomBaseline.toFixed(3)} | ${p.gtBest.toFixed(3)}`,
    );
  }

  paths.writeJson(run.resultPath, { summary, perQuery });
  harness.writeMeta(run, {
    script: 'relevance',
    tag: PROFILE,
    profile: PROFILE,
    startedAt,
    params: { balls: BALLS, budget: BUDGET, top: TOP, inject: INJECT },
    dim,
    cache: emb.cachePath,
  });

  console.log(`\n产物：${paths.rel(run.dir)}`);
})().catch((e) => {
  console.error('FATAL', e.message);
  process.exit(1);
});
