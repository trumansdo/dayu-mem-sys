// 离线合并实测（docs/13 §6）
//
// 与 merge-write.cjs 互补：那边测写入端兜底（逐条 createBall），
// 这边先用 createBallsBatch 绕过兜底灌满全库，再跑一轮 mergeSweep。
//
// 用法：
//   node test/code/bench/merge-offline.cjs --profile lms --balls 500 --threshold 0.88
//   node test/code/bench/merge-offline.cjs --dry-run          # 只统计不落库
//
// 产出：终端一行汇总 + `test/runs/<run>/merge-offline.json`

const path = require('path');
const paths = require('../lib/paths.cjs');
const harness = require('../lib/harness.cjs');
const datasetLib = require('../lib/dataset.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};
const flag = (name) => process.argv.includes(`--${name}`);

const PROFILE = arg('profile', 'lms');
const DATASET = arg('dataset', 'main');
const BALLS = +arg('balls', 500);
const THRESHOLD = +arg('threshold', 0.88);
const DRY_RUN = flag('dry-run');
const EMBED_CHUNK = +arg('chunk', 64);

(async () => {
  const ds = datasetLib.load(DATASET);
  const mems = datasetLib.memories(ds, BALLS);
  const run = paths.newRun(
    'merge-offline',
    `${PROFILE}-${BALLS}b-t${THRESHOLD}${DRY_RUN ? '-dry' : ''}`,
  );
  const startedAt = new Date().toISOString();

  const { api, dim, identity } = await harness.init({
    profile: PROFILE,
    run,
    overrides: {
      // 只测离线路径：写入端关掉，保证灌入的是原始条数
      write_enabled: false,
      offline_threshold: THRESHOLD,
      dry_run: DRY_RUN,
    },
  });

  const emb = await harness.embed(
    mems.map((m) => m.text),
    { identity, dataset: ds, chunk: EMBED_CHUNK },
  );
  await harness.seedGraph(api, mems, emb.vectors, datasetLib.edges(ds, BALLS));

  const before = (await api.getStats()).activeBallCount;
  const report = await api.mergeSweep(null, null, null, null, null);
  const after = (await api.getStats()).activeBallCount;

  const out = {
    profile: PROFILE,
    dataset: DATASET,
    dim,
    threshold: THRESHOLD,
    dryRun: DRY_RUN,
    fed: mems.length,
    ballsBefore: before,
    ballsAfter: after,
    report,
    shrinkRate: (before - after) / before,
    startedAt,
    elapsedMs: Date.now() - Date.parse(startedAt),
  };

  paths.writeJson(path.join(run.dir, 'merge-offline.json'), out);
  harness.writeMeta(run, {
    script: 'merge-offline',
    tag: `t${THRESHOLD}${DRY_RUN ? '-dry' : ''}`,
    profile: PROFILE,
    startedAt,
    elapsedMs: out.elapsedMs,
    dim,
    params: { threshold: THRESHOLD, dryRun: DRY_RUN, balls: BALLS },
  });

  console.log(
    `thr=${THRESHOLD}${DRY_RUN ? ' (dry-run)' : ''} 灌入=${before} → ${after} ` +
      `扫描=${report.scanned} 簇=${report.clusters} 合并=${report.merged} ` +
      `删除=${report.ballsRemoved} 收缩率=${(out.shrinkRate * 100).toFixed(1)}% ` +
      `耗时=${(out.elapsedMs / 1000).toFixed(1)}s`,
  );
  console.log(
    `  簇大小：max=${report.maxClusterSize} p90=${report.clusterSizeP90} ` +
      `p50=${report.clusterSizeP50}`,
  );
})().catch((e) => {
  console.error('FAILED', e);
  process.exit(1);
});
