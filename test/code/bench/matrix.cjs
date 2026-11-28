// 注入准确率矩阵：3 个嵌入模型 × 5 组配置
//
// 目的：回答「换模型 / 调参数，注入质量会不会变差」。
//
// 准确率定义（用户口径，见 lib/metrics.cjs）：
//   分母 = 与查询余弦 > 0.3 的球数（低于 0.3 视为无关，不该要求被注入）
//   分子 = 最终注入的球里属于上述集合的个数
//
// 为什么用**完整链路**而不是只算嵌入相似度：
// 嵌入只是第一跳。从起始球到最终注入，中间还有流动、补充、结算排序、
// 预算截断。任何一个环节偏了，纯嵌入指标都看不出来——这个脚本量的正是
// 「整条链路」的结果。
//
// 为什么每个组合起独立子进程：
// ort 限制「一个进程只能有一个 environment」。同一进程里 shutdown 再 init
// 会报 `only one environment is allowed per process`。子进程顺带保证库状态
// 不互相污染。向量缓存在磁盘上，跨进程复用，所以不重复付费。
//
// 运行：
//   node test/code/bench/matrix.cjs                        # 全部 15 组合
//   node test/code/bench/matrix.cjs --profiles onnx        # 只跑一个模型
//   node test/code/bench/matrix.cjs --configs C1,C3        # 只跑两档配置
//   node test/code/bench/matrix.cjs --balls 200 --queries 10

const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');

const paths = require('../lib/paths.cjs');
const harness = require('../lib/harness.cjs');
const metrics = require('../lib/metrics.cjs');
const { CORPUS, QUERIES } = require('../tools/corpus.cjs');

const arg = (name, def) => {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
};

// ---------- 矩阵定义 ----------

const PROFILES = (arg('profiles', 'onnx,lms,http') || '').split(',').filter(Boolean);

/** 配置档位：每档只动「影响注入集大小」的参数 */
const CONFIGS = [
  { name: 'C1-默认', overrides: {} },
  // 深扩散：水流得更远，点亮更多球——考验「远相关球」是否被正确带回
  {
    name: 'C2-深扩散',
    overrides: { total_water_budget: 4.0, max_flow_depth: 8, max_lit_ball_count: 100 },
  },
  // 浅聚焦：只看最直接的邻居，考验精确率
  {
    name: 'C3-浅聚焦',
    overrides: { total_water_budget: 1.0, max_flow_depth: 3, start_top_n: 3 },
  },
  // 平均分配：与加权分配对照（docs/01 条目 4.x）
  { name: 'C4-平均分配', overrides: { split_mode: 'Equal' } },
  // 大预算：注入条数上限抬高，考验「预算是否是瓶颈」
  {
    name: 'C5-大预算',
    overrides: { token_budget: 8192, max_balls_per_inject: 20 },
  },
];

const wanted = (arg('configs', '') || '').split(',').filter(Boolean);
const CONFIG_SET = wanted.length
  ? CONFIGS.filter((c) => wanted.some((w) => c.name.startsWith(w)))
  : CONFIGS;

const N_BALLS = +arg('balls', 375);
const N_QUERIES = +arg('queries', 30);
// 主阈值（用户口径）与一组参考阈值：0.3 对某些模型的分布可能过于宽松，
// 导致「相关集」几乎等于全库，召回率失去分辨力。多阈值同时输出，
// 让「阈值本身是否合适」也成为可观测的结论。
const THRESHOLD = +arg('threshold', 0.3);
const THRESHOLDS = [...new Set([THRESHOLD, 0.3, 0.45, 0.6, 0.7])].sort((a, b) => a - b);

// ---------- 语料 ----------

/** 全部语料按领域交错排列，保证任何前缀都覆盖所有领域 */
function corpus(n) {
  const domains = Object.keys(CORPUS);
  const per = Math.max(...domains.map((d) => CORPUS[d].length));
  const out = [];
  for (let r = 0; r < per && out.length < n; r++) {
    for (const d of domains) {
      if (out.length >= n) break;
      if (CORPUS[d][r]) out.push({ text: CORPUS[d][r], domain: d });
    }
  }
  return out;
}

// ---------- worker：跑单个组合 ----------

