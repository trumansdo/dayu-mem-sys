// 合并机制冒烟：真实 napi + 真实嵌入，有断言、失败退出码非 0
//
// 与 lab/ 的分工（test/README.md 第 4 条规则）：
//   code/smoke/  有断言，可进 CI
//   lab/  只有数字，用来观察趋势与调阈值
//
// 这里断言的是「合并机制在生产路径上真的生效了」——lab 里那些百分比会随语料
// 变化，不适合做门禁；但「同义改写三次写入只产生一个球」是恒定的。
//
// 运行：
//   node test/code/smoke/merge-smoke.cjs --profile onnx
//   node test/code/smoke/merge-smoke.cjs --profile lms --threshold 0.90

const paths = require('../lib/paths.cjs');
const harness = require('../lib/harness.cjs');
const datasetLib = require('../lib/dataset.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};

const PROFILE = arg('profile', 'onnx');
const THRESHOLD = +arg('threshold', 0.9);

let failed = 0;
const checks = [];

/** 一条断言：记录结果，失败时继续跑完所有检查再退出 */
function check(name, ok, detail = '') {
  checks.push({ name, ok, detail });
  if (!ok) failed++;
  console.log(`  ${ok ? '✅' : '❌'} ${name}${detail ? `  ${detail}` : ''}`);
}

(async () => {
  const startedAt = new Date().toISOString();
  const t0 = Date.now();
  const run = paths.newRun('merge-smoke', `${PROFILE}-t${THRESHOLD}`);
  const { api, dim, identity } = await harness.init({
    profile: PROFILE,
    run,
    overrides: { write_threshold: THRESHOLD },
  });
  console.log(`\n[merge-smoke] profile=${PROFILE} dim=${dim} threshold=${THRESHOLD}\n`);

  // ---------- 1. 写入端兜底：同义改写只产生一个球 ----------
  const variants = [
    '把项目里的 unwrap 全换成了 expect，加了上下文信息，排查 panic 快多了',
    '记一下：把项目里的 unwrap 全换成了 expect，加了上下文信息，排查 panic 快多了',
    '我跟你讲，把项目里的 unwrap 全换成了 expect，加了上下文信息，排查 panic 快多了',
  ];

  const ids = [];
  for (const text of variants) {
    ids.push(await api.createBall(text, null, 1.0));
  }
  const uniqueIds = new Set(ids);
  check('同义改写三次写入只产生一个球', uniqueIds.size === 1, `ids=${ids.join(',')}`);

  const stats1 = await api.getStats();
  check('库里球数 = 1', stats1.activeBallCount === 1, `实际 ${stats1.activeBallCount}`);

  const ball = await api.getBall(ids[0]);
  check('三条表述都进了 content_list', ball.contentCount === 3, `实际 ${ball.contentCount}`);
  check('size 累计强化 > 1.0', ball.size > 1.0, `实际 ${ball.size.toFixed(3)}`);

  // ---------- 2. 不同内容不该被合并 ----------
  const before = (await api.getStats()).activeBallCount;
  await api.createBall('炖牛肉要先焯水去血沫，再小火慢炖两个小时才软烂', null, 1.0);
  const after = (await api.getStats()).activeBallCount;
  check('不相关内容正常新建', after === before + 1, `${before} → ${after}`);

  // ---------- 3. 离线合并：先灌一批含副本的数据 ----------
  //
  // 用 `createBallsBatch` 灌入——批量路径**不做**写入端兜底，这样副本真的进了库，
  // sweep 才有事可做。前两步用 `createBall` 已经把副本挡在门外了。
  const ds = datasetLib.load('main');
  const mems = datasetLib.memories(ds, 300);
  const emb = await harness.embed(
    mems.map((m) => m.text),
    { identity, dataset: ds, chunk: 64 },
  );
  await api.createBallsBatch(
    mems.map((m) => m.text),
    emb.vectors,
    mems.map(() => 1.0),
  );
  const bulk = (await api.getStats()).activeBallCount;
  check('批量灌入绕过了写入端兜底', bulk === 2 + mems.length, `实际 ${bulk}`);

  // ---------- 4. 离线合并：dry_run 不改库 ----------
  const dry = await api.mergeSweep(null, null, null, true, 'merge-smoke-dry');
  const afterDry = (await api.getStats()).activeBallCount;
  check('dry_run 报告标记正确', dry.dryRun === true);
  check('dry_run 不落库', afterDry === bulk, `${bulk} → ${afterDry}`);

  check('dry_run 真的找到了簇', dry.clusters > 0, `实际 ${dry.clusters}`);

  // ---------- 5. 离线合并：报告与库状态自洽 ----------
  const beforeSweep = (await api.getStats()).activeBallCount;
  const report = await api.mergeSweep(null, null, null, false, 'merge-smoke-real');
  const afterSweep = (await api.getStats()).activeBallCount;

  check(
    '报告删除数 = 库里真实减少的球数',
    report.ballsRemoved === beforeSweep - afterSweep,
    `报告 ${report.ballsRemoved}，实际 ${beforeSweep - afterSweep}`,
  );
  check('scanned ≤ 库内球数', report.scanned <= beforeSweep, `${report.scanned} vs ${beforeSweep}`);
  check('真的发生了合并', report.merged > 0, `实际 ${report.merged}`);
  check('最大簇不失控（≤ 32）', report.maxClusterSize <= 32, `实际 ${report.maxClusterSize}`);

  // ---------- 6. 幂等：再跑一轮不该再合并 ----------
  const again = await api.mergeSweep(null, null, null, false, 'merge-smoke-again');
  check('第二轮不再产生合并', again.merged === 0, `实际 ${again.merged}`);
  check('第二轮不再删球', again.ballsRemoved === 0, `实际 ${again.ballsRemoved}`);

  // ---------- 汇总 ----------
  const total = checks.length;
  console.log(`\n[merge-smoke] ${total - failed}/${total} 通过，产物 ${paths.rel(run.dir)}\n`);

  api.shutdown();

  // runner 要求断言落盘（见 config/scenarios/*.toml 的 require_checks）
  harness.writeMeta(run, {
    script: 'merge-smoke',
    tag: PROFILE,
    profile: PROFILE,
    startedAt,
    elapsedMs: Date.now() - t0,
    checks,
    checks_ok: failed === 0,
    params: { threshold: THRESHOLD },
  });

  if (failed > 0) process.exit(1);
})().catch((e) => {
  console.error('[merge-smoke] FAILED', e);
  process.exit(1);
});
