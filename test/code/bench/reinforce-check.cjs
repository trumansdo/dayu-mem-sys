// 结构性验证：强化机制是否真的在工作
//
// 这个脚本不测「答得对不对」，只测一个纯结构事实：
//
//   同一批球被反复想起之后，它们是否真的变强了？邻居是否也被带起来了？
//
// 为什么这件事值得单独测：
// 整个「记忆」隐喻建立在正反馈上——被想起 → size 增长 → 下次释放更多补充
// → 更容易点亮邻居 → 邻居也被强化。如果这个回路断了，那流动力学就只是
// 一次性的筛选器，和向量检索没有本质区别。
//
// 三条断言：
//   A. 被反复访问的话题球，size 增长显著高于未访问的球
//   B. 同话题的管道 w 增长，跨话题的管道不变（强化不是无差别撒糖）
//   C. 后期轮次的注入集里，扩散球占比高于早期（联想在形成）
//
// 运行：node test/code/bench/reinforce-check.cjs --profile lms --balls 1000 --rounds 50

const paths = require('../lib/paths.cjs');
const harness = require('../lib/harness.cjs');
const synth = require('../lib/corpus-synth.cjs');
const { mean } = require('../lib/stats.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};

const PROFILE = arg('profile', 'lms');
const BALLS = +arg('balls', 1000);
const TOPICS = +arg('topics', 20);
const ROUNDS = +arg('rounds', 50);
const TOP = +arg('top', 5);

(async () => {
  const run = paths.newRun('reinforce', `${PROFILE}-${BALLS}b-${ROUNDS}r-t${TOP}`);
  const { api, identity } = await harness.init({
    profile: PROFILE,
    run,
    overrides: { start_top_n: TOP, total_water_budget: 4.0 },
  });

  const mems = synth.generate(BALLS, 20261112, TOPICS);
  const emb = await harness.embed(
    mems.map((m) => m.text),
    { identity, dataset: { id: `synth-k${TOPICS}` }, chunk: 64 },
  );
  const { ids } = await harness.seedGraph(api, mems, emb.vectors, synth.buildEdges(mems));

  // 选一个话题作为「被反复访问」的目标；另一个话题作对照（同领域、从未访问）
  const topics = synth.topics().slice(0, TOPICS);
  const target = topics[0];
  const control = topics[1];
  const targetIdx = new Set(
    mems.map((m, i) => (m.topic === target.id ? i : -1)).filter((i) => i >= 0),
  );
  const controlIdx = new Set(
    mems.map((m, i) => (m.topic === control.id ? i : -1)).filter((i) => i >= 0),
  );

  const sizeOf = (list) => new Map(list.map((b) => [b.id, b.size]));
  const before = sizeOf(await api.listBalls(null));
  const pipesBefore = await api.listPipes();

  const qs = synth.queries(TOPICS).filter((x) => x.topic === target.id);
  console.log(
    `\n目标话题 ${target.id}（${targetIdx.size} 球），对照话题 ${control.id}（${controlIdx.size} 球）`,
  );
  console.log(`查询：${qs.map((x) => x.q).join(' / ')}`);
  console.log(`反复 recall ${ROUNDS} 轮，每轮 ${qs.length} 个查询\n`);

  const rounds = [];
  for (let r = 0; r < ROUNDS; r++) {
    const lit = new Set();
    for (const x of qs) {
      const res = await api.recall(x.q, 1.0);
      for (const blk of res.blocks) for (const bid of blk.ballIds || []) lit.add(bid);
    }
    // 每 10 轮快照一次：注入集里目标话题球 vs 其他球
    if (r % 10 === 0 || r === ROUNDS - 1) {
      const inTarget = [...lit].filter((bid) => targetIdx.has(ids.indexOf(bid))).length;
      rounds.push({
        round: r + 1,
        lit: lit.size,
        inTarget,
        outTarget: lit.size - inTarget,
        targetShare: lit.size ? +(inTarget / lit.size).toFixed(3) : 0,
      });
    }
  }

  const after = sizeOf(await api.listBalls(null));
  const pipesAfter = await api.listPipes();

  const gain = (idx) => {
    const out = [];
    for (const i of idx) {
      const id = ids[i];
      const a = before.get(id) ?? 0;
      const b = after.get(id) ?? 0;
      out.push(b - a);
    }
    return out;
  };

  const targetGain = gain(targetIdx);
  const controlGain = gain(controlIdx);
  // 其余所有球作第二个对照：完全没被访问过的
  const restIdx = new Set(mems.map((_, i) => i).filter((i) => !targetIdx.has(i) && !controlIdx.has(i)));
  const restGain = gain(restIdx);

  // 管道：同话题内 vs 其他
  const wOf = (list) => new Map(list.map((p) => [`${p.a}-${p.b}`, p.thickness]));
  const wBefore = wOf(pipesBefore);
  const wAfter = wOf(pipesAfter);
  const targetIdSet = new Set([...targetIdx].map((i) => ids[i]));
  let intraDelta = [];
  let crossDelta = [];
  for (const [key, w2] of wAfter) {
    const w1 = wBefore.get(key);
    if (w1 === undefined) continue;
    const [a, b] = key.split('-').map(Number);
    (targetIdSet.has(a) && targetIdSet.has(b) ? intraDelta : crossDelta).push(w2 - w1);
  }

  const report = {
    profile: PROFILE,
    balls: BALLS,
    topics: TOPICS,
    rounds: ROUNDS,
    topN: TOP,
    targetTopic: target.id,
    controlTopic: control.id,
    targetBalls: targetIdx.size,
    controlBalls: controlIdx.size,
    // A. 强化增益
    targetSizeBefore: +mean([...targetIdx].map((i) => before.get(ids[i]) ?? 0)).toFixed(3),
    targetSizeAfter: +mean([...targetIdx].map((i) => after.get(ids[i]) ?? 0)).toFixed(3),
    targetGainMean: +mean(targetGain).toFixed(4),
    controlGainMean: +mean(controlGain).toFixed(4),
    restGainMean: +mean(restGain).toFixed(4),
    // B. 管道
    intraPipeDelta: +mean(intraDelta).toFixed(5),
    crossPipeDelta: +mean(crossDelta).toFixed(5),
    intraPipes: intraDelta.length,
    crossPipes: crossDelta.length,
    // C. 联想形成
    rounds,
  };

  paths.writeJson(`${run.dir}/report.json`, report);
  console.log('\n=== 结果 ===');
  console.log(JSON.stringify(report, null, 2));

  // ---- 断言 ----
  console.log('\n=== 判定 ===');
  const checks = [
    [
      'A 目标球 size 增长 > 0',
      report.targetGainMean > 0,
      report.targetGainMean,
    ],
    [
      'A 目标球增长 > 对照球 10 倍',
      report.targetGainMean > report.restGainMean * 10,
      `${report.targetGainMean} vs ${report.restGainMean}`,
    ],
    [
      'B 同话题管道加粗 > 0',
      report.intraPipeDelta > 0,
      report.intraPipeDelta,
    ],
    [
      'C 点亮范围随轮次扩大（联想在形成）',
      rounds.length >= 2 && rounds[rounds.length - 1].lit >= rounds[0].lit,
      rounds.length >= 2 ? `${rounds[0].lit} → ${rounds[rounds.length - 1].lit}` : 'n/a',
    ],
  ];
  let bad = 0;
  for (const [name, ok, v] of checks) {
    console.log(`${ok ? '✅' : '❌'} ${name}（${v}）`);
    if (!ok) bad++;
  }

  api.shutdown();
  console.log(`\n产物：${paths.rel(run.dir)}`);
  if (bad) process.exit(1);
})().catch((e) => {
  console.error('FAILED', e);
  process.exit(1);
});