async function worker(profile, cfgName, outPath) {
  const cfg = CONFIGS.find((c) => c.name === cfgName);
  if (!cfg) throw new Error(`未知配置：${cfgName}`);

  const balls = corpus(N_BALLS);
  const queries = QUERIES.slice(0, N_QUERIES);

  const run = paths.newRun('matrix', `${profile}-${cfgName.replace(/[^\w\u4e00-\u9fa5]/g, '')}`);
  const { api, identity, dim } = await harness.init({ profile, run, overrides: cfg.overrides });

  // 向量只算一次：球与查询分开缓存（球文本永不变，查询可能随语料版本变）
  const ballDataset = harness.adhocDataset(`matrix-balls-${balls.length}`, balls.map((b) => b.text));
  const queryDataset = harness.adhocDataset('matrix-queries', queries.map((q) => q.q));
  const ballVecs = (
    await harness.embed(balls.map((b) => b.text), { identity, dataset: ballDataset })
  ).vectors;
  const queryVecs = (
    await harness.embed(queries.map((q) => q.q), { identity, dataset: queryDataset })
  ).vectors;

  // 建库。合并可能把新内容吸进已有球，此时返回别人的 id——不覆盖映射
  const idToIndex = new Map();
  for (let i = 0; i < balls.length; i++) {
    const id = await api.createBall(balls[i].text, ballVecs[i], 1.0);
    if (!idToIndex.has(id)) idToIndex.set(id, i);
  }

  const results = [];
  let injectedTotal = 0;
  // 逐阈值累加，最后一次性算微平均
  const perThreshold = new Map(THRESHOLDS.map((t) => [t, { hit: 0, relevant: 0, injected: 0 }]));

  for (let qi = 0; qi < queries.length; qi++) {
    const r = await api.recall(queries[qi].q, 1.0);
    const injected = new Set();
    for (const b of r.blocks) {
      for (const id of b.ballIds ?? b.ball_ids ?? []) {
        const idx = idToIndex.get(id);
        if (idx !== undefined) injected.add(idx);
      }
    }
    injectedTotal += injected.size;
    results.push(metrics.score(queryVecs[qi], ballVecs, injected, THRESHOLD));

    for (const t of THRESHOLDS) {
      const s = metrics.score(queryVecs[qi], ballVecs, injected, t);
      if (s.skip) continue;
      const acc = perThreshold.get(t);
      acc.hit += s.hit;
      acc.relevant += s.relevant;
      acc.injected += s.injected;
    }
  }

  const agg = metrics.aggregate(results);
  const byThreshold = Object.fromEntries(
    [...perThreshold].map(([t, a]) => [
      t,
      {
        recall: a.relevant === 0 ? null : a.hit / a.relevant,
        avgRelevant: a.relevant / queries.length,
        avgInjected: a.injected / queries.length,
      },
    ]),
  );
  const stats = await api.getStats();
  api.shutdown();

  const payload = {
    profile,
    dim,
    config: cfg.name,
    ...agg,
    avgInjected: injectedTotal / queries.length,
    byThreshold,
    balls: stats.activeBallCount ?? stats.active_balls ?? balls.length,
    run: paths.rel(run.dir),
  };
  fs.writeFileSync(outPath, JSON.stringify(payload, null, 2));
}

// ---------- 主流程 ----------

function main() {
  const balls = corpus(N_BALLS);
  const queries = QUERIES.slice(0, N_QUERIES);
  console.log(`\n[matrix] ${balls.length} 球 / ${queries.length} 查询 / 阈值 ${THRESHOLD}`);
  console.log(`[matrix] ${PROFILES.length} 模型 × ${CONFIG_SET.length} 配置 = ${PROFILES.length * CONFIG_SET.length} 组合\n`);

  const outDir = path.join(paths.DATA_DIR, 'runs');
  fs.mkdirSync(outDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, '-');

  const rows = [];
  for (const profile of PROFILES) {
    console.log(`[matrix] ${profile}`);
    for (const cfg of CONFIG_SET) {
      const tmp = path.join(outDir, `.combo-${profile}-${stamp}.json`);
      process.stdout.write(`  ${cfg.name} … `);
      try {
        execFileSync(
          process.execPath,
          [
            __filename,
            '--worker',
            '--profile',
            profile,
            '--config',
            cfg.name,
            '--out',
            tmp,
            '--balls',
            String(N_BALLS),
            '--queries',
            String(N_QUERIES),
            '--threshold',
            String(THRESHOLD),
          ],
          { stdio: ['ignore', 'pipe', 'pipe'], maxBuffer: 32 * 1024 * 1024 },
        );
        const r = JSON.parse(fs.readFileSync(tmp, 'utf8'));
        fs.unlinkSync(tmp);
        rows.push(r);
        console.log(
          `recall=${metrics.pct(r.recall)} precision=${metrics.pct(r.precision)} 注入均值=${r.avgInjected.toFixed(1)}`,
        );
      } catch (e) {
        const msg = (e.stderr ? e.stderr.toString() : '') || e.message || String(e);
        rows.push({ profile, config: cfg.name, error: msg.trim().split('\n').slice(-3).join(' ') });
        console.log(`失败：${msg.trim().split('\n').slice(-1)[0]}`);
      }
    }
    console.log('');
  }

  const md = [
    `| 模型 | 维度 | 配置 | 召回@0.3 | 召回@0.45 | 召回@0.6 | 召回@0.7 | 精确率 | 注入均值 | 相关均值@0.3 | 跳过 |`,
    `|:--|--:|:--|--:|--:|--:|--:|--:|--:|--:|--:|`,
    ...rows.map((r) => {
      if (r.error) return `| ${r.profile} | — | ${r.config} | ❌ | ❌ | ❌ | ❌ | ❌ | — | — | — |`;
      const bt = r.byThreshold ?? {};
      const q = (t) => (bt[t]?.recall == null ? '—' : metrics.pct(bt[t].recall));
      return `| ${r.profile} | ${r.dim} | ${r.config} | ${q(0.3)} | ${q(0.45)} | ${q(0.6)} | ${q(
        0.7,
      )} | ${metrics.pct(r.precision)} | ${r.avgInjected.toFixed(1)} | ${(bt[0.3]?.avgRelevant ?? 0).toFixed(
        1,
      )} | ${r.skipped} |`;
    }),
  ].join('\n');

  const jsonPath = path.join(outDir, `matrix-${stamp}.json`);
  fs.writeFileSync(jsonPath, JSON.stringify({ threshold: THRESHOLD, rows }, null, 2));

  console.log(`\n${md}\n`);
  console.log(`[matrix] 结果 ${paths.rel(jsonPath)}\n`);
}

// ---------- 入口 ----------

if (process.argv.includes('--worker')) {
  worker(arg('profile'), arg('config'), arg('out')).catch((e) => {
    console.error('[matrix-worker] FAILED', e.message || e);
    process.exit(1);
  });
} else {
  main();
}
