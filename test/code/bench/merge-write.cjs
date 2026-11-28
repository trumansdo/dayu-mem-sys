// 写入端兜底合并实测（docs/13 §6）
//
// 逐条 `createBall` 灌数据 —— 走 `create_ball_with_source` 的兜底逻辑。
// 与 `harness.seedGraph` 的 `createBallsBatch` 不同：批量路径**不做**查重，
// 所以旧语料的基线不受兜底影响，这里必须单独测。
//
// 用法（napi 的 init 一个进程只能一次，所以一档一个进程）：
//   node test/code/bench/merge-write.cjs --profile lms --balls 500 --threshold 0.90
//   for t in 0.85 0.90 0.95; do node test/code/bench/merge-write.cjs --threshold $t; done
//
// 产出：终端一行汇总 + `test/runs/<run>/merge-write.json`

const path = require('path');
const paths = require('../lib/paths.cjs');
const harness = require('../lib/harness.cjs');
const datasetLib = require('../lib/dataset.cjs');
const { cos } = require('../lib/stats.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};

const PROFILE = arg('profile', 'lms');
const DATASET = arg('dataset', 'main');
const BALLS = +arg('balls', 500);
const THRESHOLD = +arg('threshold', 0.9);
const EMBED_CHUNK = +arg('chunk', 64);

(async () => {
  const ds = datasetLib.load(DATASET);
  const mems = datasetLib.memories(ds, BALLS);
  const run = paths.newRun('merge-write', `${PROFILE}-${BALLS}b-t${THRESHOLD}`);
  const startedAt = new Date().toISOString();

  const { api, dim, identity } = await harness.init({
    profile: PROFILE,
    run,
    overrides: {
      // 关掉离线扫描：这一轮只测写入端
      offline_enabled: false,
      write_threshold: THRESHOLD,
    },
  });

  const emb = await harness.embed(
    mems.map((m) => m.text),
    { identity, dataset: ds, chunk: EMBED_CHUNK },
  );

  // 先算「每条与前序条的最大余弦」分布：合并率是结果，这个分布是原因。
  // 合并率 0 有两种可能——兜底没生效，或者语料本身就没有近似对。
  const maxPrev = [];
  for (let i = 0; i < emb.vectors.length; i++) {
    let best = -1;
    for (let j = 0; j < i; j++) {
      const c = cos(emb.vectors[i], emb.vectors[j]);
      if (c > best) best = c;
    }
    if (i > 0) maxPrev.push(best);
  }
  maxPrev.sort((a, b) => a - b);
  const pct = (p) => maxPrev[Math.min(maxPrev.length - 1, Math.floor(maxPrev.length * p))];
  const nearPairs = maxPrev.filter((c) => c >= THRESHOLD).length;

  let created = 0;
  let absorbed = 0;
  let before = (await api.getStats()).activeBallCount;

  for (let i = 0; i < mems.length; i++) {
    await api.createBall(mems[i].text, emb.vectors[i], 1.0);
    const after = (await api.getStats()).activeBallCount;
    if (after > before) created++;
    else absorbed++;
    before = after;
  }

  const stats = await api.getStats();
  const out = {
    profile: PROFILE,
    dataset: DATASET,
    dim,
    threshold: THRESHOLD,
    fed: mems.length,
    created,
    absorbed,
    finalBalls: stats.activeBallCount,
    mergeRate: absorbed / mems.length,
    // 语料自身的近似程度（决定合并率上限）
    maxPrevCos: {
      p50: pct(0.5),
      p90: pct(0.9),
      p99: pct(0.99),
      max: maxPrev[maxPrev.length - 1],
    },
    nearPairs,
    startedAt,
    elapsedMs: Date.now() - Date.parse(startedAt),
  };

  paths.writeJson(path.join(run.dir, 'merge-write.json'), out);
  harness.writeMeta(run, {
    script: 'merge-write',
    tag: `t${THRESHOLD}`,
    profile: PROFILE,
    startedAt,
    elapsedMs: out.elapsedMs,
    dim,
    params: { threshold: THRESHOLD, fed: mems.length },
  });

  console.log(
    `thr=${THRESHOLD} 灌入=${out.fed} 新建=${created} 合并=${absorbed} ` +
      `最终球数=${out.finalBalls} 合并率=${(out.mergeRate * 100).toFixed(1)}% ` +
      `耗时=${(out.elapsedMs / 1000).toFixed(1)}s`,
  );
  console.log(
    `  语料近似度：maxPrevCos p50=${out.maxPrevCos.p50.toFixed(3)} ` +
      `p90=${out.maxPrevCos.p90.toFixed(3)} p99=${out.maxPrevCos.p99.toFixed(3)} ` +
      `max=${out.maxPrevCos.max.toFixed(3)}；达到阈值的条数=${nearPairs}/${maxPrev.length}`,
  );
})().catch((e) => {
  console.error('FAILED', e);
  process.exit(1);
});
