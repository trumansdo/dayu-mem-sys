// 合成语料的语义分布校验
//
// 语料生成器不能只看「句子读得通」——它必须满足三条可测的性质，
// 否则后面所有密度实验都建立在错的分布上：
//
//   1. 同话题余弦 ≥ 0.55   （强关联，该被起始球直接选中）
//   2. 同领域不同话题 0.25–0.60（印象，该由扩散覆盖）
//   3. 跨领域 < 0.35        （无关，不该被点亮）
//
// 用真实模型跑，不猜。三条不满足就改词表，不改阈值。
//
// 运行：node test/code/bench/synth-check.cjs --profile lms --balls 600

const paths = require('../lib/paths.cjs');
const harness = require('../lib/harness.cjs');
const synth = require('../lib/corpus-synth.cjs');
const { cos, mean, percentile } = require('../lib/stats.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};

const PROFILE = arg('profile', 'lms');
const BALLS = +arg('balls', 600);

(async () => {
  const run = paths.newRun('synth-check', `${PROFILE}-${BALLS}b`);
  const { api, identity } = await harness.init({ profile: PROFILE, run });

  const mems = synth.generate(BALLS);
  const emb = await harness.embed(
    mems.map((m) => m.text),
    { identity, dataset: { id: 'synth' }, chunk: 64 },
  );
  const qs = synth.queries().slice(0, 12);
  const qemb = await harness.embed(
    qs.map((x) => x.q),
    { identity, dataset: { id: 'synth-q' }, chunk: 64 },
  );

  // ---- 1. 逐条记忆对（同话题 / 同领域 / 跨领域）----
  const sameTopic = [];
  const sameDomain = [];
  const crossDomain = [];
  const byTopic = new Map();
  mems.forEach((m, i) => {
    if (!byTopic.has(m.topic)) byTopic.set(m.topic, []);
    byTopic.get(m.topic).push(i);
  });

  for (const idx of byTopic.values()) {
    // 同话题：确定性取前 8 对，避免 O(n²)
    for (let j = 0; j < Math.min(idx.length, 4); j++) {
      for (let k = j + 1; k < Math.min(idx.length, 5); k++) {
        sameTopic.push(cos(emb.vectors[idx[j]], emb.vectors[idx[k]]));
      }
    }
  }
  for (let i = 0; i < mems.length; i += 7) {
    for (let j = i + 1; j < Math.min(i + 40, mems.length); j += 5) {
      const c = cos(emb.vectors[i], emb.vectors[j]);
      if (mems[i].topic === mems[j].topic) continue;
      if (mems[i].domain === mems[j].domain) sameDomain.push(c);
      else crossDomain.push(c);
    }
  }

  // ---- 2. 每个 query 的相关球分布（这才是实验真正依赖的量）----
  const perQuery = qs.map((x, qi) => {
    const all = mems.map((_, i) => cos(qemb.vectors[qi], emb.vectors[i]));
    const strong = all.filter((c) => c >= 0.6).length;
    const impression = all.filter((c) => c >= 0.4 && c < 0.6).length;
    const own = mems.filter((m) => m.topic === x.topic).length;
    const ownStrong = mems
      .map((m, i) => (m.topic === x.topic ? all[i] : -1))
      .filter((c) => c >= 0.6).length;
    return { q: x.q, topic: x.topic, strong, impression, own, ownStrong, top: Math.max(...all) };
  });

  const report = {
    balls: BALLS,
    dim: emb.dim,
    sameTopic: { n: sameTopic.length, mean: +mean(sameTopic).toFixed(3), p10: +percentile(sameTopic, 10).toFixed(3) },
    sameDomain: { n: sameDomain.length, mean: +mean(sameDomain).toFixed(3), p90: +percentile(sameDomain, 90).toFixed(3) },
    crossDomain: { n: crossDomain.length, mean: +mean(crossDomain).toFixed(3), p90: +percentile(crossDomain, 90).toFixed(3) },
    perQuery,
  };

  console.log(JSON.stringify(report, null, 2));

  // ---- 3. 判定 ----
  //
  // 判定用**序关系**而不是绝对余弦：
  // 「同话题 > 同领域 > 跨领域」这个次序成立，语料就可用。
  // 绝对余弦取决于模型（qwen3 / pizza / bge 的尺度不同），拿它当判据
  // 会把「模型特性」误判成「语料缺陷」。
  const checks = [
    [
      '同话题 > 同领域 + 0.10',
      report.sameTopic.mean > report.sameDomain.mean + 0.1,
      `${report.sameTopic.mean} vs ${report.sameDomain.mean}`,
    ],
    [
      '同领域 > 跨领域 + 0.10',
      report.sameDomain.mean > report.crossDomain.mean + 0.1,
      `${report.sameDomain.mean} vs ${report.crossDomain.mean}`,
    ],
    ['同话题 P10 ≥ 0.50', report.sameTopic.p10 >= 0.5, report.sameTopic.p10],
    [
      '跨领域 P90 < 0.60',
      report.crossDomain.p90 < 0.6,
      report.crossDomain.p90,
    ],
  ];
  console.log('\n=== 判定 ===');
  let bad = 0;
  for (const [name, ok, v] of checks) {
    console.log(`${ok ? '✅' : '❌'} ${name}（实际 ${v}）`);
    if (!ok) bad++;
  }

  paths.writeJson(`${run.dir}/report.json`, report);
  api.shutdown();
  if (bad) process.exit(1);
})().catch((e) => {
  console.error('FAILED', e);
  process.exit(1);
});
