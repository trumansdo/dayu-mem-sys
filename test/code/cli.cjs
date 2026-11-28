#!/usr/code/smoke/env node
// 测试系统统一入口
//
//   node test/code/cli.cjs list                     列出所有场景
//   node test/code/cli.cjs run <场景名>              执行一个场景
//   node test/code/cli.cjs run <场景名> --k=v        带参数覆盖
//   node test/code/cli.cjs compare <场景名>          对比该场景的历史运行
//   node test/code/cli.cjs info <场景名>             打印场景声明
//
// 退出码：0 = 全部通过 / 命令成功；1 = 场景判定失败或命令出错。
//
// 这里是唯一入口。以前每个场景对应一个脚本、一条命令行，想不起参数就得翻源码；
// 现在场景名就是命令，参数在 config/scenarios/<name>.toml 里。

const fs = require('fs');
const path = require('path');

const paths = require('./lib/paths.cjs');
const runner = require('./runner.cjs');

// ---------- 输出 ----------

const pad = (s, n) => String(s).padEnd(n);
const human = (ms) => (ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(1)}s`);

function table(rows, headers) {
  const widths = headers.map((h, i) => Math.max(h.length, ...rows.map((r) => String(r[i] ?? '').length)));
  const line = (cells) => cells.map((c, i) => pad(c, widths[i])).join('  ');
  console.log(line(headers));
  console.log(widths.map((w) => '-'.repeat(w)).join('  '));
  for (const r of rows) console.log(line(r));
}

// ---------- 命令 ----------

function cmdList() {
  const names = runner.listScenarios();
  if (names.length === 0) {
    console.log(`没有场景。在 ${paths.rel(runner.SCENARIO_DIR)}/ 下新建 .toml 声明。`);
    return 0;
  }
  const rows = names.map((n) => {
    const sc = runner.loadScenario(n);
    return [n, sc.kind, sc.run.profile ?? '-', sc.assert ? 'yes' : 'no', sc.desc];
  });
  table(rows, ['场景', 'kind', 'profile', '断言', '说明']);
  return 0;
}

function cmdInfo(name) {
  const sc = runner.loadScenario(name);
  console.log(`场景：${sc.name}`);
  console.log(`类型：${sc.kind}`);
  console.log(`说明：${sc.desc}`);
  console.log(`脚本：test/code/${sc.script}`);
  console.log(`参数：${sc.run.args.length ? sc.run.args.join(' ') : '（无）'}`);
  console.log(`断言：${sc.assert ? JSON.stringify(sc.assert) : '（无，只记数字）'}`);
  console.log(`声明：${paths.rel(sc.file)}`);
  return 0;
}

function parseOverrides(argv) {
  const out = {};
  for (const a of argv) {
    const m = a.match(/^--([A-Za-z0-9_.-]+)=(.*)$/);
    if (m) out[m[1]] = m[2];
  }
  return out;
}

function cmdRun(name, argv) {
  const res = runner.run(name, { overrides: parseOverrides(argv) });
  return res.ok ? 0 : 1;
}

/**
 * 对比某个场景的历史运行
 *
 * 只读 runs/ 下该场景名后缀的目录，按时间倒序取最近 N 次。
 * 数字列取自 result.json —— 没有 result.json 的运行只显示耗时与退出码，
 * 不猜它跑了什么。
 */
function cmdCompare(name, argv) {
  const limit = Number(argv.find((a) => /^--limit=\d+$/.test(a))?.split('=')[1] ?? 10);
  const dirs = fs.existsSync(paths.RUNS_DIR)
    ? fs
        .readdirSync(paths.RUNS_DIR)
        .filter((d) => d.endsWith(`-${name}`))
        .sort()
        .reverse()
        .slice(0, limit)
    : [];

  if (dirs.length === 0) {
    console.log(`没有找到场景 ${name} 的历史运行。先跑一次：node test/code/cli.cjs run ${name}`);
    return 0;
  }

  const rows = dirs.map((d) => {
    const dir = path.join(paths.RUNS_DIR, d);
    const sc = paths.readJson(path.join(dir, 'scenario.json'));
    const meta = paths.readJson(path.join(dir, 'meta.json'));
    const ok = sc?.verdict?.ok;
    return [
      d,
      ok === undefined ? '?' : ok ? 'PASS' : 'FAIL',
      human(sc?.elapsedMs ?? 0),
      sc?.profile ?? meta?.profile ?? '-',
      meta?.checks ? `${meta.checks.filter((c) => c.ok).length}/${meta.checks.length}` : '-',
    ];
  });

  table(rows, ['运行目录', '判定', '耗时', 'profile', '断言']);
  return 0;
}

// ---------- 入口 ----------

const USAGE = `测试系统统一入口

  node test/code/cli.cjs list                列出所有场景
  node test/code/cli.cjs run <场景名>         执行一个场景
  node test/code/cli.cjs run <场景名> --k=v   带参数覆盖
  node test/code/cli.cjs compare <场景名>     对比历史运行
  node test/code/cli.cjs info <场景名>        打印场景声明

场景声明在 ${paths.rel(runner.SCENARIO_DIR)}/<名字>.toml，产物在 ${paths.rel(paths.RUNS_DIR)}/。`;

function main(argv) {
  const [cmd, ...rest] = argv;

  switch (cmd) {
    case 'list':
      return cmdList();
    case 'run':
      if (!rest[0]) throw new Error('run 需要场景名');
      return cmdRun(rest[0], rest.slice(1));
    case 'compare':
      if (!rest[0]) throw new Error('compare 需要场景名');
      return cmdCompare(rest[0], rest.slice(1));
    case 'info':
      if (!rest[0]) throw new Error('info 需要场景名');
      return cmdInfo(rest[0]);
    case undefined:
    case '-h':
    case '--help':
    case 'help':
      console.log(USAGE);
      return 0;
    default:
      console.error(`未知命令：${cmd}\n`);
      console.log(USAGE);
      return 1;
  }
}

try {
  process.exitCode = main(process.argv.slice(2));
} catch (e) {
  console.error(`错误：${e.message}`);
  process.exitCode = 1;
}
