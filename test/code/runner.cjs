// 统一执行器：所有测试场景的唯一入口
//
// 职责边界：
//   - 读场景声明（config/scenarios/<name>.toml）
//   - 建自包含运行目录（runs/<时间戳>-<场景名>/）
//   - 注入 DAYU_RUN_DIR，让被调脚本的产物落进同一个目录
//   - 收集 stdout/stderr 到 logs/
//   - 按 [assert] 段判定 pass/fail，失败时退出码非 0
//
// 不负责：
//   - 具体怎么测（那是 code/<kind>/ 下脚本的事）
//   - 数据怎么加载（那是 code/lib/ 的事）
//
// 一次运行 = 一个目录。目录里有什么由脚本决定，但 meta 与日志由本执行器保证存在。

const fs = require('fs');
const path = require('path');
const { spawnSync } = require('child_process');

const paths = require('./lib/paths.cjs');
const toml = require('./lib/toml.cjs');

const SCENARIO_DIR = path.join(paths.CONFIG_DIR, 'scenarios');
const KINDS = ['smoke', 'bench', 'eval', 'scenario'];

// ---------- 场景声明 ----------

function scenarioPath(name) {
  return path.join(SCENARIO_DIR, `${name}.toml`);
}

function listScenarios() {
  if (!fs.existsSync(SCENARIO_DIR)) return [];
  return fs
    .readdirSync(SCENARIO_DIR)
    .filter((f) => f.endsWith('.toml'))
    .map((f) => path.basename(f, '.toml'))
    .sort();
}

/**
 * 读取并校验场景声明
 *
 * 校验是硬性的：kind 拼错、script 不存在、args 不是数组，都在跑之前报错。
 * 让错误停在「配置写错」而不是「跑了一半发现没产物」。
 */
function loadScenario(name) {
  const p = scenarioPath(name);
  if (!fs.existsSync(p)) {
    throw new Error(
      `场景不存在：${paths.rel(p)}\n可用场景：${listScenarios().join(', ') || '（无）'}`,
    );
  }

  const flat = toml.parse(fs.readFileSync(p, 'utf8'));
  const meta = toml.subtree(flat, 'meta');
  const run = toml.subtree(flat, 'run');
  const assert = toml.subtree(flat, 'assert');

  if (!meta.kind) throw new Error(`${paths.rel(p)}：缺少 [meta].kind`);
  if (!KINDS.includes(meta.kind)) {
    throw new Error(`${paths.rel(p)}：[meta].kind = "${meta.kind}" 非法，可选：${KINDS.join(' / ')}`);
  }
  if (!meta.script) throw new Error(`${paths.rel(p)}：缺少 [meta].script`);

  const scriptAbs = path.join(paths.CODE_DIR, meta.script);
  if (!fs.existsSync(scriptAbs)) {
    throw new Error(`${paths.rel(p)}：[meta].script 指向不存在的文件 ${meta.script}`);
  }

  const args = run.args ?? [];
  if (!Array.isArray(args)) throw new Error(`${paths.rel(p)}：[run].args 必须是数组`);

  return {
    name,
    file: p,
    kind: meta.kind,
    desc: meta.desc ?? '',
    script: meta.script,
    scriptAbs,
    run: { ...run, args },
    assert: assert ?? null,
  };
}

// ---------- 执行 ----------

/** 场景名进目录名前做一次净化：只留字母数字与短横线 */
function dirSafe(s) {
  return String(s).replace(/[^A-Za-z0-9_.-]+/g, '-').replace(/^-+|-+$/g, '') || 'scenario';
}

/**
 * 执行一个场景
 *
 * @param {string} name 场景名（config/scenarios/<name>.toml）
 * @param {object} [opts]
 * @param {object} [opts.overrides] 覆盖 [run] 段的参数（命令行 --key=value）
 * @returns {{ ok: boolean, dir: string, exitCode: number, elapsedMs: number }}
 */
