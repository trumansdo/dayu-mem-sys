// 规模 × 密度的注入质量
//
// 回答的问题：**库里相关记忆越来越多时，注入该装多少、扩散该走多远。**
//
// 与 `relevance.cjs` 的区别：
// - `relevance.cjs` 用旧语料（375 句 × 副本），规模一大全是重复，测不出密度
// - 这里用 `corpus-synth.cjs`，话题数可控 → **相关球密度可算**
//
// 两套口径同时报：
//
// | 口径 | 分子 | 分母 | 用途 |
// |:--|:--|:--|:--|
// | **标签** | 注入球中同话题的 | 全库同话题的 | 合成语料有精确真值，最可靠 |
// | **余弦** | 注入球中 cos≥0.3 的 | 全库 cos≥0.3 的 | 与真实语料（LoCoMo）可比 |
//
// 只看标签会高估（话题内也有不相关的），只看余弦会低估（同话题余弦可能 <0.3）。
// 两个都报，差异本身就是信息。
//
// 运行：
//   node test/code/bench/scale-density.cjs --profile lms --balls 10000 --topics 20 --top 10 --inject 20

const paths = require('../lib/paths.cjs');
const harness = require('../lib/harness.cjs');
const synth = require('../lib/corpus-synth.cjs');
const { cos, mean, percentile } = require('../lib/stats.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};

const PROFILE = arg('profile', 'lms');
const BALLS = +arg('balls', 5000);
const TOPICS = +arg('topics', 20);
const TOP = +arg('top', 10);
const INJECT = +arg('inject', 20);
const BUDGET = +arg('budget', 1.0);
const RELATIVE = +arg('relative', 0.85);
const CHUNK = +arg('chunk', 64);
/** 余弦口径的「相关」门槛：用户定义，低于 0.3 视为没什么关系 */
const RELEVANT_COS = 0.3;

(async () => {
  const run = paths.newRun(
    'scale-density',
    `${PROFILE}-${BALLS}b-k${TOPICS}-t${TOP}-i${INJECT}-b${BUDGET}-r${RELATIVE}`,
  );
  const { api, dim, identity } = await harness.init({
    profile: PROFILE,
    run,
    overrides: {
      total_water_budget: BUDGET,
      start_top_n: TOP,
      start_ball_relative_threshold: RELATIVE,
      max_balls_per_inject: INJECT,
      token_budget: 1_000_000,
      injection_mode: INJECT < 5000 ? 'BallCount' : 'Token',
    },
  });

  const mems = synth.generate(BALLS, 20261112, TOPICS);
  const emb = await harness.embed(
    mems.map((m) => m.text),
    { identity, dataset: { id: `synth-k${TOPICS}` }, chunk: CHUNK },
  );
  const { ids } = await harness.seedGraph(api, mems, emb.vectors, synth.buildEdges(mems));

  const qs = synth.queries(TOPICS);
  const qemb = await harness.embed(
    qs.map((x) => x.q),
    { identity, dataset: { id: `synth-q-k${TOPICS}` }, chunk: CHUNK },
  );

  const idToIdx = new Map(ids.map((id, i) => [id, i]));
  const perQuery = [];

  for (let qi = 0; qi < qs.length; qi++) {
    const meta = qs[qi];
    const qv = qemb.vectors[qi];
    const all = mems.map((_, i) => cos(qv, emb.vectors[i]));

    // 全库真值
    const topicIdx = [];
    const domainIdx = [];
    for (let i = 0; i < mems.length; i++) {
      if (mems[i].topic === meta.topic) topicIdx.push(i);
      else if (mems[i].domain === meta.domain) domainIdx.push(i);
    }
    const cosRelevant = all.filter((c) => c >= RELEVANT_COS).length;

    const r = await api.recall(meta.q, 1.0);
    const recalled = [];
    for (const blk of r.blocks) {
      for (const bid of blk.ballIds || []) {
        const idx = idToIdx.get(bid);
        if (idx === undefined) continue;
        recalled.push(idx);
      }
    }

    const inTopic = recalled.filter((i) => mems[i].topic === meta.topic).length;
    const inDomain = recalled.filter(
      (i) => mems[i].domain === meta.domain && mems[i].topic !== meta.topic,
    ).length;
    const outDomain = recalled.length - inTopic - inDomain;
    const cosHit = recalled.filter((i) => all[i] >= RELEVANT_COS).length;

    // 注入集内部分层：哪些是「直接想起来的」（余弦 Top-N），哪些是「顺着联想浮上来的」
    //
    // 这才是真正的「联想密度」。用「话题内外」当分子是错的——
    // 扩散本来就该在同话题内展开（想起一件事会带出这件事的更多细节），
    // 话题外的球根本不该被点亮，把它算进「联想」等于奖励跑题。
    const topNIdx = new Set(
      all
        .map((c, i) => [c, i])
        .sort((a, b) => b[0] - a[0])
        .slice(0, TOP)
        .map(([, i]) => i),
    );
    const inStart = recalled.filter((i) => topNIdx.has(i)).length;
    const diffused = recalled.length - inStart;

    perQuery.push({
      q: meta.q,
      topic: meta.topic,
      litCount: r.stats.litCount,
      recalledCount: recalled.length,
      topicTotal: topicIdx.length,
      domainTotal: domainIdx.length,
      cosRelevant,
      inTopic,
      inDomain,
      outDomain,
      cosHit,
      // 标签口径：该想起的同话题记忆里，注入了几成
      topicCoverage: topicIdx.length ? inTopic / topicIdx.length : null,
      // 余弦口径（用户定义）：注入的相关球 / 全库相关球
      cosRecall: cosRelevant ? cosHit / cosRelevant : null,
      // 注入集构成
      topicShare: recalled.length ? inTopic / recalled.length : null,
      // 注入内部分层：直接想起的 / 联想浮上来的
      inStart,
      diffused,
      startShare: recalled.length ? inStart / recalled.length : null,
      // 真正的联想密度：注入集里扩散球占比
      associationDensity: recalled.length ? diffused / recalled.length : null,
      meanCos: mean(recalled.map((i) => all[i])),
    });
    process.stdout.write('.');
  }
  console.log('');

  api.shutdown();

  const s = {
    profile: PROFILE,
    balls: BALLS,
    topics: TOPICS,
    topN: TOP,
    inject: INJECT,
    budget: BUDGET,
    relative: RELATIVE,
    dim,
    queries: perQuery.length,
    // 密度（可预测的常数）
    perTopic: +(BALLS / TOPICS).toFixed(1),
    topicDensity: +(1 / TOPICS).toFixed(4),
    domainDensity: +(4 / TOPICS).toFixed(4),
    // 注入行为
    meanLit: +mean(perQuery.map((p) => p.litCount)).toFixed(1),
    meanRecalled: +mean(perQuery.map((p) => p.recalledCount)).toFixed(1),
    meanTopicTotal: +mean(perQuery.map((p) => p.topicTotal)).toFixed(1),
    meanCosRelevant: +mean(perQuery.map((p) => p.cosRelevant)).toFixed(1),
    // 标签口径
    meanInTopic: +mean(perQuery.map((p) => p.inTopic)).toFixed(1),
    meanInDomain: +mean(perQuery.map((p) => p.inDomain)).toFixed(1),
    meanOutDomain: +mean(perQuery.map((p) => p.outDomain)).toFixed(1),
    meanTopicCoverage: +mean(perQuery.map((p) => p.topicCoverage ?? 0)).toFixed(3),
    meanTopicShare: +mean(perQuery.map((p) => p.topicShare ?? 0)).toFixed(3),
    // 余弦口径
    meanCosRecall: +mean(perQuery.map((p) => p.cosRecall ?? 0)).toFixed(3),
    meanRecalledCos: +mean(perQuery.map((p) => p.meanCos)).toFixed(3),
    // 注入内部分层
    meanInStart: +mean(perQuery.map((p) => p.inStart)).toFixed(1),
    meanDiffused: +mean(perQuery.map((p) => p.diffused)).toFixed(1),
    meanStartShare: +mean(perQuery.map((p) => p.startShare ?? 0)).toFixed(3),
    meanAssociationDensity: +mean(perQuery.map((p) => p.associationDensity ?? 0)).toFixed(3),
  };

  paths.writeJson(`${run.dir}/result.json`, { summary: s, perQuery });
  console.log('=== 汇总 ===');
  console.log(JSON.stringify(s, null, 2));
  console.log(`\n产物：${paths.rel(run.dir)}`);
})().catch((e) => {
  console.error('FAILED', e);
  process.exit(1);
});