function run(name, opts = {}) {
  const sc = loadScenario(name);
  const runDir = path.join(paths.RUNS_DIR, `${paths.stamp()}-${dirSafe(name)}`);

  fs.mkdirSync(path.join(runDir, 'logs'), { recursive: true });
  fs.mkdirSync(path.join(runDir, 'db'), { recursive: true });

  const startedAt = new Date().toISOString();
  const t0 = Date.now();

  // 场景快照先落盘：即使脚本崩了，也知道「本来打算怎么跑」
  paths.writeJson(path.join(runDir, 'scenario.json'), {
    name: sc.name,
    kind: sc.kind,
    desc: sc.desc,
    script: sc.script,
    args: sc.run.args,
    profile: sc.run.profile ?? null,
    overrides: opts.overrides ?? null,
    assert: sc.assert,
    startedAt,
    git: paths.gitCommit(),
  });

  const env = { ...process.env, DAYU_RUN_DIR: runDir };
  const argv = [sc.scriptAbs, ...sc.run.args.map(String)];

  console.log(`▶ ${sc.name} (${sc.kind}) → ${paths.rel(runDir)}`);
  const res = spawnSync(process.execPath, argv, {
    cwd: paths.REPO_ROOT,
    env,
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
  });

  const elapsedMs = Date.now() - t0;
  const stdout = res.stdout ?? '';
  const stderr = res.stderr ?? '';

  fs.writeFileSync(path.join(runDir, 'logs', 'stdout.log'), stdout, 'utf8');
  fs.writeFileSync(path.join(runDir, 'logs', 'stderr.log'), stderr, 'utf8');

  if (res.error) {
    fs.writeFileSync(path.join(runDir, 'logs', 'spawn-error.log'), String(res.error.stack ?? res.error), 'utf8');
  }

  const exitCode = res.status ?? (res.error ? -1 : 1);
  const verdict = judge(sc, { exitCode, runDir });

  // 执行结果补充到 scenario.json，不覆盖脚本自己写的 meta.json
  const scPath = path.join(runDir, 'scenario.json');
  const snapshot = paths.readJson(scPath) ?? {};
  paths.writeJson(scPath, {
    ...snapshot,
    finishedAt: new Date().toISOString(),
    elapsedMs,
    exitCode,
    spawnError: res.error ? String(res.error.message ?? res.error) : null,
    verdict,
  });

  report(sc, runDir, verdict, stdout, stderr, elapsedMs);
  return { ok: verdict.ok, dir: runDir, exitCode, elapsedMs, verdict };
}

// ---------- 判定 ----------

/**
 * 按场景声明判定通过与否
 *
 * 没有 [assert] 段的场景（bench / scenario）只要求进程正常结束：
 * 它们产出的是数字，不是 pass/fail。这条边界以前靠目录名（code/smoke/ vs lab/）
 * 承载，现在是一个显式字段。
 */
function judge(sc, { exitCode, runDir }) {
  const checks = [];
  const push = (name, ok, detail) => checks.push({ name, ok, detail });

  const expectExit = sc.assert?.exit_code ?? 0;
  push('退出码', exitCode === expectExit, `得到 ${exitCode}，期望 ${expectExit}`);

  // 脚本自己落的断言（harness.writeMeta 的 checks 字段）
  const meta = paths.readJson(path.join(runDir, 'meta.json'));
  if (meta?.checks) {
    for (const c of meta.checks) push(`脚本断言：${c.name}`, !!c.ok, c.detail ?? '');
  } else if (sc.assert?.require_checks) {
    push('脚本断言存在', false, '期望 meta.json 里有 checks，但没有找到');
  }

  for (const key of sc.assert?.require_files ?? []) {
    const p = path.join(runDir, key);
    push(`产物 ${key}`, fs.existsSync(p), fs.existsSync(p) ? '存在' : '缺失');
  }

  return { ok: checks.every((c) => c.ok), checks };
}

function report(sc, runDir, verdict, stdout, stderr, elapsedMs) {
  console.log('');
  for (const c of verdict.checks) {
    console.log(`  ${c.ok ? '✅' : '❌'} ${c.name.padEnd(18)} ${c.detail}`);
  }
  console.log(`\n${verdict.ok ? '✅ PASS' : '❌ FAIL'}  ${paths.rel(runDir)}  ${elapsedMs}ms`);

  if (!verdict.ok) {
    // 失败时把日志尾部打出来，省得再开一个终端
    const tail = (s, n = 25) => s.trim().split('\n').slice(-n).join('\n');
    if (stdout.trim()) console.log(`\n--- stdout（末 ${25} 行）---\n${tail(stdout)}`);
    if (stderr.trim()) console.log(`\n--- stderr（末 ${25} 行）---\n${tail(stderr)}`);
  }
}

module.exports = {
  SCENARIO_DIR,
  KINDS,
  listScenarios,
  loadScenario,
  run,
};
